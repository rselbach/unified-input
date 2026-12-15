use crate::input::{Event, Events, Monitor, ScreenGeometry};
use anyhow::{Result, bail};
use objc2_core_foundation::*;
use objc2_core_graphics::*;
use std::{
    ffi::c_void,
    sync::{Arc, Mutex},
};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: &CFDictionary) -> u8;
    static kAXTrustedCheckOptionPrompt: &'static CFString;
}

fn all_applications_options(prompt: bool) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    // The 27.3 constants are exported CFStringRefs. Resolve them at runtime so
    // the helper also links with older SDKs. The dictionary retains both.
    unsafe {
        let handle = libc::dlopen(
            c"/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices"
                .as_ptr(),
            libc::RTLD_LAZY,
        );
        if handle.is_null() {
            return None;
        }
        let key = libc::dlsym(
            handle,
            c"kAXTrustedCheckOptionTargetBundleIdentifier".as_ptr(),
        );
        let value = libc::dlsym(handle, c"kAXTrustedCheckTargetAllApplications".as_ptr());
        let options = (!key.is_null() && !value.is_null()).then(|| {
            CFDictionary::<CFString, CFType>::from_slices(
                &[*key.cast::<&CFString>(), kAXTrustedCheckOptionPrompt],
                &[*value.cast::<&CFString>(), CFBoolean::new(prompt)],
            )
        });
        libc::dlclose(handle);
        options
    }
}

pub fn trusted(prompt: bool) -> bool {
    // SAFETY: The options dictionary retains both system constants through the call.
    unsafe {
        if objc2::available!(macos = 27.3) {
            // Per-app trust cannot drive a global HID tap, including on re-enable.
            return all_applications_options(prompt)
                .is_some_and(|options| AXIsProcessTrustedWithOptions(options.as_opaque()) != 0);
        }
        if !prompt {
            return AXIsProcessTrusted() != 0;
        }
        let options =
            CFDictionary::from_slices(&[kAXTrustedCheckOptionPrompt], &[CFBoolean::new(true)]);
        AXIsProcessTrustedWithOptions(options.as_opaque()) != 0
    }
}

pub fn scroll_scaling() -> f64 {
    // SAFETY: CFPreferences constants are immutable for the process lifetime.
    unsafe {
        CFPreferencesCopyValue(
            &CFString::from_str("com.apple.scrollwheel.scaling"),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        )
    }
    .and_then(|v| v.downcast_ref::<CFNumber>()?.as_f64())
    .unwrap_or_default()
}

#[derive(Clone)]
pub struct Displays {
    pub bounds: ScreenGeometry,
    pub monitors: Vec<Monitor>,
}

impl Displays {
    pub fn query() -> Self {
        let mut count = 0;
        // SAFETY: First request the capacity, then pass a buffer of that size.
        unsafe {
            CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count);
        }
        let mut ids = vec![0; count as usize];
        if count == 0
            || unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) }
                != CGError::Success
        {
            ids = vec![CGMainDisplayID()];
        } else {
            ids.truncate(count as usize);
        }
        let mut monitors = Vec::new();
        for id in ids {
            let r = CGDisplayBounds(id);
            let bounds = ScreenGeometry {
                x: r.origin.x as i16,
                y: r.origin.y as i16,
                width: r.size.width as i16,
                height: r.size.height as i16,
            };
            if bounds.valid() && !monitors.iter().any(|m: &Monitor| m.bounds == bounds) {
                monitors.push(Monitor { id, bounds });
            }
        }
        Self::from_monitors(monitors)
    }

    fn from_monitors(monitors: Vec<Monitor>) -> Self {
        let bounds = monitors
            .iter()
            .map(|m| m.bounds)
            .reduce(|a, b| {
                let x = a.x.min(b.x);
                let y = a.y.min(b.y);
                let extent = |p: i16, l: i16, q: i16, m: i16| {
                    let end = (i32::from(p) + i32::from(l)).max(i32::from(q) + i32::from(m));
                    (end - i32::from(p.min(q))).min(i16::MAX.into()) as i16
                };
                ScreenGeometry {
                    x,
                    y,
                    width: extent(a.x, a.width, b.x, b.width),
                    height: extent(a.y, a.height, b.y, b.height),
                }
            })
            .unwrap_or(ScreenGeometry {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            });
        Self { bounds, monitors }
    }

    pub fn clamp(&self, x: i16, y: i16) -> (i16, i16) {
        self.monitors
            .iter()
            .map(|s| s.bounds.clamp(x, y))
            .min_by_key(|&(a, b)| {
                (i64::from(a) - i64::from(x)).pow(2) + (i64::from(b) - i64::from(y)).pow(2)
            })
            .unwrap_or((x, y))
    }
}

pub type SharedDisplays = Arc<Mutex<Displays>>;
// Treat user_info only as a lookup key. Even a callback already in flight
// during deregistration cannot dereference freed backend memory.
static WATCHERS: Mutex<Vec<(SharedDisplays, Events)>> = Mutex::new(Vec::new());
pub struct DisplayWatch(SharedDisplays);
impl DisplayWatch {
    pub fn new(displays: SharedDisplays, events: Events) -> Result<Self> {
        let key = Arc::as_ptr(&displays).cast_mut().cast();
        let result = unsafe { CGDisplayRegisterReconfigurationCallback(Some(reconfigure), key) };
        if result != CGError::Success {
            bail!("Display registration failed: {result:?}");
        }
        WATCHERS.lock().unwrap().push((displays.clone(), events));
        refresh(&displays, None);
        Ok(Self(displays))
    }
}

impl Drop for DisplayWatch {
    fn drop(&mut self) {
        let key = Arc::as_ptr(&self.0).cast_mut().cast();
        unsafe {
            CGDisplayRemoveReconfigurationCallback(Some(reconfigure), key);
        }
        WATCHERS
            .lock()
            .unwrap()
            .retain(|(d, _)| !Arc::ptr_eq(d, &self.0));
    }
}

unsafe extern "C-unwind" fn reconfigure(
    _: u32,
    flags: CGDisplayChangeSummaryFlags,
    key: *mut c_void,
) {
    if flags.contains(CGDisplayChangeSummaryFlags::BeginConfigurationFlag) {
        return;
    }
    let watcher = WATCHERS
        .lock()
        .unwrap()
        .iter()
        .find(|(d, _)| std::ptr::eq(Arc::as_ptr(d).cast(), key))
        .cloned();
    if let Some((displays, events)) = watcher {
        refresh(&displays, Some(&events));
    }
}

fn refresh(displays: &SharedDisplays, events: Option<&Events>) {
    let next = Displays::query();
    if next.monitors.is_empty() {
        return;
    }
    let mut current = displays.lock().unwrap();
    if current.monitors != next.monitors
        && let Some(tx) = events
    {
        let _ = tx.send(Event::ShapeChanged(next.bounds));
    }
    *current = next;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_applications_target() {
        if objc2::available!(macos = 27.3) {
            let options = all_applications_options(false).unwrap();
            assert_eq!(options.len(), 2);
        }
    }

    #[test]
    fn display_union_and_gaps() {
        let d = Displays::from_monitors(vec![
            Monitor {
                id: 1,
                bounds: ScreenGeometry {
                    x: -800,
                    y: -100,
                    width: 800,
                    height: 600,
                },
            },
            Monitor {
                id: 2,
                bounds: ScreenGeometry {
                    x: 0,
                    y: 0,
                    width: 1200,
                    height: 900,
                },
            },
        ]);
        assert_eq!(
            d.bounds,
            ScreenGeometry {
                x: -800,
                y: -100,
                width: 2000,
                height: 1000
            }
        );
        assert_eq!(d.clamp(-10, 800), (0, 800));
        assert_eq!(d.clamp(-700, 510), (-700, 499));
        assert_eq!(d.clamp(i16::MAX, i16::MIN), (1199, 0));
    }
}

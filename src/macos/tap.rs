use super::{keys::*, scroll::capture_scroll, system};
use crate::input::{Event, Events, Input, Side};
use anyhow::{Context as _, Result};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField as Field, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType as Type,
};
use std::{
    cell::{OnceCell, RefCell},
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

type Control = Arc<AtomicBool>;
type SharedSide = Arc<Mutex<Option<Side>>>;

struct Capture {
    tx: Events,
    remote: Control,
    wake: Control,
    side: SharedSide,
    scaling: f64,
    flags: u64,
}

impl Capture {
    fn new(tx: Events, remote: Control, side: SharedSide, wake: Control) -> Self {
        Self {
            tx,
            remote,
            wake,
            side,
            scaling: system::scroll_scaling(),
            flags: super::current_flags(),
        }
    }
    fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    fn modifiers(&mut self, flags: u64, vk: u16) {
        let changed = std::mem::replace(&mut self.flags, flags) ^ flags;
        let modifier = |vk, down| {
            if let Some(code) = evdev(vk) {
                self.emit(Event::Input(Input::Key { code, down }));
            }
        };
        for (generic, l, r, left, right) in MODIFIERS {
            if changed & (l | r) != 0 {
                if changed & l != 0 {
                    modifier(left, flags & l != 0);
                }
                if changed & r != 0 {
                    modifier(right, flags & r != 0);
                }
            } else if changed & generic != 0 {
                modifier(if vk == right { right } else { left }, flags & generic != 0);
            }
        }
        // Caps Lock reports its toggle state, not physical up and down.
        if changed & (1 << 16) != 0 {
            modifier(57, true);
            modifier(57, false);
        }
    }

    // Wake once per handoff. Never wait on WindowServer in the tap callback.
    fn local_pointer(&self) {
        if self.wake.load(Ordering::Acquire) && self.wake.swap(false, Ordering::AcqRel) {
            self.emit(Event::LocalPointer);
        }
    }

    fn motion(&mut self, remote: bool, event: &CGEvent) {
        let delta = |field| {
            CGEvent::integer_value_field(Some(event), field).clamp(i16::MIN.into(), i16::MAX.into())
                as i16
        };
        let (dx, dy) = (
            delta(Field::MouseEventDeltaX),
            delta(Field::MouseEventDeltaY),
        );
        if remote {
            if dx != 0 || dy != 0 {
                self.emit(Event::Motion(dx, dy));
            }
            return;
        }

        if dx != 0 || dy != 0 {
            self.local_pointer();
        }
        self.flags = CGEvent::flags(Some(event)).0;
        // The session checks the position against the current display bounds.
        // Use the paired side for direction, even when two edges meet.
        let outward = match *self.side.lock().unwrap() {
            Some(Side::Left) => dx < 0,
            Some(Side::Right) => dx > 0,
            Some(Side::Top) => dy < 0,
            Some(Side::Bottom) => dy > 0,
            None => false,
        };
        if outward {
            let p = CGEvent::location(Some(event));
            self.emit(Event::Position((p.x as i16, p.y as i16)));
        }
    }

    fn handle(&mut self, kind: Type, event: &CGEvent) -> bool {
        if self.tx.is_closed()
            || CGEvent::integer_value_field(Some(event), Field::EventSourceUserData)
                == super::INJECTED
        {
            return false;
        }
        let remote = self.remote.load(Ordering::Acquire);
        let field = |f| CGEvent::integer_value_field(Some(event), f);
        match kind {
            Type::MouseMoved
            | Type::LeftMouseDragged
            | Type::RightMouseDragged
            | Type::OtherMouseDragged => self.motion(remote, event),
            _ if !remote => {
                if matches!(
                    kind,
                    Type::LeftMouseDown
                        | Type::RightMouseDown
                        | Type::OtherMouseDown
                        | Type::ScrollWheel
                ) {
                    self.local_pointer();
                }
                self.flags = CGEvent::flags(Some(event)).0;
                return false;
            }
            Type::LeftMouseDown
            | Type::RightMouseDown
            | Type::OtherMouseDown
            | Type::LeftMouseUp
            | Type::RightMouseUp
            | Type::OtherMouseUp => {
                let button = field(Field::MouseEventButtonNumber);
                if (0..5).contains(&button) {
                    let down = matches!(
                        kind,
                        Type::LeftMouseDown | Type::RightMouseDown | Type::OtherMouseDown
                    );
                    self.emit(Event::Input(Input::Button {
                        button: button as u8,
                        down,
                    }));
                }
            }
            Type::ScrollWheel => {
                let axis = |f| capture_scroll(field(f) as f64, self.scaling);
                let x = axis(Field::ScrollWheelEventDeltaAxis2);
                let y = axis(Field::ScrollWheelEventDeltaAxis1);
                if (x, y) != (0, 0) {
                    self.emit(Event::Input(Input::Wheel(x, y)));
                }
            }
            Type::FlagsChanged => self.modifiers(
                CGEvent::flags(Some(event)).0,
                field(Field::KeyboardEventKeycode) as u16,
            ),
            Type::KeyDown | Type::KeyUp => {
                if let Some(code) = evdev(field(Field::KeyboardEventKeycode) as u16) {
                    self.emit(Event::Input(Input::Key {
                        code,
                        down: kind == Type::KeyDown,
                    }));
                }
            }
            Type(14) => {
                let data = autoreleasepool(|_| {
                    let ns = NSEvent::eventWithCGEvent(event)?;
                    (ns.subtype().0 == 8).then(|| ns.data1() as u32)
                });
                let Some((code, down)) = data.and_then(|d| Some((media_code(d)?, d & 0x100 == 0)))
                else {
                    return false;
                };
                self.emit(Event::Input(Input::Key { code, down }));
            }
            _ => return false,
        }
        remote
    }
}

struct Context {
    port: OnceCell<CFRetained<CFMachPort>>,
    capture: RefCell<Capture>,
}

unsafe extern "C-unwind" fn callback(
    _: CGEventTapProxy,
    kind: Type,
    event: NonNull<CGEvent>,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: The context lives on the tap thread until its only run-loop
    // source is removed and invalidated. Quartz owns the event.
    let context = unsafe { &*info.cast::<Context>() };
    let Ok(mut capture) = context.capture.try_borrow_mut() else {
        return event.as_ptr();
    };
    if kind == Type::TapDisabledByTimeout || kind == Type::TapDisabledByUserInput {
        if kind == Type::TapDisabledByTimeout
            && system::trusted(false)
            && let Some(port) = context.port.get()
        {
            capture.emit(Event::CaptureLost);
            CGEvent::tap_enable(port, true);
        } else {
            capture.emit(Event::Error("macOS disabled the input tap".into()));
        }
        return event.as_ptr();
    }
    if capture.handle(kind, unsafe { event.as_ref() }) {
        ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

pub struct Tap {
    wake: Control,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Tap {
    pub fn watch_pointer(&self, idle: bool) {
        self.wake.store(idle, Ordering::Release);
    }

    pub fn start(tx: Events, control: Control, side: SharedSide) -> Result<Self> {
        let (ready, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let wake = Control::default();
        let watch = wake.clone();
        let worker = thread::Builder::new()
            .name("macos-event-tap".into())
            .spawn(move || {
                let ctx = Context {
                    port: OnceCell::new(),
                    capture: RefCell::new(Capture::new(tx, control, side, watch)),
                };
                let Some(run_loop) = CFRunLoop::current() else {
                    return;
                };
                let port = unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::HIDEventTap,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::Default,
                        u64::MAX,
                        Some(callback),
                        ptr::from_ref(&ctx).cast_mut().cast(),
                    )
                };
                let Some(port) = port else {
                    return;
                };
                let Some(source) = CFMachPort::new_run_loop_source(None, Some(&port), 0) else {
                    port.invalidate();
                    return;
                };
                let _ = ctx.port.set(port.clone());
                let mode = unsafe { kCFRunLoopDefaultMode };
                run_loop.add_source(Some(&source), mode);
                CGEvent::tap_enable(&port, true);
                if CGEvent::tap_is_enabled(&port) && ready.send(()).is_ok() {
                    // A bounded wait also covers shutdown before the first run.
                    while !done.load(Ordering::Acquire) {
                        if CFRunLoop::run_in_mode(mode, 0.1, false) == CFRunLoopRunResult::Finished
                        {
                            break;
                        }
                    }
                }
                CGEvent::tap_enable(&port, false);
                run_loop.remove_source(Some(&source), mode);
                source.invalidate();
                port.invalidate();
            })?;
        let tap = Self {
            wake,
            stop,
            worker: Some(worker),
        };
        rx.recv().context("Unable to start macOS HID event tap")?;
        Ok(tap)
    }
}
impl Drop for Tap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{CGMouseButton, CGScrollEventUnit};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    // Construct events in memory only. Never register a tap or post to HID.
    fn capture() -> (Capture, UnboundedReceiver<Event>) {
        let (tx, rx) = unbounded_channel();
        let mut capture = Capture::new(
            tx,
            Control::default(),
            SharedSide::default(),
            Control::default(),
        );
        capture.flags = 0;
        capture.scaling = 0.5;
        (capture, rx)
    }

    #[test]
    fn only_real_pointer_activity_wakes_an_idle_cursor_once() {
        let (mut tap, mut rx) = capture();
        let e = CGEvent::new_mouse_event(
            None,
            Type::MouseMoved,
            CGPoint::new(30., 40.),
            CGMouseButton::Left,
        )
        .unwrap();
        tap.wake.store(true, Ordering::Release);
        CGEvent::set_integer_value_field(Some(&e), Field::MouseEventDeltaX, 0);
        CGEvent::set_integer_value_field(Some(&e), Field::MouseEventDeltaY, 0);
        assert!(!tap.handle(Type::MouseMoved, &e));
        CGEvent::set_integer_value_field(Some(&e), Field::MouseEventDeltaX, 1);
        CGEvent::set_integer_value_field(
            Some(&e),
            Field::EventSourceUserData,
            crate::macos::INJECTED,
        );
        assert!(!tap.handle(Type::MouseMoved, &e));
        assert!(rx.try_recv().is_err());
        for kind in [Type::MouseMoved, Type::LeftMouseDown, Type::ScrollWheel] {
            let e = if kind == Type::ScrollWheel {
                CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Line, 1, 1, 0, 0).unwrap()
            } else {
                let event = CGEvent::new_mouse_event(
                    None,
                    kind,
                    CGPoint::new(31., 40.),
                    CGMouseButton::Left,
                )
                .unwrap();
                CGEvent::set_integer_value_field(Some(&event), Field::MouseEventDeltaX, 1);
                event
            };
            assert!(!tap.handle(kind, &e));
            assert!(!tap.handle(kind, &e));
            assert_eq!(rx.try_recv(), Ok(Event::LocalPointer));
            assert!(rx.try_recv().is_err());
            tap.wake.store(true, Ordering::Release);
        }
    }

    #[test]
    fn injected_keys_bypass_capture() {
        let (mut c, mut rx) = capture();
        c.remote.store(true, Ordering::Release);
        let e = CGEvent::new_keyboard_event(None, 0, true).unwrap();
        CGEvent::set_integer_value_field(
            Some(&e),
            Field::EventSourceUserData,
            crate::macos::INJECTED,
        );
        assert!(!c.handle(Type::KeyDown, &e));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn appkit_media_events_round_trip_without_posting() {
        use crate::macos::inject::media_event;
        let (mut c, mut rx) = capture();
        c.remote.store(true, Ordering::Release);
        autoreleasepool(|_| {
            let down = media_event(0x100a00, 8).unwrap();
            let up = media_event(0x100b00, 8).unwrap();
            let unknown = media_event(0x400a00, 8).unwrap();
            assert!(!c.handle(Type(14), &unknown));
            assert!(c.handle(Type(14), &down));
            assert!(c.handle(Type(14), &up));
        });
        for down in [true, false] {
            assert_eq!(
                rx.try_recv(),
                Ok(Event::Input(Input::Key { code: 164, down }))
            );
        }
    }
    #[test]
    fn only_motion_toward_the_paired_edge_requests_capture() {
        let (mut c, mut rx) = capture();
        let e = CGEvent::new_mouse_event(
            None,
            Type::MouseMoved,
            CGPoint::new(1099., 300.),
            CGMouseButton::Left,
        )
        .unwrap();
        let motion = |dx, dy| {
            CGEvent::set_integer_value_field(Some(&e), Field::MouseEventDeltaX, dx);
            CGEvent::set_integer_value_field(Some(&e), Field::MouseEventDeltaY, dy);
        };
        for (side, (x, y), (dx, dy)) in [
            (Side::Right, (1099, 300), (5, 0)),
            (Side::Left, (-100, 300), (-5, 0)),
            (Side::Top, (500, 0), (0, -5)),
            (Side::Bottom, (500, 599), (0, 5)),
            (Side::Left, (-100, 0), (-5, 0)),
            (Side::Top, (-100, 0), (0, -5)),
        ] {
            *c.side.lock().unwrap() = Some(side);
            CGEvent::set_location(Some(&e), CGPoint::new(x.into(), y.into()));
            for (mx, my) in [(0, 0), (dy, dx), (-dx, -dy)] {
                motion(mx, my);
                assert!(!c.handle(Type::MouseMoved, &e));
                assert!(rx.try_recv().is_err());
            }
            motion(dx, dy);
            assert!(!c.handle(Type::MouseMoved, &e));
            assert_eq!(rx.try_recv(), Ok(Event::Position((x, y))));
        }
        // Relative motion still works when Quartz holds the position fixed.
        c.remote.store(true, Ordering::Release);
        motion(-15, 3);
        assert!(c.handle(Type::LeftMouseDragged, &e));
        assert_eq!(rx.try_recv(), Ok(Event::Motion(-15, 3)));
        drop(rx);
        assert!(!c.handle(Type::MouseMoved, &e));
    }

    #[test]
    fn capture_keeps_wheel_axis_order() {
        let (mut c, mut rx) = capture();
        let wheel =
            CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Line, 2, 1, -2, 0).unwrap();
        c.remote.store(true, Ordering::Release);
        assert!(c.handle(Type::ScrollWheel, &wheel));
        assert_eq!(rx.try_recv(), Ok(Event::Input(Input::Wheel(-360, 180))));
    }
    #[test]
    fn modifiers_preserve_overlapping_sides() {
        let (mut c, mut rx) = capture();
        for (flags, vk, code, down) in [
            (0x20002, 56, 42, true),
            (0x20006, 60, 54, true),
            (0x20004, 56, 42, false),
            (0, 60, 54, false),
        ] {
            c.modifiers(flags, vk);
            assert_eq!(rx.try_recv(), Ok(Event::Input(Input::Key { code, down })));
        }
    }
}

pub mod app;
mod clipboard;
mod cursor;
mod inject;
mod keys;
mod scroll;
mod system;
mod tap;

use crate::input::*;
use anyhow::{Result, ensure};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

fn cursor() -> Point {
    let Some(event) = CGEvent::new(None) else {
        return (0, 0);
    };
    let p = CGEvent::location(Some(&event));
    (p.x as i16, p.y as i16)
}

pub async fn choose_side() -> Result<Side> {
    let bounds = system::Displays::query().bounds;
    ensure!(bounds.valid(), "display unavailable");
    let start = cursor();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(16)).await;
        let point = cursor();
        if point != start
            && let Some(side) = Side::at(bounds, point)
        {
            return Ok(side);
        }
    }
}

const INJECTED: i64 = i64::from_be_bytes(*b"ui-event");

fn current_flags() -> u64 {
    CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0
}

type Report = fn(ScreenGeometry, Option<crate::session::Connection<'_>>);

struct Mac {
    report: Option<Report>,
    tap: tap::Tap,
    cursor: cursor::Cursor,
    _watch: system::DisplayWatch,
    displays: system::SharedDisplays,
    remote: Arc<AtomicBool>,
    side: Arc<Mutex<Option<Side>>>,
    keyboard: inject::Keyboard,
    mouse: inject::Mouse,
    clipboard: clipboard::Pasteboard,
}

pub fn start(report: Option<Report>) -> Result<(impl Platform, crate::session::Receiver)> {
    ensure!(
        system::trusted(report.is_none()),
        "Allow input control in System Settings → Privacy & Security, then try again."
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let displays = Arc::new(Mutex::new(system::Displays::query()));
    let remote = Arc::new(AtomicBool::new(false));
    let watch = system::DisplayWatch::new(displays.clone(), tx.clone())?;
    let side = Arc::new(Mutex::new(None));
    let tap = tap::Tap::start(tx.clone(), remote.clone(), side.clone())?;
    let clipboard = clipboard::Pasteboard::start(tx)?;
    Ok((
        Mac {
            report,
            tap,
            cursor: cursor::Cursor::new(),
            _watch: watch,
            displays,
            remote,
            side,
            keyboard: Default::default(),
            mouse: Default::default(),
            clipboard,
        },
        rx,
    ))
}

impl Mac {
    fn warp(&self, (x, y): Point) {
        let (x, y) = self.displays.lock().unwrap().clamp(x, y);
        CGWarpMouseCursorPosition(CGPoint::new(x.into(), y.into()));
    }
}
impl Platform for Mac {
    fn connection(&mut self, remote: Option<crate::session::Connection<'_>>) {
        if let Some(report) = self.report {
            report(self.geometry(), remote);
        }
    }
    fn monitors(&self) -> Vec<Monitor> {
        self.displays.lock().unwrap().monitors.clone()
    }
    fn geometry(&self) -> ScreenGeometry {
        self.displays.lock().unwrap().bounds
    }
    fn set_edge(&mut self, edge: Option<crate::position::Edge>) {
        *self.side.lock().unwrap() = edge.map(|e| e.side);
    }
    fn set_cursor_idle(&mut self, idle: bool) {
        self.tap.watch_pointer(idle);
        self.cursor.set_hidden(idle);
    }
    fn capture(&mut self) -> bool {
        // A press delivered locally must also get its release locally.
        let state = CGEventSourceStateID::CombinedSessionState;
        if (0..5).any(|b| CGEventSource::button_state(state, CGMouseButton(b)))
            || (0..128).any(|vk| vk != 57 && CGEventSource::key_state(state, vk))
        {
            return false;
        }
        if CGAssociateMouseAndMouseCursorPosition(false) != CGError::Success {
            return false;
        }
        self.tap.watch_pointer(false);
        self.cursor.set_hidden(true);
        // Quartz supplies relative deltas while disconnected. Warping to the
        // center here can add the entire jump to the first return movement.
        self.remote.store(true, Ordering::Release);
        true
    }
    fn release(&mut self, point: Point) {
        if self.remote.load(Ordering::Acquire) {
            self.warp(point);
            CGAssociateMouseAndMouseCursorPosition(true);
            self.cursor.set_hidden(false);
            self.remote.store(false, Ordering::Release);
        }
    }
    fn inject(&mut self, input: Input) {
        let flags = self.keyboard.flags;
        match input {
            Input::Enter(point) => {
                self.keyboard.flags = current_flags() & (1 << 16);
                self.warp(point);
            }
            Input::Leave => {
                self.mouse.reset();
                self.keyboard.reset();
            }
            Input::Key { code, down } => self.keyboard.key(code, down),
            Input::Button { button, down } => self.mouse.button(button, down, flags),
            Input::Wheel(x, y) => self.mouse.wheel(x, y, flags),
            Input::Move((x, y)) => {
                let point = self.displays.lock().unwrap().clamp(x, y);
                self.mouse.motion(point, flags);
            }
        }
    }
    fn set_clipboard(&mut self, data: Clipboard) {
        self.clipboard.write(data);
    }
}

use super::{
    Backend, Event, Input, Result, State, UnboundedReceiver,
    barriers::{Zone, compute_zones_bounds},
    scroll::ScrollAccumulator,
};
use futures_util::StreamExt;
use reis::{
    ei::{self, handshake::ContextType},
    event::{Connection, Device, DeviceCapability as Cap, EiEvent as E},
};
use rustix::time::{ClockId, clock_gettime};
use std::{
    collections::BTreeSet,
    os::{fd::OwnedFd, unix::net::UnixStream},
};

struct DeviceState {
    device: Device,
    ready: bool,
    emulating: bool,
    scroll: ScrollAccumulator,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
}

impl DeviceState {
    fn new(device: Device) -> Self {
        Self {
            device,
            ready: false,
            emulating: false,
            scroll: Default::default(),
            keys: Default::default(),
            buttons: Default::default(),
        }
    }
    fn frame(&self, serial: u32) {
        let t = clock_gettime(ClockId::Monotonic);
        self.device.device().frame(
            serial,
            t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000,
        );
    }
    fn key(&self, code: u16, down: bool) {
        use ei::keyboard::KeyState::*;
        if let Some(k) = self.device.interface::<ei::Keyboard>() {
            k.key(code.into(), if down { Press } else { Released });
        }
    }
    fn button(&self, button: u8, down: bool) {
        use ei::button::ButtonState::*;
        if let Some(p) = self.device.interface::<ei::Button>() {
            p.button(
                0x110 + u32::from(button),
                if down { Press } else { Released },
            );
        }
    }
    fn stop(&mut self, serial: u32) {
        if self.emulating {
            for button in std::mem::take(&mut self.buttons) {
                self.button(button, false);
            }
            for key in std::mem::take(&mut self.keys) {
                self.key(key, false);
            }
            self.frame(serial);
            self.device.device().stop_emulating(serial);
            self.emulating = false;
        }
    }
    fn inject(&mut self, serial: u32, sequence: &mut u32, input: Input) {
        if !self.emulating {
            *sequence = sequence.wrapping_add(1);
            self.device.device().start_emulating(serial, *sequence);
            self.emulating = true;
        }
        match input {
            Input::Move((x, y)) | Input::Enter((x, y)) => {
                if let Some(p) = self.device.interface::<ei::PointerAbsolute>() {
                    p.motion_absolute(x.into(), y.into());
                }
            }
            Input::Wheel(x, y) => {
                if let Some(p) = self.device.interface::<ei::Scroll>() {
                    p.scroll_discrete(-i32::from(x), -i32::from(y));
                }
            }
            Input::Key { code, down } => {
                // Wayland clients implement repeat from a single press.
                if update(&mut self.keys, code, down) {
                    self.key(code, down);
                }
            }
            Input::Button { button, down } => {
                if update(&mut self.buttons, button, down) {
                    self.button(button, down);
                }
            }
            Input::Leave => unreachable!(),
        }
        self.frame(serial);
    }
}

fn update<T: Ord>(held: &mut BTreeSet<T>, code: T, down: bool) -> bool {
    if down {
        held.insert(code)
    } else {
        held.remove(&code)
    }
}

struct Devices {
    connection: Connection,
    list: Vec<DeviceState>,
    sequence: u32,
    motion: (f32, f32),
}

impl Drop for Devices {
    fn drop(&mut self) {
        // The portal task can be cancelled before a queued Leave is polled.
        self.send(Input::Leave);
        let _ = self.connection.flush();
    }
}

impl Devices {
    fn shape(&self, backend: &Backend) {
        let zones: Vec<_> = self
            .list
            .iter()
            .filter(|d| d.ready && d.device.has_capability(Cap::PointerAbsolute))
            .flat_map(|d| d.device.regions())
            .map(|r| Zone {
                x: r.x as i32,
                y: r.y as i32,
                width: r.width,
                height: r.height,
            })
            .collect();
        backend.shape(compute_zones_bounds(&zones).unwrap_or_default());
    }
    fn send(&mut self, input: Input) {
        let serial = self.connection.serial();
        let cap = match input {
            Input::Leave => {
                for d in &mut self.list {
                    d.stop(serial);
                }
                return;
            }
            Input::Enter(_) | Input::Move(_) => Cap::PointerAbsolute,
            Input::Button { .. } => Cap::Button,
            Input::Wheel(..) => Cap::Scroll,
            Input::Key { .. } => Cap::Keyboard,
        };
        let device = self.list.iter_mut().find(|d| {
            if !d.ready || !d.device.has_capability(cap) {
                return false;
            }
            if let Input::Move((x, y)) | Input::Enter((x, y)) = input {
                return d.device.regions().iter().any(|r| {
                    (x as u32).wrapping_sub(r.x) < r.width
                        && (y as u32).wrapping_sub(r.y) < r.height
                });
            }
            true
        });
        if let Some(d) = device {
            d.inject(serial, &mut self.sequence, input);
        }
    }
    fn handle(&mut self, backend: &Backend, primary: bool, event: E) -> Result {
        match event {
            E::Disconnected(e) => return Err(format!("EIS disconnected: {:?}", e.reason).into()),
            E::DeviceAdded(e) => self.list.push(DeviceState::new(e.device)),
            E::DeviceRemoved(e) => {
                self.list.retain(|d| d.device != e.device);
                if !primary {
                    self.shape(backend);
                }
            }
            E::DeviceResumed(e) => {
                if let Some(d) = self.list.iter_mut().find(|d| d.device == e.device) {
                    d.ready = true;
                }
                if !primary {
                    self.shape(backend);
                }
            }
            E::DevicePaused(e) => {
                if let Some(d) = self.list.iter_mut().find(|d| d.device == e.device) {
                    *d = DeviceState::new(e.device);
                }
                if !primary {
                    self.shape(backend);
                }
            }
            E::DeviceStopEmulating(_) if primary => {
                self.motion = (0., 0.);
                for d in &mut self.list {
                    d.scroll = ScrollAccumulator::default();
                }
            }
            _ if !primary || backend.state.get() == State::Local => (),
            E::PointerMotion(e) if e.dx.is_finite() && e.dy.is_finite() => {
                self.motion.0 += e.dx;
                self.motion.1 += e.dy;
                let (dx, dy) = (self.motion.0 as i16, self.motion.1 as i16);
                self.motion = (self.motion.0.fract(), self.motion.1.fract());
                if (dx, dy) != (0, 0) {
                    backend.emit(Event::Motion(dx, dy));
                }
            }
            E::Button(e) if (0x110..=0x114).contains(&e.button) => {
                backend.emit(Event::Input(Input::Button {
                    button: (e.button - 0x110) as u8,
                    down: e.state == ei::button::ButtonState::Press,
                }));
            }
            E::KeyboardKey(e) if (1..768).contains(&e.key) => {
                backend.emit(Event::Input(Input::Key {
                    code: e.key as u16,
                    down: e.state == ei::keyboard::KeyState::Press,
                }));
            }
            _ => {
                let Some(d) = self
                    .list
                    .iter_mut()
                    .find(|d| Some(&d.device) == event.device())
                else {
                    return Ok(());
                };
                let (x, y) = match event {
                    E::ScrollDelta(e) => d.scroll.continuous(e.dx.into(), e.dy.into()),
                    E::ScrollDiscrete(e) => d.scroll.discrete(e.discrete_dx, e.discrete_dy),
                    _ => return Ok(()),
                };
                if (x, y) != (0, 0) {
                    backend.emit(Event::Input(Input::Wheel(x, y)));
                }
            }
        }
        Ok(())
    }
}

pub(super) async fn run(
    fd: OwnedFd,
    backend: &Backend,
    mut commands: Option<UnboundedReceiver<Input>>,
) -> Result {
    let context = ei::Context::new(UnixStream::from(fd))?;
    let primary = commands.is_none();
    let role = if primary {
        ContextType::Receiver
    } else {
        ContextType::Sender
    };
    let (connection, mut events) = context.handshake_tokio("unified-input", role).await?;
    let mut devices = Devices {
        connection,
        list: Vec::new(),
        sequence: 0,
        motion: (0., 0.),
    };
    let mut seat = None;
    loop {
        tokio::select! {
            event = events.next() => match event.ok_or("EIS connection closed")?? {
                E::SeatAdded(e) if seat.is_none() => {
                    e.seat.bind_capabilities(
                        Cap::Pointer | Cap::PointerAbsolute | Cap::Button | Cap::Scroll | Cap::Keyboard,
                    );
                    seat = Some(e.seat);
                }
                E::SeatRemoved(e) if Some(&e.seat) == seat.as_ref() => seat = None,
                event => devices.handle(backend, primary, event)?,
            },
            Some(input) = async { commands.as_mut().unwrap().recv().await }, if !primary => devices.send(input),
        }
        devices.connection.flush()?;
    }
}

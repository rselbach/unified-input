use crate::{
    input::*,
    position::{Edge, Layout},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time::{self, Instant},
};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

const HEARTBEAT: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(9);
const FRAME_LIMIT: usize = CLIPBOARD_LIMIT + 32;

#[derive(Debug, Serialize, Deserialize)]
enum Message {
    Screen(ScreenGeometry, #[serde(with = "legacy")] Layout),
    Input(u64, Input),
    Clipboard(Clipboard),
    Heartbeat,
    Desktop(ScreenGeometry, Layout, Vec<Monitor>),
    // The idle computer's own mouse woke up after a handoff. This does
    // not transfer input focus or expose individual local mouse events.
    LocalPointer(u64),
}

// Keep the v3 frame unchanged during a rolling upgrade.
mod legacy {
    use super::*;
    use crate::position::LegacyPosition;
    pub fn serialize<S: serde::Serializer>(layout: &Layout, s: S) -> Result<S::Ok, S::Error> {
        let p = layout
            .position
            .filter(|p| !layout.mirrored && p.monitors.is_none());
        (
            layout.paired,
            p.map(|p| LegacyPosition(p.side, p.offset.filter(|_| !p.proportional))),
        )
            .serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Layout, D::Error> {
        let (paired, p) = <(Side, Option<LegacyPosition>)>::deserialize(d)?;
        Ok(Layout {
            position: p.map(Into::into),
            ..Layout::paired(paired)
        })
    }
}

pub struct Settings {
    layout: Layout,
    pub legacy: bool,
    pub cursor_hints: bool,
    file: Option<std::path::PathBuf>,
}

impl Settings {
    pub fn new(layout: Layout, file: std::path::PathBuf) -> Self {
        Self {
            layout,
            file: Some(file),
            legacy: false,
            cursor_hints: false,
        }
    }

    fn save(&mut self, layout: Layout) -> Result<()> {
        if self.layout != layout {
            if let Some(file) = &self.file {
                let mut peer = crate::pair::Peer::load(file)?;
                ensure!(
                    peer.layout == self.layout,
                    "saved pairing changed during sharing"
                );
                peer.layout = layout;
                peer.save(file)?;
            }
            self.layout = layout;
        }
        Ok(())
    }
}

#[cfg(test)]
impl From<Layout> for Settings {
    fn from(layout: Layout) -> Self {
        Self {
            layout,
            legacy: false,
            cursor_hints: false,
            file: None,
        }
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub struct Connection<'a> {
    pub layout: Layout,
    pub screen: ScreenGeometry,
    pub peer: Layout,
    pub monitors: &'a [Monitor],
    pub remote_monitors: &'a [Monitor],
    pub legacy: bool,
}

pub type Receiver = mpsc::UnboundedReceiver<Event>;

#[derive(Debug)]
pub struct PlatformStopped;
impl std::fmt::Display for PlatformStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("platform stopped")
    }
}

pub async fn event(events: &mut Receiver) -> Result<Event> {
    match events.recv().await.context(PlatformStopped)? {
        #[cfg(target_os = "macos")]
        Event::Error(e) => Err(anyhow::anyhow!(e).context(PlatformStopped)),
        e => Ok(e),
    }
}

#[derive(Default, Debug, PartialEq)]
enum Focus {
    #[default]
    Local,
    Sending {
        cursor: Point,
        buttons: u8,
    },
    Receiving,
}

struct Session<'a, P: Platform> {
    platform: &'a mut P,
    layout: Layout,
    screen: Option<(ScreenGeometry, Layout)>,
    announced: ScreenGeometry,
    monitors: Vec<Monitor>,
    remote_monitors: Vec<Monitor>,
    legacy: bool,
    cursor_hints: bool,
    edges: Option<(Edge, Edge)>,
    focus: Focus,
    turn: u64,
}

impl<P: Platform> Drop for Session<'_, P> {
    fn drop(&mut self) {
        self.reset();
        self.platform.set_cursor_idle(false);
        self.platform.set_edge(None);
    }
}

impl<'a, P: Platform> Session<'a, P> {
    fn new(platform: &'a mut P, layout: Layout) -> Self {
        Self {
            announced: platform.geometry(),
            monitors: platform.monitors(),
            remote_monitors: Vec::new(),
            legacy: true,
            cursor_hints: false,
            platform,
            layout,
            screen: None,
            edges: None,
            focus: Focus::Local,
            turn: 0,
        }
    }

    fn reset(&mut self) {
        match std::mem::take(&mut self.focus) {
            Focus::Sending { .. } => self
                .platform
                .release(self.platform.capture_geometry().center()),
            Focus::Receiving => self.platform.inject(Input::Leave),
            Focus::Local => (),
        }
    }

    fn announcement(&self) -> Message {
        if self.legacy {
            Message::Screen(self.announced, self.layout)
        } else {
            Message::Desktop(self.announced, self.layout, self.monitors.clone())
        }
    }

    fn refresh_edges(&mut self) {
        let Some((remote, peer)) = self.screen else {
            return;
        };
        self.edges = if self.announced.valid() {
            let result = if self.legacy {
                let mut local = self.layout;
                if local.mirrored || local.position.is_some_and(|p| p.monitors.is_some()) {
                    local.position = None;
                }
                local.edges(self.announced, peer, remote)
            } else {
                self.layout.shared_edges(
                    self.announced,
                    remote,
                    &self.monitors,
                    &self.remote_monitors,
                )
            };
            match result {
                Ok(edges) => Some(edges),
                Err(e) => {
                    tracing::warn!("pointer sharing disabled: {e}");
                    None
                }
            }
        } else {
            None
        };
        if self.edges.is_none() {
            self.reset();
            self.platform.set_cursor_idle(false);
        }
        self.platform.set_edge(self.edges.map(|(local, _)| local));
        self.platform.connection(Some(Connection {
            layout: self.layout,
            screen: remote,
            peer,
            monitors: &self.monitors,
            remote_monitors: &self.remote_monitors,
            legacy: self.legacy,
        }));
    }

    fn local(&mut self, event: Event) -> Option<Message> {
        match event {
            #[cfg(target_os = "macos")]
            Event::LocalPointer if self.focus == Focus::Local => {
                self.platform.set_cursor_idle(false);
                return (self.cursor_hints && self.edges.is_some() && self.turn != 0)
                    .then_some(Message::LocalPointer(self.turn));
            }
            Event::CaptureLost if self.focus == Focus::Local => {
                self.platform.set_cursor_idle(false);
                return None;
            }
            Event::Clipboard(data) if data.valid() => return Some(Message::Clipboard(data)),
            Event::ShapeChanged(g) => {
                self.announced = g;
                self.monitors = self.platform.monitors();
                self.refresh_edges();
                return Some(self.announcement());
            }
            _ => {}
        }
        let (here, there) = self.edges?;
        let side = here.side;
        let (remote, _) = self.screen?;
        let local = self.platform.capture_geometry();
        let input = match (event, &mut self.focus) {
            (Event::Position((x, y)), Focus::Local | Focus::Receiving)
                if local.valid()
                    && self.platform.geometry().valid()
                    && side.distance(here.region(local), x.into(), y.into()) == 0
                    && here.contains(local, (x, y))
                    && self.platform.capture() =>
            {
                self.reset();
                // Each takeover supersedes all earlier input. Opposing edges have
                // different low bits, so simultaneous claims have a total order.
                self.turn =
                    (self.turn | 1) + 1 + u64::from(matches!(side, Side::Right | Side::Bottom));
                let cursor = side.entry(here.crop(local), there.crop(remote), (x, y), 0);
                self.focus = Focus::Sending { cursor, buttons: 0 };
                Input::Enter(cursor)
            }
            (Event::Motion(dx, dy), Focus::Sending { cursor, buttons }) => {
                let back = side.opposite();
                let destination = there.region(remote);
                let inside = back.distance(destination, cursor.0.into(), cursor.1.into()) >= 0;
                let (x, y) = (
                    i32::from(cursor.0) + i32::from(dx),
                    i32::from(cursor.1) + i32::from(dy),
                );
                *cursor = remote.clamp(cursor.0.saturating_add(dx), cursor.1.saturating_add(dy));
                if *buttons == 0
                    && local.valid()
                    && inside
                    && back.distance(destination, x, y) < 0
                    && there.contains(remote, *cursor)
                {
                    self.platform.release(back.entry(
                        there.crop(remote),
                        here.crop(local),
                        *cursor,
                        1,
                    ));
                    self.focus = Focus::Local;
                    Input::Leave
                } else {
                    Input::Move(*cursor)
                }
            }
            (Event::CaptureLost, Focus::Sending { .. }) => {
                self.reset();
                Input::Leave
            }
            (Event::Input(input), Focus::Sending { buttons, .. }) => {
                if let Input::Button { button, down } = input {
                    if down {
                        *buttons |= 1 << button;
                    } else {
                        *buttons &= !(1 << button);
                    }
                }
                input
            }
            _ => return None,
        };
        Some(Message::Input(self.turn, input))
    }

    fn update_screen(&mut self, g: ScreenGeometry, peer: Layout) {
        self.screen = Some((g, peer));
        if let Focus::Sending { cursor, .. } = &mut self.focus {
            *cursor = g.clamp(cursor.0, cursor.1);
        }
        self.refresh_edges();
    }

    fn receive(&mut self, message: Message) -> Result<()> {
        match message {
            Message::Heartbeat => (),
            Message::LocalPointer(turn) if self.cursor_hints => {
                if turn == self.turn
                    && turn != 0
                    && self.focus == Focus::Local
                    && self.edges.is_some()
                {
                    self.platform.set_cursor_idle(true);
                }
            }
            Message::Clipboard(data) if data.valid() => self.platform.set_clipboard(data),
            Message::Desktop(g, peer, monitors) => {
                ensure!(
                    !self.legacy && g.valid() && peer.paired == self.layout.paired.opposite(),
                    "invalid desktop"
                );
                ensure!(monitors.len() <= 64, "too many displays");
                for (i, m) in monitors.iter().enumerate() {
                    let b = m.bounds;
                    ensure!(
                        b.valid()
                            && g.clamp(b.x, b.y) == (b.x, b.y)
                            && i32::from(b.x) + i32::from(b.width)
                                <= i32::from(g.x) + i32::from(g.width)
                            && i32::from(b.y) + i32::from(b.height)
                                <= i32::from(g.y) + i32::from(g.height)
                            && monitors[..i].iter().all(|other| other.id != m.id),
                        "invalid display bounds"
                    );
                }
                if let Some(p) = peer.position {
                    p.validate()?;
                }
                self.layout = self.layout.merge(peer);
                self.remote_monitors = monitors;
                self.update_screen(g, peer);
            }
            Message::Screen(g, peer) if self.legacy => {
                ensure!(
                    peer.paired == self.layout.paired.opposite(),
                    "inconsistent screen layout"
                );
                ensure!(g.valid(), "remote display unavailable");
                self.update_screen(g, peer);
            }
            Message::Input(turn, _) if turn < self.turn => (),
            Message::Input(turn, input) => {
                ensure!(self.edges.is_some(), "input before layout");
                if matches!(input, Input::Enter(_)) {
                    ensure!(
                        turn > self.turn && turn / 2 <= self.turn / 2 + 1,
                        "invalid takeover"
                    );
                    self.reset();
                    self.turn = turn;
                    self.focus = Focus::Receiving;
                } else {
                    ensure!(
                        turn == self.turn && self.focus == Focus::Receiving,
                        "input outside capture"
                    );
                }
                match input {
                    Input::Leave => self.focus = Focus::Local,
                    Input::Button { button: 5.., .. }
                    | Input::Key {
                        code: 0 | 768.., ..
                    } => bail!("invalid input"),
                    _ => (),
                }
                // Only a handoff from the peer parks this cursor. Session reset
                // also injects Leave to release keys, including during shutdown.
                let idle = match input {
                    Input::Enter(_) => Some(false),
                    Input::Leave => Some(true),
                    _ => None,
                };
                self.platform.inject(input);
                if let Some(idle) = idle {
                    self.platform.set_cursor_idle(idle);
                }
            }
            _ => bail!("invalid message for this peer"),
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Shutdown,
    Disconnected,
    TimedOut,
}

pub async fn run(
    platform: &mut impl Platform,
    events: &mut Receiver,
    settings: &mut Settings,
    socket: impl AsyncRead + AsyncWrite + Unpin,
    stop: impl Future<Output = ()>,
) -> Result<End> {
    let codec = || {
        LengthDelimitedCodec::builder()
            .max_frame_length(FRAME_LIMIT)
            .new_codec()
    };
    let (reader, writer) = tokio::io::split(socket);
    let reader = FramedRead::new(reader, codec());
    let mut writer = FramedWrite::new(writer, codec());
    let result = tokio::select! {
        _ = stop => Ok(End::Shutdown),
        result = exchange(platform, events, settings, reader, &mut writer) => result.map(|_| End::Disconnected),
    };
    if let Err(error) = result {
        use std::io::ErrorKind::*;
        if error.is::<time::error::Elapsed>() {
            return Ok(End::TimedOut);
        }
        // A killed peer cannot send close_notify. The codec only delivers
        // complete frames, so any unfinished message is discarded.
        return match error.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
            Some(
                UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected,
            ) => Ok(End::Disconnected),
            Some(TimedOut) => Ok(End::TimedOut),
            _ => Err(error),
        };
    }
    // Dropping exchange releases input first. Give the current frame and
    // TLS close_notify a bounded chance to flush before dropping the socket.
    let close = SinkExt::<&[u8]>::close(&mut writer);
    let _ = time::timeout(Duration::from_millis(500), close).await;
    result
}

async fn exchange(
    platform: &mut impl Platform,
    events: &mut Receiver,
    settings: &mut Settings,
    mut reader: FramedRead<impl AsyncRead + Unpin, LengthDelimitedCodec>,
    writer: &mut FramedWrite<impl AsyncWrite + Unpin, LengthDelimitedCodec>,
) -> Result<()> {
    let mut session = Session::new(platform, settings.layout);
    session.legacy = settings.legacy;
    session.cursor_hints = settings.cursor_hints;
    // Keep reading while a large clipboard is in flight in either direction.
    // On overload end capture instead of silently dropping a key release.
    let (tx, mut rx) = mpsc::channel::<Message>(256);
    let send = async {
        while let Some(message) = rx.recv().await {
            let frame = postcard::to_stdvec(&message)?;
            time::timeout(TIMEOUT, writer.send(frame.as_slice())).await??;
        }
        Ok(())
    };
    tokio::pin!(send);
    if session.announced.valid() {
        tx.try_send(session.announcement())?;
    }
    let mut ping = time::interval(HEARTBEAT);
    let mut expires = Instant::now() + TIMEOUT;
    loop {
        tokio::select! {
            result = &mut send => return result,
            _ = ping.tick() => tx.try_send(Message::Heartbeat)?,
            e = event(events) => {
                if let Some(msg) = session.local(e?) {
                    tx.try_send(msg)?;
                }
            }
            frame = time::timeout_at(expires, reader.next()) => {
                let Some(frame) = frame? else { return Ok(()) };
                let frame = frame?;
                let (msg, tail) = postcard::take_from_bytes(&frame)?;
                ensure!(tail.is_empty(), "trailing frame data");
                session.receive(msg)?;
                settings.save(session.layout).context(PlatformStopped)?;
                expires = Instant::now() + TIMEOUT;
            }
        }
    }
}

#[cfg(test)]
mod tests;

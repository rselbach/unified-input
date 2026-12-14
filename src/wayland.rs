#![forbid(unsafe_code)]
mod barriers;
mod clipboard;
mod eis;
mod portal;
mod scroll;

use crate::{input::*, position::Edge};
use std::{cell::Cell, path::PathBuf, rc::Rc};
use tokio::sync::{
    mpsc::{self, UnboundedReceiver},
    watch,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

enum Capture {
    Edges(Vec<Edge>),
    Release(Point),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Local,
    Activated,
    Remote,
}

struct Backend {
    geometry: Cell<ScreenGeometry>,
    zones: Cell<ScreenGeometry>,
    state: Cell<State>,
    events: Events,
    path: PathBuf,
    clipboard: watch::Receiver<Option<Clipboard>>,
}

impl Backend {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }
    fn shape(&self, g: ScreenGeometry) {
        if self.geometry.replace(g) != g {
            self.emit(Event::ShapeChanged(g));
        }
    }
}

struct Wayland {
    backend: Rc<Backend>,
    edge: Option<Edge>,
    capture: mpsc::UnboundedSender<Capture>,
    input: mpsc::UnboundedSender<Input>,
    clipboard: watch::Sender<Option<Clipboard>>,
}

pub fn start(
    dir: PathBuf,
    choosing: bool,
) -> (
    impl Platform,
    crate::session::Receiver,
    impl Future<Output = anyhow::Result<()>>,
) {
    let (events, rx) = mpsc::unbounded_channel();
    let (capture, commands) = mpsc::unbounded_channel();
    let (input, actions) = mpsc::unbounded_channel();
    let (clipboard, changes) = watch::channel(None);
    let backend = Rc::new(Backend {
        geometry: Cell::default(),
        zones: Cell::default(),
        state: Cell::new(State::Local),
        events,
        path: dir,
        clipboard: changes,
    });
    let platform = Wayland {
        backend: backend.clone(),
        edge: None,
        capture,
        input,
        clipboard,
    };
    if choosing {
        let _ = platform
            .capture
            .send(Capture::Edges(Side::ALL.map(Edge::full).to_vec()));
    }
    let worker = async move {
        portal::run(&backend, (!choosing).then_some(actions), commands)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    };
    (platform, rx, worker)
}

impl Platform for Wayland {
    fn geometry(&self) -> ScreenGeometry {
        self.backend.geometry.get()
    }
    fn capture_geometry(&self) -> ScreenGeometry {
        self.backend.zones.get()
    }
    fn set_edge(&mut self, edge: Option<Edge>) {
        self.edge = edge;
        let _ = self
            .capture
            .send(Capture::Edges(edge.into_iter().collect()));
    }
    fn capture(&mut self) -> bool {
        if self.backend.state.get() != State::Activated {
            return false;
        }
        self.backend.state.set(State::Remote);
        true
    }
    fn release(&mut self, point: Point) {
        if self.backend.state.replace(State::Local) == State::Remote {
            let _ = self.capture.send(Capture::Release(point));
        }
    }
    fn inject(&mut self, mut input: Input) {
        // Keep emulated motion one pixel inside the capture barrier. Physical
        // motion can still cross it to take over from the other computer.
        if let Some(edge) = self.edge
            && let Input::Enter(p) | Input::Move(p) = &mut input
        {
            let g = self.geometry();
            if !g.valid() {
                return;
            }
            *p = g.clamp(p.0, p.1);
            if edge.contains(g, *p) && edge.side.distance(g, p.0.into(), p.1.into()) == 0 {
                *p = edge.side.opposite().entry(g, g, *p, 1);
            }
        }
        let _ = self.input.send(input);
    }
    fn set_clipboard(&mut self, data: Clipboard) {
        self.clipboard.send_replace(Some(data));
    }
}

pub async fn choose_side(dir: PathBuf) -> anyhow::Result<Side> {
    let (platform, mut events, worker) = start(dir, true);
    tokio::pin!(worker);
    loop {
        tokio::select! {
            result = &mut worker => { result?; anyhow::bail!("input capture stopped"); }
            event = crate::session::event(&mut events) => {
                if let Event::Position(point) = event?
                    && let Some(side) = Side::at(platform.capture_geometry(), point) {
                    return Ok(side);
                }
            }
        }
    }
}

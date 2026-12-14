use bytes::Bytes;
use serde::{Deserialize, Serialize};

pub type Point = (i16, i16);
pub const CLIPBOARD_LIMIT: usize = 3 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Clipboard {
    Text { text: String, html: Option<String> },
    Png(Bytes),
}
impl Clipboard {
    pub fn valid(&self) -> bool {
        match self {
            Self::Text { text, html } => {
                text.len() + html.as_ref().map_or(0, String::len) <= CLIPBOARD_LIMIT
            }
            Self::Png(bytes) => {
                bytes.len() <= CLIPBOARD_LIMIT && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenGeometry {
    pub x: i16,
    pub y: i16,
    pub width: i16,
    pub height: i16,
}

impl ScreenGeometry {
    pub fn valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.x.checked_add(self.width - 1).is_some()
            && self.y.checked_add(self.height - 1).is_some()
    }
    pub fn center(self) -> Point {
        (
            self.x.saturating_add(self.width / 2),
            self.y.saturating_add(self.height / 2),
        )
    }
    pub fn clamp(self, x: i16, y: i16) -> Point {
        (
            x.clamp(self.x, self.x.saturating_add(self.width.max(1) - 1)),
            y.clamp(self.y, self.y.saturating_add(self.height.max(1) - 1)),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Monitor {
    pub id: u32,
    pub bounds: ScreenGeometry,
}

impl Monitor {
    pub fn exposed(self, side: Side, screens: &[Self]) -> bool {
        let a = self.bounds;
        !screens.iter().any(|s| {
            let b = s.bounds;
            let (x, y, w, h) = (
                i32::from(a.x),
                i32::from(a.y),
                i32::from(a.width),
                i32::from(a.height),
            );
            let (u, v, r, t) = (
                i32::from(b.x),
                i32::from(b.y),
                i32::from(b.width),
                i32::from(b.height),
            );
            match side {
                Side::Left | Side::Right => {
                    y < v + t
                        && v < y + h
                        && if side == Side::Left {
                            u + r == x
                        } else {
                            x + w == u
                        }
                }
                Side::Top | Side::Bottom => {
                    x < u + r
                        && u < x + w
                        && if side == Side::Top {
                            v + t == y
                        } else {
                            y + h == v
                        }
                }
            }
        })
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    pub fn at(g: ScreenGeometry, (x, y): Point) -> Option<Self> {
        if !g.valid() {
            return None;
        }
        let mut edges = Self::ALL
            .into_iter()
            .filter(|s| s.distance(g, x.into(), y.into()) <= 0);
        let first = edges.next()?;
        // A corner doesn't tell us which side the other computer is on.
        edges.next().is_none().then_some(first)
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
    // Zero is the outermost pixel. A negative distance means crossing out.
    pub fn distance(self, g: ScreenGeometry, x: i32, y: i32) -> i32 {
        let x = x - i32::from(g.x);
        let y = y - i32::from(g.y);
        match self {
            Self::Left => x,
            Self::Right => i32::from(g.width) - 1 - x,
            Self::Top => y,
            Self::Bottom => i32::from(g.height) - 1 - y,
        }
    }
    /// Map the parallel coordinate between desktops with different sizes and origins.
    pub fn entry(
        self,
        from: ScreenGeometry,
        to: ScreenGeometry,
        (x, y): Point,
        inset: i16,
    ) -> Point {
        fn scale(v: i16, origin: i16, size: i16, start: i16, len: i16) -> i16 {
            let offset = (i32::from(v) - i32::from(origin)).clamp(0, i32::from(size) - 1);
            start.saturating_add(
                (((2 * offset + 1) * i32::from(len)) / (2 * i32::from(size))) as i16,
            )
        }
        let x = scale(x, from.x, from.width, to.x, to.width);
        let y = scale(y, from.y, from.height, to.y, to.height);
        let (right, bottom) = to.clamp(i16::MAX, i16::MAX);
        match self {
            Self::Left => (right.saturating_sub(inset).max(to.x), y),
            Self::Right => (to.x.saturating_add(inset).min(right), y),
            Self::Top => (x, bottom.saturating_sub(inset).max(to.y)),
            Self::Bottom => (x, to.y.saturating_add(inset).min(bottom)),
        }
    }
}

/// Key codes use Linux evdev numbering. Mouse buttons use Quartz order, starting at zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    Enter(Point),
    Leave,
    Move(Point),
    Button { button: u8, down: bool },
    Wheel(i16, i16),
    Key { code: u16, down: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    #[cfg(target_os = "macos")]
    LocalPointer,
    CaptureLost,
    Position(Point),
    Motion(i16, i16),
    Input(Input),
    Clipboard(Clipboard),
    ShapeChanged(ScreenGeometry),
    #[cfg(target_os = "macos")]
    Error(String),
}

pub type Events = tokio::sync::mpsc::UnboundedSender<Event>;

pub trait Platform {
    fn monitors(&self) -> Vec<Monitor> {
        vec![Monitor {
            id: 0,
            bounds: self.geometry(),
        }]
    }
    fn connection(&mut self, _remote: Option<crate::session::Connection<'_>>) {}
    fn geometry(&self) -> ScreenGeometry;
    // Portal capture zones and EIS absolute coordinates may differ.
    fn capture_geometry(&self) -> ScreenGeometry {
        self.geometry()
    }
    fn set_edge(&mut self, edge: Option<crate::position::Edge>);
    fn set_cursor_idle(&mut self, _idle: bool) {}
    fn capture(&mut self) -> bool;
    fn release(&mut self, point: Point);
    fn inject(&mut self, input: Input);
    fn set_clipboard(&mut self, data: Clipboard);
}

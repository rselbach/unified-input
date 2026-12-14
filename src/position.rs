use crate::input::{Point, ScreenGeometry, Side};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub paired: Side,
    pub position: Option<Position>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    side: Side,
    offset: Option<Offset>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Offset {
    Pixels(i16),
    Percent(i8),
}

impl Position {
    pub fn parse(side: &str, offset: Option<&str>) -> Result<Self> {
        let side = match side {
            "left" => Side::Left,
            "right" => Side::Right,
            "top" => Side::Top,
            "bottom" => Side::Bottom,
            _ => bail!("expected left, right, top or bottom"),
        };
        let offset = offset
            .map(|s| -> Result<Offset> {
                if let Some(n) = s.strip_suffix('%') {
                    Ok(Offset::Percent(
                        n.parse().context("expected a whole percentage, e.g. 50%")?,
                    ))
                } else {
                    Ok(Offset::Pixels(s.parse().context(
                        "expected a signed pixel offset or percentage, e.g. -120 or 50%",
                    )?))
                }
            })
            .transpose()?;
        let position = Self { side, offset };
        position.validate()?;
        Ok(position)
    }

    pub fn validate(self) -> Result<()> {
        match self.offset {
            Some(Offset::Percent(n)) => ensure!(
                (-99..=99).contains(&n),
                "percentage must be between -99% and 99%"
            ),
            Some(Offset::Pixels(n)) => {
                ensure!(n.unsigned_abs() < i16::MAX as u16, "pixel offset too large")
            }
            None => (),
        }
        Ok(())
    }
}

impl std::fmt::Display for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(Position { side, offset }) = self.position else {
            return write!(f, "Paired edge: {:?} (no local override)", self.paired);
        };
        write!(f, "Other computer: {side:?}")?;
        let axis = match side {
            Side::Left | Side::Right => "vertical",
            Side::Top | Side::Bottom => "horizontal",
        };
        match offset {
            None => write!(f, ", full edge"),
            Some(Offset::Pixels(n)) => write!(f, ", {axis} offset {n} px"),
            Some(Offset::Percent(n)) => write!(f, ", {axis} offset {n}%"),
        }
    }
}

/// Half-open interval along a desktop edge, relative to its logical origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub side: Side,
    start: i32,
    end: i32,
    size: i32,
}

impl Edge {
    pub fn full(side: Side) -> Self {
        Self {
            side,
            start: 0,
            end: 1,
            size: 1,
        }
    }

    pub fn contains(self, g: ScreenGeometry, (x, y): Point) -> bool {
        let bounds = self.crop(g);
        let (cx, cy) = bounds.clamp(x, y);
        match self.side {
            Side::Left | Side::Right => y == cy,
            Side::Top | Side::Bottom => x == cx,
        }
    }

    // The Wayland portal can report a different origin and scale than EIS.
    // Crop in the coordinate space that will actually receive the event.
    pub fn crop(self, mut g: ScreenGeometry) -> ScreenGeometry {
        let (origin, length) = match self.side {
            Side::Left | Side::Right => (&mut g.y, &mut g.height),
            Side::Top | Side::Bottom => (&mut g.x, &mut g.width),
        };
        let scale = |n: i32| n * i32::from(*length) / self.size;
        let start = scale(self.start);
        let end = scale(self.end);
        *origin += start as i16;
        *length = (end - start).max(1) as i16;
        g
    }
}

impl Layout {
    pub fn paired(paired: Side) -> Self {
        Self {
            paired,
            position: None,
        }
    }

    pub fn edges(
        self,
        local: ScreenGeometry,
        peer: Self,
        remote: ScreenGeometry,
    ) -> Result<(Edge, Edge)> {
        match (self.position, peer.position) {
            (None, None) => Ok((Edge::full(self.paired), Edge::full(peer.paired))),
            (Some(p), None) => p.edges(local, remote),
            (None, Some(p)) => {
                // A percentage always refers to the desktop that set it.
                let (there, here) = p.edges(remote, local)?;
                Ok((here, there))
            }
            (Some(_), Some(_)) => {
                bail!("both computers set a position, run `unified-input position reset` on one")
            }
        }
    }
}

impl Position {
    fn edges(self, local: ScreenGeometry, remote: ScreenGeometry) -> Result<(Edge, Edge)> {
        self.validate()?;
        let side = self.side;
        let Some(offset) = self.offset else {
            return Ok((Edge::full(side), Edge::full(side.opposite())));
        };
        let size = |g: ScreenGeometry| {
            i32::from(match side {
                Side::Left | Side::Right => g.height,
                Side::Top | Side::Bottom => g.width,
            })
        };
        let (a, b) = (size(local), size(remote));
        let shift = match offset {
            Offset::Pixels(n) => i32::from(n),
            Offset::Percent(n) => a * i32::from(n) / 100,
        };
        // Intersect [0, a) with [shift, shift + b) in local coordinates.
        let start = shift.max(0);
        let end = a.min(shift + b);
        ensure!(
            start < end,
            "desktops do not overlap, reduce the offset or run `unified-input position reset`"
        );
        Ok((
            Edge {
                side,
                start,
                end,
                size: a,
            },
            Edge {
                side: side.opposite(),
                start: start - shift,
                end: end - shift,
                size: b,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_offsets_use_logical_pixels_and_zero_is_distinct_from_full_edge() {
        let troy = ScreenGeometry {
            x: -80,
            y: 0,
            width: 80,
            height: 60,
        };
        let abed = ScreenGeometry {
            x: 30,
            y: -50,
            width: 200,
            height: 50,
        };
        for (offset, start, length) in [
            (None, 30, 200),
            (Some("0"), 30, 80),
            (Some("-120"), 150, 80),
        ] {
            let position = Position::parse("top", offset).unwrap();
            let (here, there) = position.edges(troy, abed).unwrap();
            assert_eq!(here.crop(troy), troy);
            assert_eq!(there.side, Side::Bottom);
            assert_eq!(
                there.crop(abed),
                ScreenGeometry {
                    x: start,
                    width: length,
                    ..abed
                }
            );
        }
    }

    #[test]
    fn reject_invalid_or_conflicting_positions() {
        for offset in ["", "12px", "2.5%", "100%", "-100%", "-32768", "32767"] {
            assert!(Position::parse("bottom", Some(offset)).is_err());
        }
        assert!(Position::parse("diagonal", None).is_err());
        let layout = Layout {
            paired: Side::Right,
            position: Some(Position::parse("bottom", Some("10")).unwrap()),
        };
        let peer = Layout {
            paired: Side::Left,
            ..layout
        };
        let g = ScreenGeometry {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        assert!(layout.edges(g, peer, g).is_err());
    }
}

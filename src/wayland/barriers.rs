use crate::input::{
    ScreenGeometry,
    Side::{self, *},
};
use crate::position::Edge;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarrierSpec {
    pub id: u32,
    pub side: Side,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
    pub zone: Zone,
}

// Inclusive pixel bounds. Right and bottom portal fences are one pixel beyond them.
#[derive(Clone, Copy)]
struct Bounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Zone {
    fn bounds(self) -> Option<Bounds> {
        Some(Bounds {
            left: self.x,
            top: self.y,
            right: self.x.checked_add_unsigned(self.width.checked_sub(1)?)?,
            bottom: self.y.checked_add_unsigned(self.height.checked_sub(1)?)?,
        })
    }
}
impl Bounds {
    fn union(zones: impl Iterator<Item = Zone>) -> Option<Self> {
        zones.filter_map(Zone::bounds).reduce(|a, b| Self {
            left: a.left.min(b.left),
            top: a.top.min(b.top),
            right: a.right.max(b.right),
            bottom: a.bottom.max(b.bottom),
        })
    }
    fn pin(self, side: Side, (mut x, mut y): (i32, i32), inset: i32) -> (i32, i32) {
        match side {
            Left => x = self.left.saturating_add(inset),
            Right => x = self.right.saturating_sub(inset),
            Top => y = self.top.saturating_add(inset),
            Bottom => y = self.bottom.saturating_sub(inset),
        }
        (
            x.clamp(self.left, self.right),
            y.clamp(self.top, self.bottom),
        )
    }
}

pub fn compute_zones_bounds(zones: &[Zone]) -> Option<ScreenGeometry> {
    let b = Bounds::union(zones.iter().copied())?;
    Some(ScreenGeometry {
        x: b.left.try_into().ok()?,
        y: b.top.try_into().ok()?,
        width: (b.right.abs_diff(b.left).checked_add(1)?).try_into().ok()?,
        height: (b.bottom.abs_diff(b.top).checked_add(1)?).try_into().ok()?,
    })
}

pub fn build_barriers(zones: &[Zone], active: &[Edge]) -> Vec<BarrierSpec> {
    let mut result = Vec::new();
    let Some(desktop) = compute_zones_bounds(zones).filter(|g| g.valid()) else {
        return result;
    };
    let (right, bottom) = desktop.clamp(i16::MAX, i16::MAX);
    for &zone in zones {
        let Some(Bounds {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }) = zone.bounds()
        else {
            continue;
        };
        for &edge in active {
            let bounds = edge.crop(desktop);
            let (end_x, end_y) = bounds.clamp(i16::MAX, i16::MAX);
            let x1 = l.max(bounds.x.into());
            let x2 = r.min(end_x.into());
            let y1 = t.max(bounds.y.into());
            let y2 = b.min(end_y.into());
            if x1 > x2 || y1 > y2 {
                continue;
            }
            let (x1, y1, x2, y2) = match edge.side {
                Left if l == i32::from(desktop.x) => (l, y1, l, y2),
                Right if r == i32::from(right) => (r + 1, y1, r + 1, y2),
                Top if t == i32::from(desktop.y) => (x1, t, x2, t),
                Bottom if b == i32::from(bottom) => (x1, b + 1, x2, b + 1),
                _ => continue,
            };
            result.push(BarrierSpec {
                id: result.len() as u32 + 1,
                side: edge.side,
                x1,
                y1,
                x2,
                y2,
                zone,
            });
        }
    }
    result
}

pub fn map_activation_position(
    cursor: Option<(f64, f64)>,
    barrier_id: Option<u32>,
    barriers: &[BarrierSpec],
    desktop: ScreenGeometry,
) -> (i16, i16) {
    let (cx, cy) = desktop.center();
    let (x, y) = cursor.unwrap_or((cx.into(), cy.into()));
    let Some(barrier) = barriers.iter().find(|b| Some(b.id) == barrier_id) else {
        return desktop.clamp(x as i16, y as i16);
    };
    // A portal may give us only the barrier ID. Keep the fallback point
    // inside that segment even when it doesn't include the desktop center.
    let x = (x as i32).clamp(barrier.x1, barrier.x2);
    let y = (y as i32).clamp(barrier.y1, barrier.y2);
    let (x, y) = barrier.zone.bounds().unwrap().pin(barrier.side, (x, y), 0);
    (x as i16, y as i16)
}

pub fn compute_release_position(x: i16, y: i16, barriers: &[BarrierSpec]) -> Option<(f64, f64)> {
    let side = barriers.first()?.side;
    let (x, y) = (i32::from(x), i32::from(y));
    let zone = barriers
        .iter()
        .filter_map(|b| b.zone.bounds())
        .min_by_key(|z| match side {
            Left | Right => y.abs_diff(y.clamp(z.top, z.bottom)),
            Top | Bottom => x.abs_diff(x.clamp(z.left, z.right)),
        })?;
    let (x, y) = zone.pin(side, (x, y), 1);
    Some((x.into(), y.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    const TROY: Zone = Zone {
        x: -100,
        y: 0,
        width: 100,
        height: 50,
    };
    const ABED: Zone = Zone {
        x: 0,
        y: 0,
        width: 100,
        height: 50,
    };
    #[test]
    fn no_internal_fences() {
        let zones = [TROY, ABED];
        assert_eq!(
            compute_zones_bounds(&zones),
            Some(ScreenGeometry {
                x: -100,
                y: 0,
                width: 200,
                height: 50
            })
        );
        assert!(build_barriers(&zones, &[]).is_empty());
        assert_eq!(build_barriers(&zones, &Side::ALL.map(Edge::full)).len(), 6);
        for (side, expected) in [
            (Left, vec![(-100, 0, -100, 49)]),
            (Right, vec![(100, 0, 100, 49)]),
            (Top, vec![(-100, 0, -1, 0), (0, 0, 99, 0)]),
            (Bottom, vec![(-100, 50, -1, 50), (0, 50, 99, 50)]),
        ] {
            let fences = build_barriers(&zones, &[Edge::full(side)]);
            assert_eq!(
                fences
                    .iter()
                    .map(|b| (b.x1, b.y1, b.x2, b.y2))
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
    #[test]
    fn activation_and_release_use_the_outer_pixel_and_one_pixel_inset() {
        let zones = [TROY, ABED];
        let b = build_barriers(&zones, &[Edge::full(Right)]);
        let g = compute_zones_bounds(&zones).unwrap();
        assert_eq!(
            map_activation_position(Some((100., 20.)), Some(1), &b, g),
            (99, 20)
        );
        assert_eq!(compute_release_position(99, 20, &b), Some((98., 20.)));
        let b = build_barriers(&[TROY, Zone { x: 20, ..ABED }], &[Edge::full(Top)]);
        assert_eq!(compute_release_position(2, 0, &b), Some((-1., 1.)));
        assert_eq!(compute_release_position(16, 0, &b), Some((20., 1.)));
    }
    #[test]
    fn asymmetric_monitors_use_all_zones_even_with_one_barrier() {
        let troy = Zone {
            x: 0,
            y: 0,
            width: 1920,
            height: 1800,
        };
        let abed = Zone {
            x: 1920,
            height: 900,
            ..troy
        };
        let zones = [troy, abed];
        let bounds = compute_zones_bounds(&zones).unwrap();
        let b = build_barriers(&zones, &[Edge::full(Right)]);
        assert_eq!(b.len(), 1);
        assert_eq!(
            map_activation_position(Some((3840., 450.)), Some(b[0].id), &b, bounds),
            (3839, 450)
        );
        assert_eq!(compute_release_position(3839, 450, &b), Some((3838., 450.)));
    }
    #[test]
    fn clipped_barriers_follow_portal_scale_and_skip_unshared_zones() {
        use crate::position::{Layout, Position};
        let zones = [TROY, ABED];
        let logical = ScreenGeometry {
            x: 0,
            y: 0,
            width: 400,
            height: 100,
        };
        let layout = Layout {
            position: Some(Position::parse("top", Some("75%")).unwrap()),
            ..Layout::paired(Top)
        };
        let (edge, _) = layout
            .edges(logical, Layout::paired(Bottom), logical)
            .unwrap();
        let fences = build_barriers(&zones, &[edge]);
        assert_eq!(fences.len(), 1);
        assert_eq!(fences[0].zone, ABED);
        assert_eq!((fences[0].x1, fences[0].x2), (50, 99));
        let desktop = compute_zones_bounds(&zones).unwrap();
        assert_eq!(
            map_activation_position(None, Some(1), &fences, desktop),
            (50, 0)
        );
    }

    #[test]
    fn invalid_and_empty_zones() {
        assert!(build_barriers(&[Zone { height: 0, ..ABED }], &[Edge::full(Right)]).is_empty());
        assert_eq!(compute_zones_bounds(&[]), None);
        assert_eq!(
            compute_zones_bounds(&[Zone {
                width: u32::MAX,
                ..ABED
            }]),
            None
        );
        assert_eq!(compute_release_position(0, 0, &[]), None);
    }
}

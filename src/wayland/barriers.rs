use crate::input::{
    ScreenGeometry,
    Side::{self, *},
};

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

pub fn build_barriers(zones: &[Zone], active: &[Side]) -> Vec<BarrierSpec> {
    let mut result = Vec::new();
    let Some(all) = Bounds::union(zones.iter().copied()) else {
        return result;
    };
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
        let mut add = |side, x1, y1, x2, y2| {
            if active.contains(&side) {
                result.push(BarrierSpec {
                    id: result.len() as u32 + 1,
                    side,
                    x1,
                    y1,
                    x2,
                    y2,
                    zone,
                });
            }
        };
        if l == all.left {
            add(Left, l, t, l, b);
        }
        if r == all.right
            && let Some(x) = r.checked_add(1)
        {
            add(Right, x, t, x, b);
        }
        if t == all.top {
            add(Top, l, t, r, t);
        }
        if b == all.bottom
            && let Some(y) = b.checked_add(1)
        {
            add(Bottom, l, y, r, y);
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
    let (x, y) = barrier
        .zone
        .bounds()
        .unwrap()
        .pin(barrier.side, (x as i32, y as i32), 0);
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
        assert_eq!(build_barriers(&zones, &Side::ALL).len(), 6);
        for (side, expected) in [
            (Left, vec![(-100, 0, -100, 49)]),
            (Right, vec![(100, 0, 100, 49)]),
            (Top, vec![(-100, 0, -1, 0), (0, 0, 99, 0)]),
            (Bottom, vec![(-100, 50, -1, 50), (0, 50, 99, 50)]),
        ] {
            let fences = build_barriers(&zones, &[side]);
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
        let b = build_barriers(&zones, &[Right]);
        let g = compute_zones_bounds(&zones).unwrap();
        assert_eq!(
            map_activation_position(Some((100., 20.)), Some(1), &b, g),
            (99, 20)
        );
        assert_eq!(compute_release_position(99, 20, &b), Some((98., 20.)));
        let b = build_barriers(&[TROY, Zone { x: 20, ..ABED }], &[Top]);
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
        let b = build_barriers(&zones, &[Right]);
        assert_eq!(b.len(), 1);
        assert_eq!(
            map_activation_position(Some((3840., 450.)), Some(b[0].id), &b, bounds),
            (3839, 450)
        );
        assert_eq!(compute_release_position(3839, 450, &b), Some((3838., 450.)));
    }
    #[test]
    fn invalid_and_empty_zones() {
        assert!(build_barriers(&[Zone { height: 0, ..ABED }], &[Right]).is_empty());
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

#[derive(Default, Debug)]
pub struct ScrollAccumulator {
    smooth: [f64; 2],
    discrete: [f64; 2],
}
impl ScrollAccumulator {
    fn add(remainder: &mut [f64; 2], dx: f64, dy: f64) -> (i16, i16) {
        fn axis(rest: &mut f64, delta: f64) -> i16 {
            if !delta.is_finite() {
                return 0;
            }
            let sum = *rest + delta;
            *rest = sum % 120.;
            -((sum / 120.).trunc().clamp(-273., 273.) as i16) * 120
        }
        (axis(&mut remainder[0], dx), axis(&mut remainder[1], dy))
    }
    pub fn continuous(&mut self, dx: f64, dy: f64) -> (i16, i16) {
        Self::add(&mut self.smooth, dx * 12., dy * 12.)
    }
    pub fn discrete(&mut self, dx: i32, dy: i32) -> (i16, i16) {
        Self::add(&mut self.discrete, dx.into(), dy.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scroll_remainders_are_independent_and_signed() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.continuous(-2.5, 9.), (0, 0));
        assert_eq!(a.discrete(60, -119), (0, 0));
        assert_eq!(a.continuous(-7.5, 12.), (120, -240));
        assert_eq!(a.discrete(61, -1), (-120, 120));
        assert_eq!(a.discrete(-120, 240), (0, -240));
        assert_eq!(a.continuous(0., -11.), (0, 120));
    }
}

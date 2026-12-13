pub fn capture_scroll(delta: f64, scaling: f64) -> i16 {
    (120.0 * (1.0 + scaling.max(0.0)) * delta) as i16
}

#[derive(Default)]
pub struct ScrollRemainder {
    x: i32,
    y: i32,
}
impl ScrollRemainder {
    pub fn lines(&mut self, dx: i16, dy: i16) -> (i32, i32) {
        fn axis(pending: &mut i32, delta: i16) -> i32 {
            let sum = *pending + i32::from(delta);
            *pending = sum % 120;
            sum / 120
        }
        (axis(&mut self.x, dx), axis(&mut self.y, dy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_scales_and_saturates() {
        assert_eq!(capture_scroll(-2., 0.5), -360);
        assert_eq!(capture_scroll(0.25, -1.), 30);
        assert_eq!(capture_scroll(300., 0.), i16::MAX);
        assert_eq!(capture_scroll(-300., 0.), i16::MIN);
    }

    #[test]
    fn line_remainders_are_signed_and_independent() {
        let mut s = ScrollRemainder::default();
        assert_eq!(s.lines(119, -239), (0, -1));
        assert_eq!(s.lines(-118, -1), (0, -1));
        assert_eq!(s.lines(119, 120), (1, 1));
        let mut total = 0;
        for _ in 0..120 {
            total += s.lines(i16::MIN, 0).0;
        }
        assert_eq!(total, i32::from(i16::MIN));
    }
}

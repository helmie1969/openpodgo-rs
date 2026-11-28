//! GUI zoom factor: limits, rounding and display (pure logic, unit-tested).

/// Smallest allowed zoom factor (75 %).
pub const MIN: f32 = 0.75;
/// Largest allowed zoom factor (250 %).
pub const MAX: f32 = 2.5;
/// Slider step (5 %).
pub const STEP: f32 = 0.05;
/// Default zoom factor (100 % = system scaling).
pub const DEFAULT: f32 = 1.0;

/// Bring any zoom value into `MIN..=MAX`, rounded to `STEP`.
/// Non-finite values (NaN, ∞) fall back to `DEFAULT`.
pub fn sanitize(z: f32) -> f32 {
    if !z.is_finite() {
        return DEFAULT;
    }
    // Divide by the step count (instead of multiplying by STEP) so that
    // e.g. 1.5 comes out exactly and not as 1.5000001.
    let steps_per_unit = (1.0 / STEP).round();
    ((z.clamp(MIN, MAX) * steps_per_unit).round() / steps_per_unit).clamp(MIN, MAX)
}

/// Zoom factor as whole percent for display.
pub fn percent(z: f32) -> u32 {
    (z * 100.0).round().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_hundred_percent() {
        assert_eq!(DEFAULT, 1.0);
        assert_eq!(sanitize(DEFAULT), 1.0);
        assert_eq!(percent(DEFAULT), 100);
    }

    #[test]
    fn steps_of_five_percent() {
        assert_eq!(sanitize(1.5), 1.5);
        assert_eq!(sanitize(1.52), 1.5);
        assert_eq!(sanitize(1.53), 1.55);
        assert_eq!(percent(sanitize(1.52)), 150);
        // egui keyboard zoom works in 10 % steps; these stay unchanged.
        assert_eq!(percent(sanitize(1.1)), 110);
        assert_eq!(percent(sanitize(2.4)), 240);
    }

    #[test]
    fn sanitize_clamps_and_handles_nan() {
        assert_eq!(sanitize(0.0), MIN);
        assert_eq!(sanitize(-3.0), MIN);
        assert_eq!(sanitize(10.0), MAX);
        assert_eq!(sanitize(2.6), MAX);
        assert_eq!(sanitize(0.7), MIN);
        assert_eq!(sanitize(f32::NAN), DEFAULT);
        assert_eq!(sanitize(f32::INFINITY), DEFAULT);
        assert_eq!(sanitize(f32::NEG_INFINITY), DEFAULT);
        assert_eq!(percent(MIN), 75);
        assert_eq!(percent(MAX), 250);
    }
}

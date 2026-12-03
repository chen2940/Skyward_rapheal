pub fn level(level: Option<f32>, top: u32, stock_range: bool) -> u32 {
    level.map_or(0, |level| {
        let position = level.clamp(0.0, 1.0);
        let (floor, intensity) = if stock_range {
            (2.min(top), position.powf(2.2))
        } else {
            (0, position)
        };
        (floor + (intensity * (top - floor) as f32).round() as u32).clamp(1.min(top), top)
    })
}

#[cfg(test)]
#[test]
fn raphael_backlight_spans_the_slider_without_reaching_zero_while_lit() {
    let levels: Vec<_> = (0..=100).map(|position| level(Some(position as f32 / 100.0), 4095, true)).collect();
    assert_eq!(level(None, 4095, true), 0);
    assert_eq!(levels[0], 2);
    assert_eq!(levels[100], 4095);
    assert!(levels.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(levels[25] < levels[50] && levels[50] < levels[75]);
}

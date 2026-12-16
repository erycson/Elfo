//! `wp_viewporter`: a part of the buffer shown at another size, as games do to fill the screen
//! with a picture of a lower resolution. The nearest pixel is taken.

/// The part of the buffer to show: left, top, width and height, in 24.8 fixed point.
pub type Source = [i32; 4];

/// The pixels of a `width` by `height` picture, cut to `source` (none: all of it) and brought to
/// `to`. Nothing if the cut is outside the picture or the picture is not whole.
pub fn viewed(
    pixels: &[u8],
    (width, height): (u32, u32),
    source: Option<Source>,
    to: (u32, u32),
) -> Option<Vec<u8>> {
    let whole = [0, 0, width as i32 * 256, height as i32 * 256];
    let [x, y, w, h] = source.unwrap_or(whole).map(i64::from);
    let inside = x >= 0
        && y >= 0
        && w > 0
        && h > 0
        && x + w <= i64::from(width) * 256
        && y + h <= i64::from(height) * 256;
    if !inside || pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    // Which pixel of the buffer is at the middle of each pixel shown.
    let pick = |n: u32, from: i64, size: i64, all: u32| -> usize {
        let at = from + (i64::from(n) * 2 + 1) * size / (i64::from(all) * 2);
        (at / 256) as usize
    };
    let columns: Vec<usize> = (0..to.0).map(|n| pick(n, x, w, to.0) * 4).collect();
    let mut out = Vec::with_capacity(to.0 as usize * to.1 as usize * 4);
    for n in 0..to.1 {
        let start = pick(n, y, h, to.1) * width as usize * 4;
        let row = &pixels[start..start + width as usize * 4];
        for &at in &columns {
            out.extend_from_slice(&row[at..at + 4]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_a_picture_is_stretched() {
        // Two by two: one byte value per pixel.
        let p: Vec<u8> = (1..=4).flat_map(|v| [v; 4]).collect();
        let values = |out: Option<Vec<u8>>| -> Vec<u8> {
            out.unwrap_or_default().iter().copied().step_by(4).collect()
        };
        let twice = values(viewed(&p, (2, 2), None, (4, 2)));
        assert_eq!(twice, [1, 1, 2, 2, 3, 3, 4, 4]);
        // The right column.
        let source = Some([256, 0, 256, 512]);
        assert_eq!(values(viewed(&p, (2, 2), source, (1, 2))), [2, 4]);
        assert!(viewed(&p, (2, 2), Some([256, 0, 512, 512]), (1, 1)).is_none());
    }
}

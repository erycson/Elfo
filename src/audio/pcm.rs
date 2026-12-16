//! Sample formats of PulseAudio to and from the 32-bit floats the Windows side plays and records.

/// Bytes of one sample of a format (`pa_sample_format_t`), `None` for one there is not.
pub fn size(format: u8) -> Option<usize> {
    match format {
        0..=2 => Some(1),
        3 | 4 => Some(2),
        5..=8 | 11 | 12 => Some(4),
        9 | 10 => Some(3),
        _ => None,
    }
}

/// The big-endian formats are the little-endian ones with the bytes of a sample reversed.
fn swapped(format: u8) -> bool {
    matches!(format, 4 | 6 | 8 | 10 | 12)
}

/// One sample, of [`size`] bytes, as a float in -1..1.
pub fn decode(format: u8, sample: &[u8]) -> f32 {
    let mut b = [0u8; 4];
    b[..sample.len()].copy_from_slice(sample);
    if swapped(format) {
        b[..sample.len()].reverse();
    }
    let int = i32::from_le_bytes(b);
    match format {
        0 => (f32::from(b[0]) - 128.0) / 128.0,
        1 => f32::from(a_law(b[0])) / 32768.0,
        2 => f32::from(mu_law(b[0])) / 32768.0,
        3 | 4 => f32::from(int as i16) / 32768.0,
        5 | 6 => f32::from_le_bytes(b),
        7 | 8 => int as f32 / 2_147_483_648.0,
        // 24 bits, packed or in the low three bytes of four.
        _ => (int << 8 >> 8) as f32 / 8_388_608.0,
    }
}

/// Appends a float to `out` in the format.
pub fn encode(format: u8, value: f32, out: &mut Vec<u8>) {
    let v = value.clamp(-1.0, 1.0);
    let at = out.len();
    let scaled = |top: f32| (v * top).min(top - 1.0) as i32;
    match format {
        0 => out.push((scaled(128.0) + 128) as u8),
        1 => out.push(to_law(scaled(32768.0), a_law)),
        2 => out.push(to_law(scaled(32768.0), mu_law)),
        3 | 4 => out.extend_from_slice(&(scaled(32768.0) as i16).to_le_bytes()),
        5 | 6 => out.extend_from_slice(&v.to_le_bytes()),
        7 | 8 => {
            let n = (f64::from(v) * 2_147_483_648.0).min(2_147_483_647.0) as i32;
            out.extend_from_slice(&n.to_le_bytes());
        }
        9 | 10 => out.extend_from_slice(&scaled(8_388_608.0).to_le_bytes()[..3]),
        _ => out.extend_from_slice(&scaled(8_388_608.0).to_le_bytes()),
    }
    if swapped(format) {
        out[at..].reverse();
    }
}

/// G.711 A-law to 16 bits.
fn a_law(code: u8) -> i16 {
    let c = code ^ 0x55;
    let (segment, mut value) = ((c >> 4) & 7, i16::from(c & 0x0f) << 4);
    value += if segment == 0 { 8 } else { 0x108 };
    if segment > 1 {
        value <<= segment - 1;
    }
    if c & 0x80 != 0 { value } else { -value }
}

/// G.711 μ-law to 16 bits.
fn mu_law(code: u8) -> i16 {
    let c = !code;
    let value = (((i16::from(c & 0x0f) << 3) + 0x84) << ((c >> 4) & 7)) - 0x84;
    if c & 0x80 != 0 { -value } else { value }
}

/// The code whose value is nearest: recording in a companded format is rare enough to search.
fn to_law(value: i32, law: fn(u8) -> i16) -> u8 {
    (0..=u8::MAX)
        .min_by_key(|&c| (i32::from(law(c)) - value).abs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_returns_what_it_was_given() {
        for format in 0..=12 {
            let n = size(format).expect("known");
            for value in [-0.5f32, 0.0, 0.5] {
                let mut out = Vec::new();
                encode(format, value, &mut out);
                assert_eq!(out.len(), n, "format {format}");
                let back = decode(format, &out);
                assert!((back - value).abs() < 0.04, "format {format}: {back}");
            }
        }
        assert_eq!(size(13), None);
    }

    #[test]
    fn big_endian_is_little_endian_reversed() {
        let mut out = Vec::new();
        encode(4, 0.5, &mut out);
        assert_eq!(out, [0x40, 0x00]);
        assert_eq!(decode(3, &[0x00, 0x40]), 0.5);
    }
}

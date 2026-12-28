/// Parses `(width, height)` from a PNG header (8-byte signature + IHDR chunk).
pub fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 24 || bytes[..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Computes the scale factor needed so `max(width, height) <= max_edge`.
/// Used in CDP `Page.captureScreenshot` clip scaling to save 40%–70% vision tokens.
pub fn downscale_factor_for_max_edge(width: u32, height: u32, max_edge: u32) -> f64 {
    let longest = width.max(height);
    if longest == 0 || max_edge == 0 || longest <= max_edge {
        1.0
    } else {
        max_edge as f64 / longest as f64
    }
}

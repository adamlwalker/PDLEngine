//! JPEG input and the JPEG sink. Bytes are deterministic for a fixed quality.

use std::io::Cursor;

use jpeg_decoder::{Decoder, PixelFormat};
use jpeg_encoder::{ColorType, Encoder};

use crate::error::{io, limit, usage, Result};
use crate::graphics::Raster;

#[derive(Debug, Clone)]
pub struct DecodedJpeg {
    pub raster: Raster,
    pub cmyk: bool,
    /// Dots per inch from a JFIF header, or 72 when the file does not say.
    pub dpi_x: f64,
    pub dpi_y: f64,
}

pub fn decode(bytes: &[u8], memory_cap: u64) -> Result<DecodedJpeg> {
    let (dpi_x, dpi_y) = jfif_dpi(bytes);
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(memory_cap.min(usize::MAX as u64) as usize);
    let pixels = decoder.decode().map_err(|err| match err {
        jpeg_decoder::Error::Format(message) => io("E-jpeg", message),
        other => {
            let text = other.to_string();
            if text.to_ascii_lowercase().contains("limit") || text.to_ascii_lowercase().contains("large") {
                limit("E-image-size", text)
            } else {
                io("E-jpeg", text)
            }
        }
    })?;
    let info = decoder.info().ok_or_else(|| io("E-jpeg", "jpeg has no frame"))?;
    let orientation = decoder.exif_data().map(exif_orientation).unwrap_or(1);
    let (width, height, rgba, cmyk) = match info.pixel_format {
        PixelFormat::L8 => (info.width as u32, info.height as u32, expand_gray(&pixels), false),
        PixelFormat::L16 => {
            let gray = narrow_gray16(&pixels);
            (info.width as u32, info.height as u32, expand_gray(&gray), false)
        }
        PixelFormat::RGB24 => (info.width as u32, info.height as u32, expand_rgb(&pixels), false),
        PixelFormat::CMYK32 => (info.width as u32, info.height as u32, expand_cmyk(&pixels), true),
    };
    let raster = apply_orientation(width, height, rgba, orientation)?;
    Ok(DecodedJpeg { raster, cmyk, dpi_x, dpi_y })
}

pub fn encode(raster: &Raster, quality: u8, progressive: bool, gray: bool) -> Result<Vec<u8>> {
    if !(1..=100).contains(&quality) {
        return Err(usage("E-jpeg-quality", "jpeg-quality must be from 1 to 100"));
    }
    if raster.width > u16::MAX as u32 || raster.height > u16::MAX as u32 {
        return Err(limit("E-image-size", "jpeg dimensions exceed 65535"));
    }
    let (data, color) = if gray {
        let gray: Vec<u8> = raster.rgba.chunks(4).map(|p| p[0]).collect();
        (gray, ColorType::Luma)
    } else {
        let rgb: Vec<u8> = raster.rgba.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        (rgb, ColorType::Rgb)
    };
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, quality);
    encoder.set_progressive(progressive);
    encoder
        .encode(&data, raster.width as u16, raster.height as u16, color)
        .map_err(|err| io("E-jpeg", err.to_string()))?;
    Ok(out)
}

fn expand_gray(samples: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        rgba.extend_from_slice(&[*sample, *sample, *sample, 255]);
    }
    rgba
}

fn expand_rgb(samples: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(samples.len() / 3 * 4);
    for px in samples.chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    rgba
}

fn expand_cmyk(samples: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(samples.len());
    for px in samples.chunks_exact(4) {
        let c = px[0] as f64 / 255.0;
        let m = px[1] as f64 / 255.0;
        let y = px[2] as f64 / 255.0;
        let k = px[3] as f64 / 255.0;
        let r = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
        let g = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
        let b = ((1.0 - y) * (1.0 - k) * 255.0).round() as u8;
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    rgba
}

fn narrow_gray16(samples: &[u8]) -> Vec<u8> {
    samples
        .chunks_exact(2)
        .map(|pair| {
            let value = u16::from_be_bytes([pair[0], pair[1]]) as f64 / 65535.0 * 255.0;
            value.round() as u8
        })
        .collect()
}

/// JFIF APP0 density. Unit 1 is dots per inch. Anything else falls back to 72.
fn jfif_dpi(bytes: &[u8]) -> (f64, f64) {
    let mut i = 2;
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return (72.0, 72.0);
    }
    while i + 4 < bytes.len() && bytes[i] == 0xFF {
        let marker = bytes[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if len < 2 || i + 2 + len > bytes.len() {
            break;
        }
        let payload = &bytes[i + 4..i + 2 + len];
        if marker == 0xE0 && payload.starts_with(b"JFIF\0") && payload.len() >= 14 && payload[7] == 1 {
            let x = u16::from_be_bytes([payload[8], payload[9]]) as f64;
            let y = u16::from_be_bytes([payload[10], payload[11]]) as f64;
            if x > 0.0 && y > 0.0 {
                return (x, y);
            }
        }
        i += 2 + len;
    }
    (72.0, 72.0)
}

fn exif_orientation(exif: &[u8]) -> u16 {
    if exif.len() < 8 {
        return 1;
    }
    let le = exif.starts_with(b"II");
    if !le && !exif.starts_with(b"MM") {
        return 1;
    }
    let u16_at = |i: usize| -> u16 {
        let pair = [exif[i], exif[i + 1]];
        if le { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) }
    };
    let u32_at = |i: usize| -> u32 {
        let quad = [exif[i], exif[i + 1], exif[i + 2], exif[i + 3]];
        if le { u32::from_le_bytes(quad) } else { u32::from_be_bytes(quad) }
    };
    if u16_at(2) != 42 {
        return 1;
    }
    let mut ifd = u32_at(4) as usize;
    if ifd + 2 > exif.len() {
        return 1;
    }
    let count = u16_at(ifd) as usize;
    ifd += 2;
    for _ in 0..count {
        if ifd + 12 > exif.len() {
            break;
        }
        if u16_at(ifd) == 0x0112 {
            return u16_at(ifd + 8).clamp(1, 8);
        }
        ifd += 12;
    }
    1
}

fn apply_orientation(width: u32, height: u32, rgba: Vec<u8>, orientation: u16) -> Result<Raster> {
    if orientation <= 1 || orientation > 8 {
        return Ok(Raster { width, height, rgba });
    }
    let w = width as usize;
    let h = height as usize;
    let (nw, nh) = match orientation {
        5 | 6 | 7 | 8 => (height, width),
        _ => (width, height),
    };
    let mut out = vec![0u8; nw as usize * nh as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            let src = (y * w + x) * 4;
            let dst = (ny * nw as usize + nx) * 4;
            out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
        }
    }
    Ok(Raster { width: nw, height: nh, rgba: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn red_raster() -> Raster {
        Raster {
            width: 8,
            height: 8,
            rgba: vec![255, 0, 0, 255].repeat(64),
        }
    }

    #[test]
    fn covers_jpeg() {
        crate::covers!("FG10-REQ-001", "FG15-REQ-003", "SHR-010");
    }

    #[test]
    fn encode_is_stable_and_round_trips() {
        let raster = red_raster();
        let a = encode(&raster, 75, false, false).unwrap();
        let b = encode(&raster, 75, false, false).unwrap();
        assert_eq!(a, b);
        let decoded = decode(&a, crate::limits::DEFAULT_MAX_MEMORY).unwrap();
        assert_eq!(decoded.raster.width, 8);
        assert_eq!(decoded.raster.height, 8);
        assert!(!decoded.cmyk);
        assert!(decoded.raster.pixel(0, 0)[0] > 200);
        assert!(decoded.raster.pixel(0, 0)[2] < 40);
    }

    #[test]
    fn orientation_six_rotates_clockwise() {
        let rgba = vec![
            255, 0, 0, 255, // left
            0, 0, 255, 255, // right
        ];
        let turned = apply_orientation(2, 1, rgba, 6).unwrap();
        assert_eq!(turned.width, 1);
        assert_eq!(turned.height, 2);
        assert_eq!(turned.pixel(0, 0)[0], 255);
        assert_eq!(turned.pixel(0, 1)[2], 255);
    }

    #[test]
    fn exif_orientation_is_read() {
        let mut exif = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0];
        exif.extend_from_slice(&0x0112u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes());
        exif.extend_from_slice(&1u32.to_le_bytes());
        exif.extend_from_slice(&6u16.to_le_bytes());
        exif.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(exif_orientation(&exif), 6);
    }
}

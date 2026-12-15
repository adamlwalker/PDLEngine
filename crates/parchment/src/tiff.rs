//! TIFF strips and tiles for gray and RGB, uncompressed or deflate.
//! The writer uses little-endian TIFF and one strip per page.

use std::io::{Read, Write};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::error::{io, language, limit, unsupported, Result};
use crate::graphics::Raster;

const SHORT: u16 = 3;
const LONG: u16 = 4;

pub fn encode_pages(pages: &[Raster], deflate: bool, gray: bool) -> Result<Vec<u8>> {
    if pages.is_empty() {
        return Err(language("E-tiff", "tiff has no pages"));
    }
    let mut buf = vec![0u8; 8];
    buf[0] = b'I';
    buf[1] = b'I';
    put_u16(&mut buf, 2, 42);
    let mut next_slots = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        let here = buf.len() as u32;
        if index == 0 {
            put_u32(&mut buf, 4, here);
        } else if let Some(slot) = next_slots.last().copied() {
            put_u32(&mut buf, slot, here);
        }
        let (samples, raw) = pack(page, gray);
        let stored = if deflate {
            difference(&raw, page.width as usize, page.height as usize, samples as usize)
        } else {
            raw
        };
        let strip = if deflate { zlib(&stored)? } else { stored };
        let ntags: u16 = if deflate { 12 } else { 11 };
        let ifd_at = buf.len();
        let ifd_len = 2 + ntags as usize * 12 + 4;
        buf.resize(ifd_at + ifd_len, 0);
        let bps_at = if samples == 3 {
            let at = buf.len() as u32;
            buf.extend_from_slice(&[8, 0, 8, 0, 8, 0]);
            at
        } else {
            0
        };
        let strip_at = buf.len() as u32;
        buf.extend_from_slice(&strip);
        let mut tags = vec![
            tag(256, LONG, 1, page.width),
            tag(257, LONG, 1, page.height),
            tag(258, SHORT, samples as u32, if samples == 1 { 8 } else { bps_at }),
            tag(259, SHORT, 1, if deflate { 8 } else { 1 }),
            tag(262, SHORT, 1, if samples == 1 { 1 } else { 2 }),
            tag(273, LONG, 1, strip_at),
            tag(274, SHORT, 1, 1),
            tag(277, SHORT, 1, samples as u32),
            tag(278, LONG, 1, page.height),
            tag(279, LONG, 1, strip.len() as u32),
            tag(284, SHORT, 1, 1),
        ];
        if deflate {
            tags.push(tag(317, SHORT, 1, 2));
        }
        tags.sort_by_key(|entry| entry.0);
        put_u16(&mut buf, ifd_at, ntags);
        for (i, (id, typ, count, value)) in tags.iter().enumerate() {
            let at = ifd_at + 2 + i * 12;
            put_u16(&mut buf, at, *id);
            put_u16(&mut buf, at + 2, *typ);
            put_u32(&mut buf, at + 4, *count);
            put_u32(&mut buf, at + 8, *value);
        }
        next_slots.push(ifd_at + 2 + ntags as usize * 12);
        put_u32(&mut buf, *next_slots.last().unwrap(), 0);
    }
    Ok(buf)
}

pub fn decode_pages(bytes: &[u8]) -> Result<Vec<Raster>> {
    if bytes.len() < 8 {
        return Err(language("E-tiff", "tiff header is short"));
    }
    let le = match &bytes[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err(language("E-tiff", "tiff byte order is unknown")),
    };
    if ru16(bytes, 2, le)? != 42 {
        return Err(language("E-tiff", "tiff magic is not 42"));
    }
    let mut ifd = ru32(bytes, 4, le)? as usize;
    let mut pages = Vec::new();
    let mut seen = 0u32;
    while ifd != 0 {
        seen += 1;
        if seen > 100_000 {
            return Err(limit("E-tiff", "tiff page chain is too long"));
        }
        let (raster, next) = read_ifd(bytes, ifd, le)?;
        pages.push(raster);
        ifd = next;
    }
    if pages.is_empty() {
        return Err(language("E-tiff", "tiff has no pages"));
    }
    Ok(pages)
}

fn pack(page: &Raster, gray: bool) -> (u16, Vec<u8>) {
    if gray {
        let data = page.rgba.chunks(4).map(|px| px[0]).collect();
        (1, data)
    } else {
        let data = page.rgba.chunks(4).flat_map(|px| [px[0], px[1], px[2]]).collect();
        (3, data)
    }
}

fn tag(id: u16, typ: u16, count: u32, value: u32) -> (u16, u16, u32, u32) {
    (id, typ, count, value)
}

fn zlib(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(data).map_err(|err| io("E-tiff", err.to_string()))?;
    encoder.finish().map_err(|err| io("E-tiff", err.to_string()))
}

fn unzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|err| io("E-tiff", err.to_string()))?;
    Ok(out)
}

fn difference(raw: &[u8], width: usize, height: usize, samples: usize) -> Vec<u8> {
    let mut out = raw.to_vec();
    let stride = width * samples;
    for row in 0..height {
        let start = row * stride;
        for index in (samples..stride).rev() {
            let at = start + index;
            out[at] = out[at].wrapping_sub(out[at - samples]);
        }
    }
    out
}

fn undifference(raw: &mut [u8], width: usize, height: usize, samples: usize) {
    let stride = width * samples;
    for row in 0..height {
        let start = row * stride;
        for index in samples..stride {
            let at = start + index;
            raw[at] = raw[at].wrapping_add(raw[at - samples]);
        }
    }
}

fn read_ifd(bytes: &[u8], ifd: usize, le: bool) -> Result<(Raster, usize)> {
    let count = ru16(bytes, ifd, le)? as usize;
    let mut tags = Vec::new();
    for i in 0..count {
        let at = ifd + 2 + i * 12;
        tags.push((
            ru16(bytes, at, le)?,
            ru16(bytes, at + 2, le)?,
            ru32(bytes, at + 4, le)?,
            ru32(bytes, at + 8, le)?,
        ));
    }
    let next = ru32(bytes, ifd + 2 + count * 12, le)? as usize;
    let width = long_value(&tags, 256, bytes, le)?;
    let height = long_value(&tags, 257, bytes, le)?;
    let compression = short_value(&tags, 259).unwrap_or(1);
    let photometric = short_value(&tags, 262).unwrap_or(1);
    let samples = short_value(&tags, 277).unwrap_or(1) as usize;
    let orientation = short_value(&tags, 274).unwrap_or(1);
    let predictor = short_value(&tags, 317).unwrap_or(1);
    if !(1..=4).contains(&samples) {
        return Err(unsupported("E-tiff", "sample count is not supported"));
    }
    let raw = if tags.iter().any(|(id, _, _, _)| *id == 322) {
        read_tiles(bytes, &tags, width, height, samples, compression, le)?
    } else {
        read_strips(bytes, &tags, compression, le)?
    };
    let mut raw = raw;
    if predictor == 2 {
        undifference(&mut raw, width as usize, height as usize, samples);
    }
    let rgba = to_rgba(&raw, width, height, samples, photometric)?;
    let raster = orient(Raster { width, height, rgba }, orientation)?;
    Ok((raster, next))
}

fn read_strips(bytes: &[u8], tags: &[(u16, u16, u32, u32)], compression: u16, le: bool) -> Result<Vec<u8>> {
    let offsets = values_of(bytes, tags, 273, le)?;
    let counts = values_of(bytes, tags, 279, le)?;
    if offsets.len() != counts.len() || offsets.is_empty() {
        return Err(language("E-tiff", "strip offsets do not match byte counts"));
    }
    let mut raw = Vec::new();
    for (offset, count) in offsets.into_iter().zip(counts) {
        let chunk = slice_at(bytes, offset, count)?;
        match compression {
            1 => raw.extend_from_slice(chunk),
            8 => raw.extend(unzip(chunk)?),
            other => {
                return Err(unsupported(
                    "E-tiff-compression",
                    format!("tiff compression {other} is not in this build"),
                ))
            }
        }
    }
    Ok(raw)
}

fn read_tiles(
    bytes: &[u8],
    tags: &[(u16, u16, u32, u32)],
    width: u32,
    height: u32,
    samples: usize,
    compression: u16,
    le: bool,
) -> Result<Vec<u8>> {
    let tile_w = long_value(tags, 322, bytes, le)? as usize;
    let tile_h = long_value(tags, 323, bytes, le)? as usize;
    if tile_w == 0 || tile_h == 0 {
        return Err(language("E-tiff", "tiff tile size is zero"));
    }
    let offsets = values_of(bytes, tags, 324, le)?;
    let counts = values_of(bytes, tags, 325, le)?;
    let across = (width as usize + tile_w - 1) / tile_w;
    let down = (height as usize + tile_h - 1) / tile_h;
    let mut image = vec![0u8; width as usize * height as usize * samples];
    for ty in 0..down {
        for tx in 0..across {
            let index = ty * across + tx;
            let chunk = slice_at(bytes, offsets[index], counts[index])?;
            let tile = match compression {
                1 => chunk.to_vec(),
                8 => unzip(chunk)?,
                other => {
                    return Err(unsupported(
                        "E-tiff-compression",
                        format!("tiff compression {other} is not in this build"),
                    ))
                }
            };
            for row in 0..tile_h {
                let y = ty * tile_h + row;
                if y >= height as usize {
                    break;
                }
                for col in 0..tile_w {
                    let x = tx * tile_w + col;
                    if x >= width as usize {
                        break;
                    }
                    let src = (row * tile_w + col) * samples;
                    let dst = (y * width as usize + x) * samples;
                    if src + samples <= tile.len() {
                        image[dst..dst + samples].copy_from_slice(&tile[src..src + samples]);
                    }
                }
            }
        }
    }
    Ok(image)
}

fn to_rgba(raw: &[u8], width: u32, height: u32, samples: usize, photometric: u16) -> Result<Vec<u8>> {
    let need = width as usize * height as usize * samples;
    if raw.len() < need {
        return Err(language("E-tiff", "tiff strip is shorter than the image"));
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for px in raw[..need].chunks(samples) {
        match (photometric, samples) {
            (0, 1) => {
                let y = 255 - px[0];
                rgba.extend_from_slice(&[y, y, y, 255]);
            }
            (1, 1) => rgba.extend_from_slice(&[px[0], px[0], px[0], 255]),
            (2, 3) => rgba.extend_from_slice(&[px[0], px[1], px[2], 255]),
            (2, 4) => rgba.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
            _ => {
                return Err(unsupported(
                    "E-tiff-photometric",
                    format!("photometric {photometric} with {samples} samples is not in this build"),
                ))
            }
        }
    }
    Ok(rgba)
}

fn orient(mut raster: Raster, orientation: u16) -> Result<Raster> {
    if orientation <= 1 {
        return Ok(raster);
    }
    let w = raster.width as usize;
    let h = raster.height as usize;
    let (nw, nh) = match orientation {
        5 | 6 | 7 | 8 => (raster.height, raster.width),
        2 | 3 | 4 => (raster.width, raster.height),
        _ => return Err(unsupported("E-tiff-orientation", format!("orientation {orientation}"))),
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
            out[dst..dst + 4].copy_from_slice(&raster.rgba[src..src + 4]);
        }
    }
    raster.width = nw;
    raster.height = nh;
    raster.rgba = out;
    Ok(raster)
}

fn values_of(bytes: &[u8], tags: &[(u16, u16, u32, u32)], id: u16, le: bool) -> Result<Vec<u32>> {
    let Some((_, typ, count, value)) = tags.iter().find(|(tag, _, _, _)| *tag == id) else {
        return Err(language("E-tiff", format!("tiff tag {id} is missing")));
    };
    if *count == 1 {
        return Ok(vec![if *typ == SHORT { *value & 0xffff } else { *value }]);
    }
    let width = if *typ == SHORT { 2 } else { 4 };
    let start = *value as usize;
    let mut out = Vec::new();
    for i in 0..*count as usize {
        let at = start + i * width;
        out.push(if width == 2 {
            ru16(bytes, at, le)? as u32
        } else {
            ru32(bytes, at, le)?
        });
    }
    Ok(out)
}

fn long_value(tags: &[(u16, u16, u32, u32)], id: u16, bytes: &[u8], le: bool) -> Result<u32> {
    values_of(bytes, tags, id, le)?
        .first()
        .copied()
        .ok_or_else(|| language("E-tiff", format!("tiff tag {id} is missing")))
}

fn short_value(tags: &[(u16, u16, u32, u32)], id: u16) -> Option<u16> {
    tags.iter().find(|(tag, _, _, _)| *tag == id).map(|(_, _, _, value)| (*value & 0xffff) as u16)
}

fn slice_at(bytes: &[u8], offset: u32, count: u32) -> Result<&[u8]> {
    let start = offset as usize;
    let end = start + count as usize;
    bytes.get(start..end).ok_or_else(|| language("E-tiff", "tiff strip is outside the file"))
}

fn ru16(bytes: &[u8], at: usize, le: bool) -> Result<u16> {
    let pair: [u8; 2] = bytes
        .get(at..at + 2)
        .ok_or_else(|| language("E-tiff", "tiff read is out of range"))?
        .try_into()
        .unwrap();
    Ok(if le { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) })
}

fn ru32(bytes: &[u8], at: usize, le: bool) -> Result<u32> {
    let quad: [u8; 4] = bytes
        .get(at..at + 4)
        .ok_or_else(|| language("E-tiff", "tiff read is out of range"))?
        .try_into()
        .unwrap();
    Ok(if le { u32::from_le_bytes(quad) } else { u32::from_be_bytes(quad) })
}

fn put_u16(buf: &mut [u8], at: usize, value: u16) {
    buf[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Raster {
        Raster { width: w, height: h, rgba: px.repeat((w * h) as usize) }
    }

    #[test]
    fn covers_tiff() {
        crate::covers!("FG10-REQ-003", "FG10-REQ-010", "FG15-REQ-004", "SHR-010");
    }

    #[test]
    fn uncompressed_rgb_round_trip_is_exact() {
        let page = solid(4, 3, [255, 0, 0, 255]);
        let bytes = encode_pages(&[page.clone()], false, false).unwrap();
        let back = decode_pages(&bytes).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].rgba, page.rgba);
        let again = encode_pages(&[page], false, false).unwrap();
        assert_eq!(bytes, again);
    }

    #[test]
    fn deflate_two_pages_keep_order() {
        let red = solid(8, 2, [255, 0, 0, 255]);
        let blue = solid(8, 2, [0, 0, 255, 255]);
        let bytes = encode_pages(&[red, blue], true, false).unwrap();
        let pages = decode_pages(&bytes).unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].pixel(1, 0)[0], 255);
        assert_eq!(pages[1].pixel(1, 0)[2], 255);
    }

    #[test]
    fn orientation_six_is_applied() {
        let page = Raster {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 0, 255, 255],
        };
        let bytes = encode_pages(std::slice::from_ref(&page), false, false).unwrap();
        // Patch orientation tag 274, which is stored as a short.
        let mut patched = bytes;
        let pos = patched.windows(2).position(|w| w == 274u16.to_le_bytes()).unwrap();
        // value is 8 bytes after the tag (type, count, then value).
        let value_at = pos + 8;
        patched[value_at] = 6;
        let decoded = decode_pages(&patched).unwrap();
        assert_eq!(decoded[0].width, 1);
        assert_eq!(decoded[0].height, 2);
        assert_eq!(decoded[0].pixel(0, 0)[0], 255);
        let _ = page;
    }
}

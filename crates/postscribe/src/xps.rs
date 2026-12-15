//! XPS fixed pages. Coordinates are DIPs and are converted to y-up points before paint.
//! The reader accepts stored and deflate ZIP members and a small path vocabulary.

use std::io::{Read, Write};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::error::{io, language, unsupported, Result};
use crate::graphics::{Canvas, FillRule};

#[derive(Debug, Clone)]
struct PathPaint {
    fill: [f64; 3],
    data: String,
}

#[derive(Debug, Clone)]
pub struct FixedPage {
    pub width_dip: f64,
    pub height_dip: f64,
    paths: Vec<PathPaint>,
}

pub fn load(bytes: &[u8]) -> Result<Vec<FixedPage>> {
    let files = unzip(bytes)?;
    let mut names: Vec<&str> = files
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| name.to_ascii_lowercase().ends_with(".fpage"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(language("E-xps", "xps package has no fixed page"));
    }
    let mut pages = Vec::new();
    for name in names {
        let xml = files
            .iter()
            .find(|(file, _)| file == name)
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
            .unwrap_or_default();
        pages.push(parse_page(&xml)?);
    }
    Ok(pages)
}

pub fn paint(page: &FixedPage, canvas: &mut Canvas) -> Result<()> {
    let height_pt = page.height_dip * 72.0 / 96.0;
    canvas.translate(0.0, height_pt);
    canvas.scale(1.0, -1.0);
    canvas.scale(72.0 / 96.0, 72.0 / 96.0);
    for path in &page.paths {
        canvas.new_path();
        draw_data(canvas, &path.data)?;
        canvas.set_fill_rgb(path.fill[0], path.fill[1], path.fill[2]);
        canvas.fill(FillRule::NonZero)?;
    }
    Ok(())
}

fn parse_page(xml: &str) -> Result<FixedPage> {
    let width_dip = attribute(xml, "Width")
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| language("E-xps", "fixed page has no width"))?;
    let height_dip = attribute(xml, "Height")
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| language("E-xps", "fixed page has no height"))?;
    let mut paths = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<Path") {
        rest = &rest[at..];
        let end = rest.find("/>").or_else(|| rest.find('>')).unwrap_or(rest.len());
        let tag = &rest[..end];
        if let (Some(fill), Some(data)) = (attribute(tag, "Fill"), attribute(tag, "Data")) {
            if let Some(rgb) = parse_color(&fill) {
                paths.push(PathPaint { fill: rgb, data });
            }
        }
        rest = &rest[end..];
    }
    Ok(FixedPage { width_dip, height_dip, paths })
}

fn draw_data(canvas: &mut Canvas, data: &str) -> Result<()> {
    let tokens: Vec<&str> = data
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|token| !token.is_empty())
        .collect();
    let mut index = 0;
    while index < tokens.len() {
        match tokens[index] {
            "M" | "m" => {
                let (x, y, next) = pair(&tokens, index + 1)?;
                canvas.move_to(x, y)?;
                index = next;
            }
            "L" | "l" => {
                let (x, y, next) = pair(&tokens, index + 1)?;
                canvas.line_to(x, y)?;
                index = next;
            }
            "Z" | "z" => {
                canvas.close_path()?;
                index += 1;
            }
            other => {
                return Err(language("E-xps-path", format!("xps path command `{other}` is not in this build")));
            }
        }
    }
    Ok(())
}

fn pair(tokens: &[&str], index: usize) -> Result<(f64, f64, usize)> {
    let x = tokens
        .get(index)
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| language("E-xps-path", "xps path is missing a number"))?;
    let y = tokens
        .get(index + 1)
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| language("E-xps-path", "xps path is missing a number"))?;
    Ok((x, y, index + 2))
}

fn parse_color(text: &str) -> Option<[f64; 3]> {
    let hex = text.trim().trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).ok()?;
    let (r, g, b) = if hex.len() == 8 {
        ((value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff)
    } else if hex.len() == 6 {
        ((value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff)
    } else {
        return None;
    };
    Some([r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0])
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')?;
    Some(tag[start..start + end].to_string())
}

fn unzip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let mut index = 0;
    let mut files = Vec::new();
    while index + 30 <= bytes.len() && bytes[index..index + 4] == [0x50, 0x4b, 0x03, 0x04] {
        let method = u16_le(bytes, index + 8);
        let compressed = u32_le(bytes, index + 18) as usize;
        let name_len = u16_le(bytes, index + 26) as usize;
        let extra_len = u16_le(bytes, index + 28) as usize;
        let name_at = index + 30;
        let data_at = name_at + name_len + extra_len;
        if data_at + compressed > bytes.len() {
            return Err(language("E-xps", "zip member is truncated"));
        }
        let name = String::from_utf8_lossy(&bytes[name_at..name_at + name_len]).into_owned();
        let data = &bytes[data_at..data_at + compressed];
        let plain = match method {
            0 => data.to_vec(),
            8 => inflate(data)?,
            other => {
                return Err(unsupported(
                    "E-xps-zip",
                    format!("zip method {other} is not in this build"),
                ))
            }
        };
        files.push((name, plain));
        index = data_at + compressed;
    }
    if files.is_empty() {
        return Err(language("E-xps", "zip package has no members"));
    }
    Ok(files)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = DeflateDecoder::new(data);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|err| io("E-xps", err.to_string()))?;
    Ok(out)
}

fn u16_le(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub fn zip_store(name: &str, data: &[u8]) -> Vec<u8> {
    zip_member(name, data, 0, data)
}

pub fn zip_deflate(name: &str, data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(data).map_err(|err| io("E-xps", err.to_string()))?;
    let compressed = encoder.finish().map_err(|err| io("E-xps", err.to_string()))?;
    Ok(zip_member(name, data, 8, &compressed))
}

fn zip_member(name: &str, original: &[u8], method: u16, stored: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x04034b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&method.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
    out.extend_from_slice(&(original.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(stored);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square_page() -> String {
        // 96 DIPs is one inch, which is 72 points. A full-page red square.
        "<FixedPage Width=\"96\" Height=\"96\" xmlns=\"http://schemas.microsoft.com/xps/2005/06\">\n\
         <Path Fill=\"#ffff0000\" Data=\"M 0,0 L 96,0 L 96,96 L 0,96 Z\" />\n\
         </FixedPage>\n"
            .into()
    }

    #[test]
    fn covers_xps() {
        crate::covers!("FG09-REQ-001", "SHR-001");
    }

    #[test]
    fn stored_and_deflated_packages_paint_red() {
        for package in [
            zip_store("Documents/1/Pages/1.fpage", square_page().as_bytes()),
            zip_deflate("Documents/1/Pages/1.fpage", square_page().as_bytes()).unwrap(),
        ] {
            let pages = load(&package).unwrap();
            assert_eq!(pages.len(), 1);
            let mut canvas = Canvas::new(72, 72, 72.0, 72.0, false).unwrap();
            paint(&pages[0], &mut canvas).unwrap();
            let raster = canvas.rasterize(0).unwrap();
            assert_eq!(raster.width, 72);
            assert!(raster.rgba.chunks(4).all(|px| px == [255, 0, 0, 255]));
        }
    }
}

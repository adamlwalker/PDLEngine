//! PDF document sink. Each page is a Flate RGB image on a media box.
//! No dates or file identifiers are written, so the bytes stay stable.

use std::io::Write;

use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::error::{io, language, Result};
use crate::graphics::Raster;

pub fn encode(pages: &[Raster], dpi_x: f64, dpi_y: f64) -> Result<Vec<u8>> {
    if pages.is_empty() {
        return Err(language("E-pdf-out", "pdf sink has no pages"));
    }
    if dpi_x <= 0.0 || dpi_y <= 0.0 {
        return Err(language("E-pdf-out", "pdf sink resolution must be positive"));
    }
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let mut kids = String::from("[");
    for index in 0..pages.len() {
        if index > 0 {
            kids.push(' ');
        }
        kids.push_str(&format!("{} 0 R", page_id(index)));
    }
    kids.push(']');
    objects.push(format!("<< /Type /Pages /Kids {kids} /Count {} >>", pages.len()).into_bytes());
    for (index, page) in pages.iter().enumerate() {
        let pw = page.width as f64 * 72.0 / dpi_x;
        let ph = page.height as f64 * 72.0 / dpi_y;
        let rgb: Vec<u8> = page.rgba.chunks(4).flat_map(|px| [px[0], px[1], px[2]]).collect();
        let compressed = zlib(&rgb)?;
        let content = format!("q\n{} 0 0 -{} 0 {} cm\n/Im0 Do\nQ\n", num(pw), num(ph), num(ph));
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {} 0 R /Resources << /XObject << /Im0 {} 0 R >> >> >>",
                num(pw),
                num(ph),
                content_id(index),
                image_id(index)
            )
            .into_bytes(),
        );
        objects.push(plain_stream(content.as_bytes()));
        objects.push(image_stream(page.width, page.height, &compressed));
    }
    write_file(&objects)
}

fn page_id(index: usize) -> usize {
    3 + index * 3
}
fn content_id(index: usize) -> usize {
    4 + index * 3
}
fn image_id(index: usize) -> usize {
    5 + index * 3
}

fn plain_stream(data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"endstream");
    out
}

fn image_stream(width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn zlib(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(data).map_err(|err| io("E-pdf-out", err.to_string()))?;
    encoder.finish().map_err(|err| io("E-pdf-out", err.to_string()))
}

fn num(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 && value.abs() < i64::MAX as f64 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.4}")
    }
}

fn write_file(objects: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut body = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(body.len());
        body.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        body.extend_from_slice(object);
        body.extend_from_slice(b"\nendobj\n");
    }
    let xref = body.len();
    let mut table = format!("xref\n0 {} \n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        table.push_str(&format!("{offset:010} 00000 n \n"));
    }
    body.extend(table.as_bytes());
    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    body.extend(trailer.as_bytes());
    Ok(body)
}

pub fn first_image(pdf: &[u8]) -> Result<Vec<u8>> {
    let marker = b"/FlateDecode";
    let at = pdf
        .windows(marker.len())
        .position(|window| window == marker)
        .ok_or_else(|| language("E-pdf-out", "pdf image is missing"))?;
    let rest = &pdf[at..];
    let stream_at = rest
        .windows(7)
        .position(|window| window == b"stream\n")
        .ok_or_else(|| language("E-pdf-out", "pdf stream is missing"))?
        + 7;
    let data = &rest[stream_at..];
    let end = data
        .windows(10)
        .position(|window| window == b"\nendstream")
        .ok_or_else(|| language("E-pdf-out", "pdf stream does not end"))?;
    let mut decoder = flate2::read::ZlibDecoder::new(&data[..end]);
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut out).map_err(|err| io("E-pdf-out", err.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn red() -> Raster {
        Raster { width: 4, height: 2, rgba: vec![255, 0, 0, 255].repeat(8) }
    }

    #[test]
    fn covers_pdf_sink() {
        crate::covers!("FG16-REQ-001", "FG16-REQ-002", "FG16-REQ-004", "SHR-010");
    }

    #[test]
    fn red_page_is_stable_and_inflates() {
        let bytes = encode(&[red()], 72.0, 72.0).unwrap();
        let again = encode(&[red()], 72.0, 72.0).unwrap();
        assert_eq!(bytes, again);
        assert!(bytes.starts_with(b"%PDF-1.7\n"));
        assert!(!bytes.windows(8).any(|w| w == b"/Creator" || w == b"/ModDate"));
        let image = first_image(&bytes).unwrap();
        assert!(image.chunks(3).all(|px| px == [255, 0, 0]));
    }

    #[test]
    fn two_pages_are_one_document() {
        let bytes = encode(&[red(), red()], 72.0, 72.0).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 2"));
        assert!(text.contains("3 0 R 6 0 R"));
    }
}

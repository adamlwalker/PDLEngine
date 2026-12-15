//! PDF document sink. Each page is a Flate RGB image on a media box.
//! No dates or file identifiers are written, so the bytes stay stable.

use std::io::Write;

use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::error::{io, language, Result};
use crate::graphics::{PageRecording, PathSeg, Raster};

pub struct PdfPaint<'a> {
    pub raster: &'a Raster,
    pub vectors: Option<&'a PageRecording>,
}

pub fn encode(pages: &[Raster], dpi_x: f64, dpi_y: f64) -> Result<Vec<u8>> {
    let wrapped: Vec<PdfPaint> = pages
        .iter()
        .map(|raster| PdfPaint { raster, vectors: None })
        .collect();
    encode_mixed(&wrapped, dpi_x, dpi_y).map(|(bytes, _)| bytes)
}

pub fn encode_mixed(pages: &[PdfPaint], dpi_x: f64, dpi_y: f64) -> Result<(Vec<u8>, bool)> {
    if pages.is_empty() {
        return Err(language("E-pdf-out", "pdf sink has no pages"));
    }
    if dpi_x <= 0.0 || dpi_y <= 0.0 {
        return Err(language("E-pdf-out", "pdf sink resolution must be positive"));
    }
    let mut flattened = false;
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let mut page_objects: Vec<(String, Vec<Vec<u8>>, bool)> = Vec::new();
    for page in pages {
        if let Some(vectors) = page.vectors.filter(|vectors| !vectors.is_empty()) {
            page_objects.push(vector_page(vectors)?);
        } else {
            flattened = true;
            let pw = page.raster.width as f64 * 72.0 / dpi_x;
            let ph = page.raster.height as f64 * 72.0 / dpi_y;
            let rgb: Vec<u8> = page.raster.rgba.chunks(4).flat_map(|px| [px[0], px[1], px[2]]).collect();
            let compressed = zlib(&rgb)?;
            let content = format!("q\n{} 0 0 -{} 0 {} cm\n/Im0 Do\nQ\n", num(pw), num(ph), num(ph));
            let image = image_stream(page.raster.width, page.raster.height, &compressed);
            page_objects.push((content, vec![image], false));
        }
    }
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let mut kids = String::from("[");
    let mut next_id = 3usize;
    let mut page_ids = Vec::new();
    for (content, images, has_text) in &page_objects {
        page_ids.push(next_id);
        let _ = (content, images, has_text);
        next_id += 2 + images.len();
    }
    for (index, id) in page_ids.iter().enumerate() {
        if index > 0 {
            kids.push(' ');
        }
        kids.push_str(&format!("{id} 0 R"));
    }
    kids.push(']');
    objects.push(format!("<< /Type /Pages /Kids {kids} /Count {} >>", pages.len()).into_bytes());
    let mut cursor = 3usize;
    for (index, (content, images, has_text)) in page_objects.iter().enumerate() {
        let page_id = cursor;
        let content_id = cursor + 1;
        cursor += 2;
        let image_ids: Vec<usize> = (0..images.len()).map(|_n| {
            let id = cursor;
            cursor += 1;
            id
        }).collect();
        let pw = pages[index].vectors.map(|v| v.width_pt).unwrap_or_else(|| {
            pages[index].raster.width as f64 * 72.0 / dpi_x
        });
        let ph = pages[index].vectors.map(|v| v.height_pt).unwrap_or_else(|| {
            pages[index].raster.height as f64 * 72.0 / dpi_y
        });
        let mut resources = String::from("<< ");
        if *has_text {
            resources.push_str("/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Courier >> >> ");
        }
        if !image_ids.is_empty() {
            resources.push_str("/XObject << ");
            for (n, id) in image_ids.iter().enumerate() {
                resources.push_str(&format!("/Im{n} {id} 0 R "));
            }
            resources.push_str(">> ");
        }
        resources.push_str(">>");
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents {content_id} 0 R /Resources {resources} >>",
                num(pw),
                num(ph)
            )
            .into_bytes(),
        );
        objects.push(plain_stream(content.as_bytes()));
        for image in images {
            objects.push(image.clone());
        }
        let _ = page_id;
    }
    let bytes = write_file(&objects)?;
    return Ok((bytes, flattened));
}

fn vector_page(page: &PageRecording) -> Result<(String, Vec<Vec<u8>>, bool)> {
    let mut content = String::new();
    let mut images = Vec::new();
    for (index, image) in page.images.iter().enumerate() {
        content.push_str(&format!(
            "q\n{} 0 0 {} {} {} cm\n/Im{index} Do\nQ\n",
            num(image.w),
            num(image.h),
            num(image.x),
            num(image.y)
        ));
        let compressed = zlib(&image.rgb)?;
        images.push(image_stream(image.width, image.height, &compressed));
    }
    for fill in &page.fills {
        content.push_str(&format!(
            "{} {} {} rg\n",
            num(fill.red as f64 / 255.0),
            num(fill.green as f64 / 255.0),
            num(fill.blue as f64 / 255.0)
        ));
        for segment in &fill.segments {
            match *segment {
                PathSeg::Move(x, y) => content.push_str(&format!("{} {} m\n", num(x), num(y))),
                PathSeg::Line(x, y) => content.push_str(&format!("{} {} l\n", num(x), num(y))),
                PathSeg::Curve(x1, y1, x2, y2, x3, y3) => content.push_str(&format!(
                    "{} {} {} {} {} {} c\n",
                    num(x1),
                    num(y1),
                    num(x2),
                    num(y2),
                    num(x3),
                    num(y3)
                )),
                PathSeg::Close => content.push_str("h\n"),
            }
        }
        content.push_str("f\n");
    }
    for run in &page.text {
        let size = if run.size > 0.0 { run.size } else { 12.0 };
        content.push_str(&format!(
            "BT\n/F1 {} Tf\n1 0 0 1 {} {} Tm\n({}) Tj\nET\n",
            num(size),
            num(run.x),
            num(run.y),
            pdf_text(&run.text)
        ));
    }
    Ok((content, images, !page.text.is_empty()))
}

fn pdf_text(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            ch if ch.is_ascii() && !ch.is_control() => out.push(ch),
            ch => out.push_str(&format!("\\{:03o}", ch as u32)),
        }
    }
    out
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

//! PCL XL binary streams. Session units are converted to y-up user points.
//! The interpreter never opens a host path or a process named by the stream.

use crate::error::{language, Result};
use crate::graphics::{Canvas, FillRule, LineCap, LineJoin};
use crate::warning::Warning;

const BEGIN_SESSION: u8 = 0x41;
const END_SESSION: u8 = 0x42;
const BEGIN_PAGE: u8 = 0x43;
const END_PAGE: u8 = 0x44;
const COMMENT: u8 = 0x47;
const OPEN_DATA_SOURCE: u8 = 0x48;
const CLOSE_DATA_SOURCE: u8 = 0x49;
const SET_COLOR_SPACE: u8 = 0x6a;
const SET_CURSOR: u8 = 0x6b;
const SET_FILL_MODE: u8 = 0x6e;
const SET_LINE_CAP: u8 = 0x71;
const SET_LINE_JOIN: u8 = 0x72;
const SET_MITER: u8 = 0x73;
const SET_PAGE_ORIGIN: u8 = 0x75;
const SET_PAGE_ROTATION: u8 = 0x76;
const SET_PAGE_SCALE: u8 = 0x77;
const SET_PEN_SOURCE: u8 = 0x79;
const SET_PEN_WIDTH: u8 = 0x7a;
const CLOSE_SUBPATH: u8 = 0x84;
const NEW_PATH: u8 = 0x85;
const PAINT_PATH: u8 = 0x86;
const BEZIER_PATH: u8 = 0x93;
const LINE_PATH: u8 = 0x9b;
const RECTANGLE: u8 = 0xa0;
const RECTANGLE_PATH: u8 = 0xa1;
const TEXT: u8 = 0xa8;
const BEGIN_IMAGE: u8 = 0xb0;
const READ_IMAGE: u8 = 0xb1;
const END_IMAGE: u8 = 0xb2;

const A_COLOR_SPACE: u16 = 3;
const A_GRAY: u16 = 9;
const A_RGB: u16 = 11;
const A_MEDIA_SIZE: u16 = 37;
const A_ORIENTATION: u16 = 40;
const A_PAGE_ORIGIN: u16 = 42;
const A_PAGE_SCALE: u16 = 43;
const A_CUSTOM_MEDIA: u16 = 47;
const A_CUSTOM_UNITS: u16 = 48;
const A_BOUNDING_BOX: u16 = 66;
const A_FILL_MODE: u16 = 70;
const A_LINE_CAP: u16 = 71;
const A_LINE_JOIN: u16 = 72;
const A_MITER: u16 = 73;
const A_PEN_WIDTH: u16 = 75;
const A_POINT: u16 = 76;
const A_END_POINT: u16 = 69;
const A_CONTROL_1: u16 = 81;
const A_CONTROL_2: u16 = 82;
const A_COLOR_DEPTH: u16 = 98;
const A_SOURCE_HEIGHT: u16 = 107;
const A_SOURCE_WIDTH: u16 = 108;
const A_MEASURE: u16 = 134;
const A_STREAM_NAME: u16 = 139;
const A_UNITS: u16 = 137;
const A_TEXT_DATA: u16 = 171;
const A_CHAR_SIZE: u16 = 166;

#[derive(Clone, Debug)]
enum Value {
    Num(f64),
    Bytes(Vec<u8>),
    Xy(f64, f64),
    Box(f64, f64, f64, f64),
}

pub trait Host {
    fn emit(&mut self, canvas: &Canvas, source_page: u32) -> Result<()>;
    fn should_paint(&self, source_page: u32) -> bool;
    fn warn(&mut self, warning: Warning);
    fn strict(&self) -> bool;
    fn resolution(&self) -> (f64, f64);
    fn transparent(&self) -> bool;
}

struct Session {
    measure: u8,
    units_x: f64,
    units_y: f64,
    origin_x: f64,
    origin_y: f64,
    scale_x: f64,
    scale_y: f64,
    page_w: f64,
    page_h: f64,
    cursor: (f64, f64),
    fill_mode: FillRule,
    brush: [f64; 3],
    pen: [f64; 3],
    pen_set: bool,
    image_w: u32,
    image_h: u32,
    image: Vec<u8>,
    page: u32,
}

pub fn run(bytes: &[u8], host: &mut dyn Host) -> Result<()> {
    let start = body_start(bytes)?;
    let mut session = Session {
        measure: 0,
        units_x: 600.0,
        units_y: 600.0,
        origin_x: 0.0,
        origin_y: 0.0,
        scale_x: 1.0,
        scale_y: 1.0,
        page_w: 612.0,
        page_h: 792.0,
        cursor: (0.0, 0.0),
        fill_mode: FillRule::NonZero,
        brush: [0.0, 0.0, 0.0],
        pen: [0.0, 0.0, 0.0],
        pen_set: false,
        image_w: 0,
        image_h: 0,
        image: Vec::new(),
        page: 0,
    };
    let mut canvas: Option<Canvas> = None;
    let mut i = start;
    let mut attrs: Vec<(u16, Value)> = Vec::new();
    let mut pending: Option<Value> = None;
    while i < bytes.len() {
        let tag = bytes[i];
        i += 1;
        if (0xc0..=0xe5).contains(&tag) {
            let (value, next) = read_value(bytes, i, tag)?;
            i = next;
            pending = Some(value);
        } else if tag == 0xf8 || tag == 0xf9 {
            let id = if tag == 0xf8 {
                let id = *bytes.get(i).ok_or_else(|| language("E-xl", "attribute id is missing"))?;
                i += 1;
                id as u16
            } else {
                let id = read_u16(bytes, i)?;
                i += 2;
                id
            };
            let value = pending.take().unwrap_or(Value::Num(0.0));
            attrs.push((id, value));
        } else {
            let embedded = pending.take();
            execute(tag, &attrs, embedded, &mut session, &mut canvas, host)?;
            attrs.clear();
        }
    }
    Ok(())
}

fn execute(
    op: u8,
    attrs: &[(u16, Value)],
    embedded: Option<Value>,
    session: &mut Session,
    canvas: &mut Option<Canvas>,
    host: &mut dyn Host,
) -> Result<()> {
    match op {
        BEGIN_SESSION => {
            if let Some(Value::Num(v)) = attr(attrs, A_MEASURE) {
                session.measure = *v as u8;
            }
            if let Some(Value::Xy(x, y)) = attr(attrs, A_UNITS) {
                session.units_x = x.max(1.0);
                session.units_y = y.max(1.0);
            }
            Ok(())
        }
        END_SESSION | COMMENT | OPEN_DATA_SOURCE | CLOSE_DATA_SOURCE => {
            let _ = attr(attrs, A_STREAM_NAME);
            Ok(())
        }
        BEGIN_PAGE => {
            session.page += 1;
            let (w_in, h_in) = media_inches(attrs);
            session.page_w = w_in * 72.0;
            session.page_h = h_in * 72.0;
            if attr(attrs, A_ORIENTATION).and_then(Value::num).unwrap_or(0.0) as i32 == 1 {
                std::mem::swap(&mut session.page_w, &mut session.page_h);
            }
            let (dpi_x, dpi_y) = host.resolution();
            let px = crate::geometry::points_to_pixels(session.page_w, dpi_x)?;
            let py = crate::geometry::points_to_pixels(session.page_h, dpi_y)?;
            let mut page = Canvas::new(px, py, dpi_x, dpi_y, host.transparent())?;
            page.set_fill_rgb(session.brush[0], session.brush[1], session.brush[2]);
            *canvas = Some(page);
            Ok(())
        }
        END_PAGE => {
            if let Some(page) = canvas.take() {
                if host.should_paint(session.page) {
                    host.emit(&page, session.page)?;
                }
            }
            Ok(())
        }
        SET_COLOR_SPACE => Ok(()),
        0x63 | SET_PEN_SOURCE => {
            if let Some(color) = color_of(attrs) {
                if op == SET_PEN_SOURCE {
                    session.pen = color;
                    session.pen_set = true;
                } else {
                    session.brush = color;
                }
                if let Some(page) = canvas.as_mut() {
                    page.set_fill_rgb(session.brush[0], session.brush[1], session.brush[2]);
                    page.set_stroke_rgb(session.pen[0], session.pen[1], session.pen[2]);
                }
            }
            Ok(())
        }
        SET_PEN_WIDTH => {
            if let Some(width) = attr(attrs, A_PEN_WIDTH).and_then(Value::num) {
                if let Some(page) = canvas.as_mut() {
                    let (x0, _) = session.map(0.0, 0.0);
                    let (x1, _) = session.map(width, 0.0);
                    page.set_line_width((x1 - x0).abs());
                }
            }
            Ok(())
        }
        SET_FILL_MODE => {
            let even = attr(attrs, A_FILL_MODE).and_then(Value::num).unwrap_or(0.0) == 1.0;
            session.fill_mode = if even { FillRule::EvenOdd } else { FillRule::NonZero };
            Ok(())
        }
        SET_LINE_CAP => {
            let cap = match attr(attrs, A_LINE_CAP).and_then(Value::num).unwrap_or(0.0) as i32 {
                1 => LineCap::Round,
                2 => LineCap::Square,
                _ => LineCap::Butt,
            };
            if let Some(page) = canvas.as_mut() {
                page.set_cap(cap);
            }
            Ok(())
        }
        SET_LINE_JOIN => {
            let join = match attr(attrs, A_LINE_JOIN).and_then(Value::num).unwrap_or(0.0) as i32 {
                1 => LineJoin::Round,
                2 => LineJoin::Bevel,
                _ => LineJoin::Miter,
            };
            if let Some(page) = canvas.as_mut() {
                page.set_join(join);
            }
            Ok(())
        }
        SET_MITER => {
            if let (Some(limit), Some(page)) = (attr(attrs, A_MITER).and_then(Value::num), canvas.as_mut()) {
                page.set_miter_limit(limit);
            }
            Ok(())
        }
        SET_CURSOR => {
            if let Some(Value::Xy(x, y)) = attr(attrs, A_POINT) {
                session.cursor = (*x, *y);
            }
            Ok(())
        }
        SET_PAGE_ORIGIN => {
            if let Some(Value::Xy(x, y)) = attr(attrs, A_PAGE_ORIGIN) {
                session.origin_x = *x;
                session.origin_y = *y;
            }
            Ok(())
        }
        SET_PAGE_SCALE => {
            if let Some(Value::Xy(x, y)) = attr(attrs, A_PAGE_SCALE) {
                session.scale_x = *x;
                session.scale_y = *y;
            } else if let Some(v) = attr(attrs, A_PAGE_SCALE).and_then(Value::num) {
                session.scale_x = v;
                session.scale_y = v;
            }
            Ok(())
        }
        SET_PAGE_ROTATION => Ok(()),
        NEW_PATH => {
            if let Some(page) = canvas.as_mut() {
                page.new_path();
            }
            Ok(())
        }
        LINE_PATH => {
            if let Some(Value::Xy(x, y)) = attr(attrs, A_END_POINT).or_else(|| attr(attrs, A_POINT)) {
                let (x1, y1) = session.map(session.cursor.0, session.cursor.1);
                let (x2, y2) = session.map(*x, *y);
                if let Some(page) = canvas.as_mut() {
                    if page.current_point().is_err() {
                        page.move_to(x1, y1)?;
                    }
                    page.line_to(x2, y2)?;
                }
                session.cursor = (*x, *y);
            }
            Ok(())
        }
        BEZIER_PATH => {
            if let (Some(Value::Xy(x1, y1)), Some(Value::Xy(x2, y2)), Some(Value::Xy(x3, y3))) = (
                attr(attrs, A_CONTROL_1),
                attr(attrs, A_CONTROL_2),
                attr(attrs, A_END_POINT),
            ) {
                let (cx1, cy1) = session.map(*x1, *y1);
                let (cx2, cy2) = session.map(*x2, *y2);
                let (ex, ey) = session.map(*x3, *y3);
                if let Some(page) = canvas.as_mut() {
                    page.curve_to(cx1, cy1, cx2, cy2, ex, ey)?;
                }
                session.cursor = (*x3, *y3);
            }
            Ok(())
        }
        CLOSE_SUBPATH => {
            if let Some(page) = canvas.as_mut() {
                page.close_path()?;
            }
            Ok(())
        }
        RECTANGLE | RECTANGLE_PATH => {
            if let Some(Value::Box(x1, y1, x2, y2)) = attr(attrs, A_BOUNDING_BOX) {
                let (ax, ay) = session.map(*x1, *y1);
                let (bx, by) = session.map(*x2, *y2);
                if let Some(page) = canvas.as_mut() {
                    page.rectangle(ax.min(bx), ay.min(by), (bx - ax).abs(), (by - ay).abs())?;
                    if op == RECTANGLE {
                        page.fill(session.fill_mode)?;
                    }
                }
            }
            Ok(())
        }
        PAINT_PATH => {
            if let Some(page) = canvas.as_mut() {
                page.fill(session.fill_mode)?;
            }
            Ok(())
        }
        TEXT => {
            let bytes = match attr(attrs, A_TEXT_DATA) {
                Some(Value::Bytes(data)) => data.clone(),
                _ => match embedded {
                    Some(Value::Bytes(data)) => data,
                    _ => Vec::new(),
                },
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if let Some(size) = attr(attrs, A_CHAR_SIZE).and_then(Value::num) {
                let (x0, _) = session.map(0.0, 0.0);
                let (x1, _) = session.map(size, 0.0);
                if let Some(page) = canvas.as_mut() {
                    page.set_font_size((x1 - x0).abs());
                }
            }
            let (x, y) = session.map(session.cursor.0, session.cursor.1);
            if let Some(page) = canvas.as_mut() {
                page.move_to(x, y)?;
                page.show_text(&text)?;
            }
            Ok(())
        }
        BEGIN_IMAGE => {
            session.image_w = attr(attrs, A_SOURCE_WIDTH).and_then(Value::num).unwrap_or(0.0) as u32;
            session.image_h = attr(attrs, A_SOURCE_HEIGHT).and_then(Value::num).unwrap_or(0.0) as u32;
            let _ = attr(attrs, A_COLOR_DEPTH);
            session.image.clear();
            Ok(())
        }
        READ_IMAGE => {
            if let Some(Value::Bytes(data)) = embedded.or_else(|| attr(attrs, 6).cloned()) {
                session.image.extend_from_slice(&data);
            }
            Ok(())
        }
        END_IMAGE => {
            if session.image_w > 0 && session.image_h > 0 && !session.image.is_empty() {
                let (x, y) = session.map(session.cursor.0, session.cursor.1);
                let (x2, y2) = session.map(
                    session.cursor.0 + session.image_w as f64,
                    session.cursor.1 + session.image_h as f64,
                );
                if let Some(page) = canvas.as_mut() {
                    let rgba = expand_image(&session.image, session.image_w, session.image_h);
                    page.concat(crate::matrix::Matrix::translate(x.min(x2), y.min(y2)));
                    page.fill_image(
                        session.image_w,
                        session.image_h,
                        4,
                        rgba,
                        crate::matrix::Matrix::scale((x2 - x).abs() / session.image_w as f64, (y2 - y).abs() / session.image_h as f64),
                        false,
                    )?;
                }
            }
            Ok(())
        }
        other => {
            if host.strict() {
                Err(language("E-xl-unknown", format!("unknown PCL XL operator {other:#x}")))
            } else {
                host.warn(Warning::new(
                    "W-xl-unknown",
                    format!("skipped unknown PCL XL operator {other:#x}"),
                ));
                Ok(())
            }
        }
    }
}

fn color_of(attrs: &[(u16, Value)]) -> Option<[f64; 3]> {
    if let Some(Value::Bytes(bytes)) = attr(attrs, A_RGB) {
        if bytes.len() >= 3 {
            return Some([
                bytes[0] as f64 / 255.0,
                bytes[1] as f64 / 255.0,
                bytes[2] as f64 / 255.0,
            ]);
        }
    }
    if let Some(v) = attr(attrs, A_GRAY).and_then(Value::num) {
        let g = if v > 1.0 { v / 255.0 } else { v };
        return Some([g, g, g]);
    }
    None
}

fn media_inches(attrs: &[(u16, Value)]) -> (f64, f64) {
    if let Some(Value::Xy(x, y)) = attr(attrs, A_CUSTOM_MEDIA) {
        let (x, y) = (*x, *y);
        return match attr(attrs, A_CUSTOM_UNITS).and_then(Value::num).unwrap_or(0.0) as i32 {
            1 => (x / 25.4, y / 25.4),
            2 => (x / 254.0, y / 254.0),
            _ => (x, y),
        };
    }
    match attr(attrs, A_MEDIA_SIZE).and_then(Value::num).unwrap_or(0.0) as i32 {
        1 => (8.5, 14.0),
        2 => (8.27, 11.69),
        4 => (11.0, 17.0),
        5 => (11.69, 16.54),
        19 => (5.83, 8.27),
        _ => (8.5, 11.0),
    }
}

fn expand_image(data: &[u8], width: u32, height: u32) -> Vec<u8> {
    let need = width as usize * height as usize;
    let mut rgba = Vec::with_capacity(need * 4);
    if data.len() >= need * 3 {
        for px in data[..need * 3].chunks(3) {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    } else {
        for pixel in data.iter().take(need) {
            rgba.extend_from_slice(&[*pixel, *pixel, *pixel, 255]);
        }
    }
    rgba
}

impl Session {
    fn map(&self, x: f64, y: f64) -> (f64, f64) {
        let inch_x = (x - self.origin_x) * self.scale_x / self.units_x;
        let inch_y = (y - self.origin_y) * self.scale_y / self.units_y;
        let (pt_x, pt_y_down) = match self.measure {
            1 => (inch_x / 25.4 * 72.0, inch_y / 25.4 * 72.0),
            2 => (inch_x / 254.0 * 72.0, inch_y / 254.0 * 72.0),
            _ => (inch_x * 72.0, inch_y * 72.0),
        };
        (pt_x, self.page_h - pt_y_down)
    }
}

impl Value {
    fn num(&self) -> Option<f64> {
        match self {
            Value::Num(v) => Some(*v),
            _ => None,
        }
    }
}

fn attr<'a>(attrs: &'a [(u16, Value)], id: u16) -> Option<&'a Value> {
    attrs.iter().rev().find(|(key, _)| *key == id).map(|(_, value)| value)
}

fn body_start(bytes: &[u8]) -> Result<usize> {
    let sig = b") HP-PCL XL";
    let pos = bytes
        .windows(sig.len())
        .position(|window| window == sig)
        .ok_or_else(|| language("E-xl-binding", "PCL XL binding string is missing"))?;
    let mut i = pos + sig.len();
    let limit = (i + 120).min(bytes.len());
    if let Some(rel) = bytes[i..limit].iter().position(|byte| *byte == b'\n' || *byte == b'\r') {
        i += rel + 1;
        if bytes.get(i) == Some(&b'\n') {
            i += 1;
        }
    }
    Ok(i)
}

fn read_value(bytes: &[u8], mut i: usize, tag: u8) -> Result<(Value, usize)> {
    if (0xc8..=0xcd).contains(&tag) {
        let (len, next) = read_scalar(bytes, i)?;
        i = next;
        let width = match tag {
            0xc8 => 1,
            0xc9 | 0xcb => 2,
            _ => 4,
        };
        let nbytes = len as usize * width;
        let data = bytes
            .get(i..i + nbytes)
            .ok_or_else(|| language("E-xl", "PCL XL array is truncated"))?
            .to_vec();
        return Ok((Value::Bytes(data), i + nbytes));
    }
    if (0xd0..=0xd5).contains(&tag) {
        let (x, i) = read_component(bytes, i, tag - 0xd0)?;
        let (y, i) = read_component(bytes, i, tag - 0xd0)?;
        return Ok((Value::Xy(x, y), i));
    }
    if (0xe0..=0xe5).contains(&tag) {
        let base = tag - 0xe0;
        let (x1, i) = read_component(bytes, i, base)?;
        let (y1, i) = read_component(bytes, i, base)?;
        let (x2, i) = read_component(bytes, i, base)?;
        let (y2, i) = read_component(bytes, i, base)?;
        return Ok((Value::Box(x1, y1, x2, y2), i));
    }
    let (n, i) = read_component(bytes, i, tag - 0xc0)?;
    Ok((Value::Num(n), i))
}

fn read_scalar(bytes: &[u8], i: usize) -> Result<(u32, usize)> {
    let tag = *bytes.get(i).ok_or_else(|| language("E-xl", "array length is missing"))?;
    let (n, next) = read_component(bytes, i + 1, tag - 0xc0)?;
    Ok((n as u32, next))
}

fn read_component(bytes: &[u8], i: usize, kind: u8) -> Result<(f64, usize)> {
    match kind {
        0 => Ok((*bytes.get(i).ok_or_else(|| language("E-xl", "ubyte is missing"))? as f64, i + 1)),
        1 => Ok((read_u16(bytes, i)? as f64, i + 2)),
        2 => Ok((read_u32(bytes, i)? as f64, i + 4)),
        3 => Ok((read_u16(bytes, i)? as i16 as f64, i + 2)),
        4 => Ok((read_u32(bytes, i)? as i32 as f64, i + 4)),
        5 => {
            let bits = read_u32(bytes, i)?;
            Ok((f32::from_bits(bits) as f64, i + 4))
        }
        _ => Err(language("E-xl", format!("PCL XL data tag {kind:#x} is unknown"))),
    }
}

fn read_u16(bytes: &[u8], i: usize) -> Result<u16> {
    let pair = bytes.get(i..i + 2).ok_or_else(|| language("E-xl", "uint16 is truncated"))?;
    Ok(u16::from_le_bytes([pair[0], pair[1]]))
}

fn read_u32(bytes: &[u8], i: usize) -> Result<u32> {
    let quad = bytes.get(i..i + 4).ok_or_else(|| language("E-xl", "uint32 is truncated"))?;
    Ok(u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Collect {
        pages: Vec<crate::graphics::Raster>,
        warnings: Vec<&'static str>,
        strict: bool,
    }

    impl Host for Collect {
        fn emit(&mut self, canvas: &Canvas, _source_page: u32) -> Result<()> {
            self.pages.push(canvas.rasterize(0)?);
            Ok(())
        }
        fn should_paint(&self, _source_page: u32) -> bool {
            true
        }
        fn warn(&mut self, warning: Warning) {
            self.warnings.push(warning.code);
        }
        fn strict(&self) -> bool {
            self.strict
        }
        fn resolution(&self) -> (f64, f64) {
            (72.0, 72.0)
        }
        fn transparent(&self) -> bool {
            false
        }
    }

    fn u16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }

    fn stream_red_square() -> Vec<u8> {
        let mut out = b") HP-PCL XL;2;1;\n".to_vec();
        out.push(0xc0);
        out.push(0);
        out.extend_from_slice(&[0xf8, A_MEASURE as u8, BEGIN_SESSION]);
        // UnitsPerMeasure 72,72 then the attribute must precede the operator.
        // Rebuild the session operator properly below.
        out
    }

    fn red_page() -> Vec<u8> {
        let mut out = b") HP-PCL XL;2;1;\n".to_vec();
        // Measure = eInch
        out.extend_from_slice(&[0xc0, 0, 0xf8, A_MEASURE as u8]);
        // UnitsPerMeasure = 72,72
        out.push(0xd1);
        out.extend_from_slice(&u16(72));
        out.extend_from_slice(&u16(72));
        out.extend_from_slice(&[0xf8, A_UNITS as u8, BEGIN_SESSION]);
        // Custom media 1 x 1 inch, portrait.
        out.push(0xd5);
        out.extend_from_slice(&1f32.to_le_bytes());
        out.extend_from_slice(&1f32.to_le_bytes());
        out.extend_from_slice(&[0xf8, A_CUSTOM_MEDIA as u8]);
        out.extend_from_slice(&[0xc0, 0, 0xf8, A_CUSTOM_UNITS as u8]);
        out.extend_from_slice(&[0xc0, 0, 0xf8, A_ORIENTATION as u8, BEGIN_PAGE]);
        // RGB brush
        out.extend_from_slice(&[0xc8, 0xc0, 3, 255, 0, 0, 0xf8, A_RGB as u8, 0x63]);
        // Rectangle covering the page in session units.
        out.push(0xe3);
        for n in [0i16, 0, 72, 72] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out.extend_from_slice(&[0xf8, A_BOUNDING_BOX as u8, RECTANGLE, END_PAGE, END_SESSION]);
        out
    }

    #[test]
    fn covers_pclxl() {
        crate::covers!(
            "FG08-REQ-001",
            "FG08-REQ-002",
            "FG08-REQ-003",
            "FG08-REQ-004",
            "FG08-REQ-008"
        );
    }

    #[test]
    fn red_square_fills_a_one_inch_page() {
        let mut host = Collect { pages: Vec::new(), warnings: Vec::new(), strict: false };
        run(&red_page(), &mut host).unwrap();
        assert_eq!(host.pages.len(), 1);
        assert_eq!(host.pages[0].width, 72);
        assert_eq!(host.pages[0].height, 72);
        assert!(host.pages[0].rgba.chunks(4).all(|px| px == [255, 0, 0, 255]));
    }

    #[test]
    fn missing_binding_is_language() {
        let mut host = Collect { pages: Vec::new(), warnings: Vec::new(), strict: false };
        let err = run(b"\x41\x42", &mut host).unwrap_err();
        assert_eq!(err.code, "E-xl-binding");
    }

    #[test]
    fn unknown_operator_warns_or_stops() {
        let mut bytes = b") HP-PCL XL;2;1;\n".to_vec();
        bytes.push(0x01);
        let mut repair = Collect { pages: Vec::new(), warnings: Vec::new(), strict: false };
        run(&bytes, &mut repair).unwrap();
        assert_eq!(repair.warnings, vec!["W-xl-unknown"]);
        let mut strict = Collect { pages: Vec::new(), warnings: Vec::new(), strict: true };
        let err = run(&bytes, &mut strict).unwrap_err();
        assert_eq!(err.class, crate::error::Class::Language);
    }

    #[test]
    fn stream_name_does_not_touch_a_sentinel() {
        let dir = std::env::temp_dir().join(format!("postscribe-xl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("secret");
        std::fs::write(&sentinel, b"keep").unwrap();
        let path = sentinel.display().to_string();
        let mut bytes = b") HP-PCL XL;2;1;\n".to_vec();
        bytes.push(0xc8);
        bytes.push(0xc0);
        bytes.push(path.len() as u8);
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(&[0xf8, 139, OPEN_DATA_SOURCE]);
        let mut host = Collect { pages: Vec::new(), warnings: Vec::new(), strict: false };
        run(&bytes, &mut host).unwrap();
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = stream_red_square();
    }
}

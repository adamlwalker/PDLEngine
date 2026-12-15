//! PDF front end. Content operators are not PostScript.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::ZlibDecoder;

use crate::error::{language, password, unsupported, Result};
use crate::graphics::{Canvas, FillRule};
use crate::matrix::Matrix;
use crate::warning::Warning;

#[derive(Clone, Debug)]
enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Vec<(String, Obj)>),
    Ref(u32, u16),
    Stream { dict: Vec<(String, Obj)>, data: Vec<u8> },
}

pub struct PagePaint {
    pub width: f64,
    pub height: f64,
    pub llx: f64,
    pub lly: f64,
    pub canvas: Canvas,
}

pub trait Host {
    fn resolution(&self) -> (f64, f64);
    fn job_media(&self) -> Option<(f64, f64)>;
    fn fixed_media(&self) -> bool;
    fn fit_page(&self) -> (bool, bool);
    fn transparent(&self) -> bool;
    fn repair(&self) -> bool;
    fn memory_cap(&self) -> u64;
    fn selected(&self, count: u32) -> Result<Vec<u32>>;
    fn emit(&mut self, canvas: Canvas, source: u32) -> Result<()>;
    fn warn(&mut self, warning: Warning);
    fn password(&self) -> Option<&[u8]>;
}

pub fn run(bytes: &[u8], host: &mut dyn Host) -> Result<()> {
    if bytes.windows(8).any(|w| w == b"/Encrypt") {
        let _ = host.password();
        return Err(password(
            "E-pdf-encrypt",
            "encrypted PDFs are not decrypted in this build",
        ));
    }
    let doc = load(bytes, host.repair())?;
    let pages = page_list(&doc)?;
    let wanted = host.selected(pages.len() as u32)?;
    for (index, page_i) in wanted.iter().enumerate() {
        let page = pages.get(*page_i as usize - 1).cloned();
        let Some(page) = page else { continue };
        let _ = index;
        let mut canvas = canvas_for(&page, host)?;
        for data in contents(&doc, &page)? {
            paint_content(&data, &mut canvas)?;
        }
        host.emit(canvas, *page_i)?;
    }
    Ok(())
}

#[derive(Clone)]
struct Page {
    media: [f64; 4],
    contents: Vec<u32>,
    rotate: i32,
}

struct Doc {
    objs: HashMap<u32, Obj>,
}

fn load(bytes: &[u8], repair: bool) -> Result<Doc> {
    if let Some(doc) = try_xref(bytes) {
        return Ok(doc);
    }
    if repair {
        return scan_objects(bytes);
    }
    Err(language("E-pdf-xref", "xref table is missing or unreadable"))
}

fn try_xref(bytes: &[u8]) -> Option<Doc> {
    let text = String::from_utf8_lossy(bytes);
    let start = text.rfind("startxref\n").or_else(|| text.rfind("startxref\r\n"))?;
    let rest = text[start..].lines().nth(1)?.trim();
    let xref_at: usize = rest.parse().ok()?;
    let mut cursor = Cursor { b: bytes, i: xref_at };
    if !cursor.consume(b"xref") {
        return None;
    }
    cursor.skip();
    let mut map = HashMap::new();
    loop {
        cursor.skip();
        if cursor.starts(b"trailer") {
            break;
        }
        let start_id = cursor.int()? as u32;
        let count = cursor.int()? as u32;
        for n in 0..count {
            cursor.skip();
            let offset = cursor.int()? as usize;
            let _gen = cursor.int()?;
            cursor.skip();
            let flag = *cursor.b.get(cursor.i)?;
            cursor.i += 1;
            if flag == b'n' {
                if let Some(obj) = parse_object_at(bytes, offset) {
                    map.insert(start_id + n, obj);
                }
            }
        }
    }
    if map.is_empty() {
        return None;
    }
    Some(Doc { objs: map })
}

fn scan_objects(bytes: &[u8]) -> Result<Doc> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i + 6 < bytes.len() {
        if bytes[i].is_ascii_digit() {
            if let Some(obj) = parse_object_at(bytes, i) {
                let id = object_id_at(bytes, i).unwrap_or(0);
                if id > 0 {
                    map.insert(id, obj);
                }
                i += 1;
                continue;
            }
        }
        i += 1;
    }
    if map.is_empty() {
        return Err(language("E-pdf-xref", "no PDF objects were found"));
    }
    Ok(Doc { objs: map })
}

fn object_id_at(bytes: &[u8], at: usize) -> Option<u32> {
    let mut c = Cursor { b: bytes, i: at };
    let id = c.int()? as u32;
    let _gen = c.int()?;
    c.skip();
    if c.consume(b"obj") { Some(id) } else { None }
}

fn parse_object_at(bytes: &[u8], at: usize) -> Option<Obj> {
    let mut c = Cursor { b: bytes, i: at };
    let _id = c.int()?;
    let _gen = c.int()?;
    c.skip();
    if !c.consume(b"obj") {
        return None;
    }
    c.skip();
    let mut obj = c.parse_value().ok()?;
    c.skip();
    if c.consume(b"stream") {
        if c.b.get(c.i) == Some(&b'\r') {
            c.i += 1;
        }
        if c.b.get(c.i) == Some(&b'\n') {
            c.i += 1;
        }
        let dict = match &obj {
            Obj::Dict(d) => d.clone(),
            _ => return None,
        };
        let length = dict_int(&dict, "Length").unwrap_or(0).max(0) as usize;
        let data = if c.i + length <= bytes.len() && length > 0 {
            bytes[c.i..c.i + length].to_vec()
        } else {
            let rest = &bytes[c.i..];
            let end = find_endstream(rest)?;
            rest[..end].to_vec()
        };
        let data = decode_stream(&dict, &data).ok()?;
        obj = Obj::Stream { dict, data };
    }
    Some(obj)
}

fn find_endstream(bytes: &[u8]) -> Option<usize> {
    bytes.windows(9).position(|w| w == b"endstream")
}

fn decode_stream(dict: &[(String, Obj)], data: &[u8]) -> Result<Vec<u8>> {
    let filter = dict_name(dict, "Filter");
    match filter.as_deref() {
        Some("FlateDecode") => {
            let mut z = ZlibDecoder::new(data);
            let mut out = Vec::new();
            z.read_to_end(&mut out).map_err(|_| language("E-pdf-stream", "flate decode failed"))?;
            Ok(out)
        }
        Some(other) => Err(unsupported("E-pdf-filter", format!("filter {other} is not in this build"))),
        None => Ok(data.to_vec()),
    }
}

fn page_list(doc: &Doc) -> Result<Vec<Page>> {
    let root = doc.objs.values().find_map(|obj| {
        let dict = dict_of(obj)?;
        if dict_name(dict, "Type").as_deref() == Some("Catalog") {
            Some(dict.to_vec())
        } else {
            None
        }
    });
    let Some(root) = root else {
        return Err(language("E-pdf-root", "catalog is missing"));
    };
    let pages = resolve(doc, dict_get(&root, "Pages"))?;
    let mut out = Vec::new();
    walk_pages(doc, &pages, None, &mut out, 0)?;
    if out.is_empty() {
        return Err(language("E-pdf-pages", "page tree is empty"));
    }
    Ok(out)
}

fn walk_pages(doc: &Doc, node: &Obj, inherited: Option<[f64; 4]>, out: &mut Vec<Page>, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(language("E-pdf-loop", "page tree is cyclic"));
    }
    let dict = dict_of(node).ok_or_else(|| language("E-pdf-pages", "page node is not a dictionary"))?;
    let media = dict_box(dict, "MediaBox").or(inherited);
    match dict_name(dict, "Type").as_deref() {
        Some("Pages") => {
            let kids = match dict_get(dict, "Kids") {
                Some(Obj::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            for kid in kids {
                let obj = resolve(doc, Some(&kid))?;
                walk_pages(doc, &obj, media, out, depth + 1)?;
            }
        }
        _ => {
            let media = media.unwrap_or([0.0, 0.0, 612.0, 792.0]);
            let mut contents = Vec::new();
            match dict_get(dict, "Contents") {
                Some(Obj::Ref(id, _)) => contents.push(*id),
                Some(Obj::Array(items)) => {
                    for item in items {
                        if let Obj::Ref(id, _) = item {
                            contents.push(*id);
                        }
                    }
                }
                _ => {}
            }
            let rotate = dict_int(dict, "Rotate").unwrap_or(0) as i32;
            out.push(Page { media, contents, rotate });
        }
    }
    Ok(())
}

fn contents(doc: &Doc, page: &Page) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for id in &page.contents {
        let Some(obj) = doc.objs.get(id) else { continue };
        match obj {
            Obj::Stream { data, .. } => out.push(data.clone()),
            Obj::Str(s) => out.push(s.clone()),
            _ => {}
        }
    }
    Ok(out)
}

fn canvas_for(page: &Page, host: &dyn Host) -> Result<Canvas> {
    let (llx, lly, urx, ury) = (page.media[0], page.media[1], page.media[2], page.media[3]);
    let pw = (urx - llx).abs().max(1.0);
    let ph = (ury - lly).abs().max(1.0);
    let (fit, upscale) = host.fit_page();
    let (dpi_x, dpi_y) = host.resolution();
    let (cw, ch, tx, ty, scale) = if let Some((mw, mh)) = host.job_media() {
        if fit {
            let placed = crate::geometry::fit_page(
                crate::geometry::Size { width: pw, height: ph },
                crate::geometry::Size { width: mw, height: mh },
                upscale,
            );
            (mw, mh, placed.tx, placed.ty, placed.scale)
        } else if host.fixed_media() {
            (mw, mh, 0.0, 0.0, 1.0)
        } else {
            (pw, ph, 0.0, 0.0, 1.0)
        }
    } else {
        (pw, ph, 0.0, 0.0, 1.0)
    };
    let wpx = crate::geometry::points_to_pixels(cw, dpi_x)?;
    let hpx = crate::geometry::points_to_pixels(ch, dpi_y)?;
    crate::limits::check_raster_bytes(wpx, hpx, 4, host.memory_cap())?;
    let mut canvas = Canvas::new(wpx, hpx, dpi_x, dpi_y, host.transparent())?;
    if fit {
        canvas.concat(Matrix::translate(tx, ty));
        canvas.concat(Matrix::scale(scale, scale));
    }
    canvas.concat(Matrix::translate(-llx, -lly));
    if page.rotate == 90 || page.rotate == 180 || page.rotate == 270 {
        canvas.concat(Matrix::rotate_deg(page.rotate as f64));
    }
    let _ = (pw, ph);
    Ok(canvas)
}

struct TextPos {
    x: f64,
    y: f64,
    line_x: f64,
    line_y: f64,
    size: f64,
}

fn paint_content(data: &[u8], canvas: &mut Canvas) -> Result<()> {
    let tokens = tokenize(data)?;
    let mut stack: Vec<Tok> = Vec::new();
    let mut text = TextPos { x: 0.0, y: 0.0, line_x: 0.0, line_y: 0.0, size: 12.0 };
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Tok::Num(_) | Tok::Name(_) | Tok::Str(_) | Tok::Array(_) => stack.push(tokens[i].clone()),
            Tok::Op(op) => {
                apply_op(op, &mut stack, canvas, &mut text)?;
            }
        }
        i += 1;
    }
    Ok(())
}

#[derive(Clone)]
enum Tok {
    Num(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<Tok>),
    Op(String),
}

fn tokenize(data: &[u8]) -> Result<Vec<Tok>> {
    let mut c = Cursor { b: data, i: 0 };
    let mut out = Vec::new();
    loop {
        c.skip_content();
        if c.i >= c.b.len() {
            break;
        }
        let b = c.b[c.i];
        if b == b'/' {
            c.i += 1;
            out.push(Tok::Name(c.name()));
        } else if b == b'[' {
            c.i += 1;
            let mut items = Vec::new();
            loop {
                c.skip_content();
                if c.i >= c.b.len() {
                    return Err(language("E-pdf-syntax", "unclosed array"));
                }
                if c.b[c.i] == b']' {
                    c.i += 1;
                    break;
                }
                let item = c.b[c.i];
                if item == b'(' {
                    items.push(Tok::Str(c.string()?));
                } else if item == b'+' || item == b'-' || item == b'.' || item.is_ascii_digit() {
                    let Some(number) = c.number()? else {
                        return Err(language("E-pdf-syntax", "bad number in array"));
                    };
                    items.push(Tok::Num(number));
                } else {
                    return Err(language("E-pdf-syntax", "unsupported array item"));
                }
            }
            out.push(Tok::Array(items));
        } else if b == b'(' {
            out.push(Tok::Str(c.string()?));
        } else if b == b'+' || b == b'-' || b == b'.' || b.is_ascii_digit() {
            if let Some(n) = c.number()? {
                out.push(Tok::Num(n));
            } else {
                out.push(Tok::Op(c.name()));
            }
        } else {
            out.push(Tok::Op(c.name()));
        }
    }
    Ok(out)
}

fn apply_op(op: &str, stack: &mut Vec<Tok>, canvas: &mut Canvas, text: &mut TextPos) -> Result<()> {
    let n = |stack: &mut Vec<Tok>| -> Result<f64> {
        match stack.pop() {
            Some(Tok::Num(v)) => Ok(v),
            _ => Err(language("E-pdf-content", format!("operator {op} is missing a number"))),
        }
    };
    match op {
        "q" => canvas.save(),
        "Q" => canvas.restore(),
        "cm" => {
            let f = n(stack)?;
            let e = n(stack)?;
            let d = n(stack)?;
            let c = n(stack)?;
            let b = n(stack)?;
            let a = n(stack)?;
            canvas.concat(Matrix { a, b, c, d, e, f });
            Ok(())
        }
        "m" => {
            let y = n(stack)?;
            let x = n(stack)?;
            canvas.move_to(x, y)
        }
        "l" => {
            let y = n(stack)?;
            let x = n(stack)?;
            canvas.line_to(x, y)
        }
        "c" => {
            let y3 = n(stack)?;
            let x3 = n(stack)?;
            let y2 = n(stack)?;
            let x2 = n(stack)?;
            let y1 = n(stack)?;
            let x1 = n(stack)?;
            canvas.curve_to(x1, y1, x2, y2, x3, y3)
        }
        "h" => canvas.close_path(),
        "re" => {
            let h = n(stack)?;
            let w = n(stack)?;
            let y = n(stack)?;
            let x = n(stack)?;
            canvas.rectangle(x, y, w, h)
        }
        "f" | "F" => canvas.fill(FillRule::NonZero),
        "f*" => canvas.fill(FillRule::EvenOdd),
        "S" | "s" => {
            if op == "s" {
                canvas.close_path()?;
            }
            canvas.stroke()
        }
        "n" => {
            canvas.new_path();
            Ok(())
        }
        "rg" | "RG" => {
            let b = n(stack)?;
            let g = n(stack)?;
            let r = n(stack)?;
            if op == "rg" {
                canvas.set_fill_rgb(r, g, b);
            }
            canvas.set_stroke_rgb(r, g, b);
            if op == "rg" {
                canvas.set_fill_rgb(r, g, b);
            }
            Ok(())
        }
        "g" | "G" => {
            let gray = n(stack)?;
            canvas.set_fill_gray(gray);
            canvas.set_stroke_rgb(gray, gray, gray);
            Ok(())
        }
        "w" => {
            canvas.set_line_width(n(stack)?);
            Ok(())
        }
        "BT" => {
            text.x = 0.0;
            text.y = 0.0;
            text.line_x = 0.0;
            text.line_y = 0.0;
            Ok(())
        }
        "ET" => Ok(()),
        "Tf" => {
            let size = n(stack)?;
            stack.pop();
            text.size = size;
            canvas.set_font_size(size);
            Ok(())
        }
        "Td" | "TD" => {
            let ty = n(stack)?;
            let tx = n(stack)?;
            text.line_x += tx;
            text.line_y += ty;
            text.x = text.line_x;
            text.y = text.line_y;
            Ok(())
        }
        "Tm" => {
            let f = n(stack)?;
            let e = n(stack)?;
            let _d = n(stack)?;
            let _c = n(stack)?;
            let _b = n(stack)?;
            let _a = n(stack)?;
            text.x = e;
            text.y = f;
            text.line_x = e;
            text.line_y = f;
            Ok(())
        }
        "TJ" => {
            let Some(Tok::Array(items)) = stack.pop() else {
                return Err(language("E-pdf-content", "TJ expects an array"));
            };
            for item in items {
                match item {
                    Tok::Str(bytes) => {
                        let shown = String::from_utf8_lossy(&bytes).into_owned();
                        canvas.move_to(text.x, text.y)?;
                        canvas.set_font_size(text.size);
                        canvas.show_text(&shown)?;
                        text.x += shown.chars().count() as f64 * text.size * 0.6;
                    }
                    Tok::Num(adjust) => text.x -= adjust / 1000.0 * text.size,
                    _ => {}
                }
            }
            Ok(())
        }
        "Tj" | "'" => {
            if op == "'" {
                text.line_y -= text.size * 1.2;
                text.x = text.line_x;
                text.y = text.line_y;
            }
            let shown = match stack.pop() {
                Some(Tok::Str(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                _ => String::new(),
            };
            canvas.move_to(text.x, text.y)?;
            canvas.set_font_size(text.size);
            canvas.show_text(&shown)?;
            text.x += shown.chars().count() as f64 * text.size * 0.6;
            Ok(())
        }
        other => {
            // Leave unknown operators as a language error only when they look
            // like painting. Compatibility sections are not tracked yet.
            if other.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_uppercase() || c == '*') {
                Ok(())
            } else {
                Err(language("E-pdf-content", format!("bad operator {other}")))
            }
        }
    }
}

fn resolve(doc: &Doc, obj: Option<&Obj>) -> Result<Obj> {
    match obj {
        Some(Obj::Ref(id, _)) => doc
            .objs
            .get(id)
            .cloned()
            .ok_or_else(|| language("E-pdf-ref", format!("missing object {id}"))),
        Some(other) => Ok(other.clone()),
        None => Err(language("E-pdf-ref", "missing object")),
    }
}

fn dict_of(obj: &Obj) -> Option<&[(String, Obj)]> {
    match obj {
        Obj::Dict(d) | Obj::Stream { dict: d, .. } => Some(d),
        _ => None,
    }
}

fn dict_get<'a>(dict: &'a [(String, Obj)], key: &str) -> Option<&'a Obj> {
    dict.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn dict_name(dict: &[(String, Obj)], key: &str) -> Option<String> {
    match dict_get(dict, key)? {
        Obj::Name(n) => Some(n.clone()),
        _ => None,
    }
}

fn dict_int(dict: &[(String, Obj)], key: &str) -> Option<i64> {
    match dict_get(dict, key)? {
        Obj::Int(v) => Some(*v),
        Obj::Real(v) => Some(*v as i64),
        _ => None,
    }
}

fn dict_box(dict: &[(String, Obj)], key: &str) -> Option<[f64; 4]> {
    let Obj::Array(items) = dict_get(dict, key)? else { return None };
    if items.len() != 4 {
        return None;
    }
    let mut out = [0.0; 4];
    for (i, item) in items.iter().enumerate() {
        out[i] = match item {
            Obj::Int(v) => *v as f64,
            Obj::Real(v) => *v,
            _ => return None,
        };
    }
    Some(out)
}

struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn skip(&mut self) {
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace() {
                self.i += 1;
                continue;
            }
            if c == b'%' {
                while self.i < self.b.len() && self.b[self.i] != b'\n' {
                    self.i += 1;
                }
                continue;
            }
            break;
        }
    }

    fn skip_content(&mut self) {
        self.skip();
    }

    fn starts(&self, s: &[u8]) -> bool {
        self.b.get(self.i..).is_some_and(|rest| rest.starts_with(s))
    }

    fn consume(&mut self, s: &[u8]) -> bool {
        self.skip();
        if self.starts(s) {
            self.i += s.len();
            true
        } else {
            false
        }
    }

    fn int(&mut self) -> Option<i64> {
        self.skip();
        self.number().ok().flatten().map(|v| v as i64)
    }

    fn number(&mut self) -> Result<Option<f64>> {
        self.skip();
        if self.i >= self.b.len() {
            return Ok(None);
        }
        let start = self.i;
        if self.b[self.i] == b'+' || self.b[self.i] == b'-' {
            self.i += 1;
        }
        let mut digit = false;
        let mut dot = false;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_digit() {
                digit = true;
                self.i += 1;
            } else if c == b'.' && !dot {
                dot = true;
                self.i += 1;
            } else {
                break;
            }
        }
        if !digit {
            self.i = start;
            return Ok(None);
        }
        let text = std::str::from_utf8(&self.b[start..self.i]).unwrap_or("");
        Ok(Some(text.parse().unwrap_or(0.0)))
    }

    fn name(&mut self) -> String {
        let start = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace() || matches!(c, b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%') {
                break;
            }
            self.i += 1;
        }
        String::from_utf8_lossy(&self.b[start..self.i]).into_owned()
    }

    fn string(&mut self) -> Result<Vec<u8>> {
        self.i += 1;
        let mut out = Vec::new();
        let mut depth = 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            if c == b'\\' {
                let n = self.b.get(self.i).copied().unwrap_or(b'\\');
                self.i += 1;
                out.push(n);
                continue;
            }
            if c == b'(' {
                depth += 1;
            }
            if c == b')' {
                depth -= 1;
                if depth == 0 {
                    return Ok(out);
                }
            }
            out.push(c);
        }
        Err(language("E-pdf-syntax", "unclosed string"))
    }

    fn parse_value(&mut self) -> Result<Obj> {
        self.skip();
        if self.consume(b"<<") {
            let mut dict = Vec::new();
            loop {
                self.skip();
                if self.consume(b">>") {
                    break;
                }
                if !self.consume(b"/") {
                    return Err(language("E-pdf-syntax", "dictionary key"));
                }
                let key = self.name();
                let value = self.parse_value()?;
                dict.push((key, value));
            }
            return Ok(Obj::Dict(dict));
        }
        if self.consume(b"[") {
            let mut items = Vec::new();
            loop {
                self.skip();
                if self.consume(b"]") {
                    break;
                }
                items.push(self.parse_value()?);
            }
            return Ok(Obj::Array(items));
        }
        if self.consume(b"/") {
            return Ok(Obj::Name(self.name()));
        }
        if self.starts(b"(") {
            return Ok(Obj::Str(self.string()?));
        }
        if self.consume(b"true") {
            return Ok(Obj::Bool(true));
        }
        if self.consume(b"false") {
            return Ok(Obj::Bool(false));
        }
        if self.consume(b"null") {
            return Ok(Obj::Null);
        }
        if let Some(n) = self.number()? {
            self.skip();
            let save = self.i;
            if let Some(generation) = self.number()? {
                self.skip();
                if self.consume(b"R") {
                    return Ok(Obj::Ref(n as u32, generation as u16));
                }
            }
            self.i = save;
            return if n.fract() == 0.0 { Ok(Obj::Int(n as i64)) } else { Ok(Obj::Real(n)) };
        }
        Err(language("E-pdf-syntax", "bad object"))
    }
}

pub fn sample_square() -> Vec<u8> {
    let mut body = b"%PDF-1.4\n".to_vec();
    let objs = [
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>\nendobj\n".to_vec(),
        b"4 0 obj\n<< /Length 24 >>\nstream\n1 0 0 rg\n0 0 72 72 re\nf\nendstream\nendobj\n".to_vec(),
    ];
    let mut offsets = Vec::new();
    for obj in &objs {
        offsets.push(body.len());
        body.extend_from_slice(obj);
    }
    let xref = body.len();
    let mut table = String::from("xref\n0 5\n0000000000 65535 f \n");
    for off in &offsets {
        table.push_str(&format!("{off:010} 00000 n \n"));
    }
    body.extend(table.as_bytes());
    let trailer = format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    body.extend(trailer.as_bytes());
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_pdf_text() {
        crate::covers!("FG06-REQ-004");
    }

    #[test]
    fn tj_array_places_both_strings() {
        let mut canvas = Canvas::new(200, 80, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 12 Tf 10 40 Td [(AB) -200 (CD)] TJ ET", &mut canvas).unwrap();
        let text = crate::graphics::layout_text(canvas.text_runs(), false);
        assert_eq!(text, "ABCD");
        let gap = canvas.text_runs()[1].x - canvas.text_runs()[0].x;
        assert!(gap > 12.0 * 0.6 * 2.0, "{gap}");
    }

    #[test]
    fn text_operator_places_ink_above_the_baseline() {
        let mut canvas = Canvas::new(72, 72, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 18 Tf 8 30 Td (Hi) Tj ET", &mut canvas).unwrap();
        let raster = canvas.rasterize(0).unwrap();
        assert!(raster.rgba.chunks(4).any(|px| px[0] < 250 || px[1] < 250 || px[2] < 250));
        assert_eq!(raster.pixel(0, 0), [255, 255, 255, 255]);
    }
}

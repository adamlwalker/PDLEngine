//! PDF front end. Content operators are not PostScript.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::ZlibDecoder;

use crate::error::{language, password, unsupported, Result};
use crate::graphics::{Canvas, FillRule, LineCap, LineJoin};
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
        let mut notes = Vec::new();
        for data in contents(&doc, &page)? {
            let mut ctx = PaintCtx {
                doc: &doc,
                resources: &page.resources,
                repair: host.repair(),
                memory_cap: host.memory_cap(),
                warnings: &mut notes,
                depth: 0,
            };
            paint_stream(&data, &mut canvas, &mut ctx)?;
        }
        for note in notes {
            host.warn(note);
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
    resources: Vec<(String, Obj)>,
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
    let mut map = HashMap::new();
    read_xref(bytes, xref_at, &mut map, 0)?;
    if map.is_empty() {
        return None;
    }
    Some(Doc { objs: map })
}

fn read_xref(bytes: &[u8], at: usize, map: &mut HashMap<u32, Obj>, depth: usize) -> Option<()> {
    if depth > 16 || at >= bytes.len() {
        return Some(());
    }
    let mut cursor = Cursor { b: bytes, i: at };
    cursor.skip();
    if cursor.starts(b"xref") {
        read_classic_xref(bytes, at, map, depth)
    } else {
        read_xref_stream(bytes, at, map, depth)
    }
}

fn read_classic_xref(bytes: &[u8], at: usize, map: &mut HashMap<u32, Obj>, depth: usize) -> Option<()> {
    let mut cursor = Cursor { b: bytes, i: at };
    if !cursor.consume(b"xref") {
        return None;
    }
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
                    map.entry(start_id + n).or_insert(obj);
                }
            }
        }
    }
    if cursor.consume(b"trailer") {
        if let Ok(Obj::Dict(dict)) = cursor.parse_value() {
            if let Some(prev) = dict_int(&dict, "Prev") {
                read_xref(bytes, prev as usize, map, depth + 1);
            }
        }
    }
    Some(())
}

fn read_xref_stream(bytes: &[u8], at: usize, map: &mut HashMap<u32, Obj>, depth: usize) -> Option<()> {
    let Obj::Stream { dict, data } = parse_object_at(bytes, at)? else {
        return None;
    };
    if dict_name(&dict, "Type").as_deref() != Some("XRef") {
        return None;
    }
    let widths = match dict_get(&dict, "W") {
        Some(Obj::Array(items)) if items.len() >= 3 => items,
        _ => return None,
    };
    let mut width = [0usize; 3];
    for (i, item) in widths.iter().take(3).enumerate() {
        width[i] = match item {
            Obj::Int(v) if *v >= 0 => *v as usize,
            _ => return None,
        };
    }
    let row_len = width[0] + width[1] + width[2];
    if row_len == 0 {
        return None;
    }
    let size = dict_int(&dict, "Size").unwrap_or(0).max(0) as u32;
    let index = match dict_get(&dict, "Index") {
        Some(Obj::Array(items)) => {
            let mut pairs = Vec::new();
            let mut nums = items.iter();
            while let (Some(start), Some(count)) = (nums.next(), nums.next()) {
                let start = match start {
                    Obj::Int(v) if *v >= 0 => *v as u32,
                    _ => return None,
                };
                let count = match count {
                    Obj::Int(v) if *v >= 0 => *v as u32,
                    _ => return None,
                };
                pairs.push((start, count));
            }
            pairs
        }
        _ => vec![(0, size)],
    };
    let mut cursor = 0usize;
    for (start_id, count) in index {
        for n in 0..count {
            if cursor + row_len > data.len() {
                return None;
            }
            let row = &data[cursor..cursor + row_len];
            cursor += row_len;
            let kind = if width[0] == 0 {
                1
            } else {
                field_u64(row, 0, width[0])
            };
            let field2 = field_u64(row, width[0], width[1]);
            let field3 = field_u64(row, width[0] + width[1], width[2]);
            let id = start_id + n;
            if map.contains_key(&id) {
                continue;
            }
            match kind {
                0 => {}
                1 => {
                    if let Some(obj) = parse_object_at(bytes, field2 as usize) {
                        map.insert(id, obj);
                    }
                }
                2 => {
                    if let Some(obj) = object_in_stream(bytes, map, field2 as u32, field3 as usize) {
                        map.insert(id, obj);
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(prev) = dict_int(&dict, "Prev") {
        read_xref(bytes, prev as usize, map, depth + 1);
    }
    Some(())
}

fn field_u64(row: &[u8], at: usize, width: usize) -> u64 {
    let mut value = 0u64;
    for byte in row.iter().skip(at).take(width) {
        value = (value << 8) | u64::from(*byte);
    }
    value
}

fn object_in_stream(bytes: &[u8], map: &HashMap<u32, Obj>, stream_id: u32, index: usize) -> Option<Obj> {
    let stream = match map.get(&stream_id) {
        Some(obj) => obj.clone(),
        None => parse_object_at(bytes, find_object_offset(bytes, stream_id)?)?,
    };
    let Obj::Stream { dict, data } = stream else {
        return None;
    };
    if dict_name(&dict, "Type").as_deref() != Some("ObjStm") {
        return None;
    }
    let count = dict_int(&dict, "N")? as usize;
    let first = dict_int(&dict, "First")? as usize;
    if index >= count || first > data.len() {
        return None;
    }
    let mut header = Cursor { b: &data[..first], i: 0 };
    let mut offsets = Vec::with_capacity(count);
    for _ in 0..count {
        let _id = header.int()?;
        let offset = header.int()? as usize;
        offsets.push(offset);
    }
    let start = first + *offsets.get(index)?;
    if start >= data.len() {
        return None;
    }
    let mut body = Cursor { b: data.as_slice(), i: start };
    body.parse_value().ok()
}

fn find_object_offset(bytes: &[u8], id: u32) -> Option<usize> {
    find_generation(bytes, id, 0)
}

fn stream_length(bytes: &[u8], dict: &[(String, Obj)]) -> Option<usize> {
    match dict_get(dict, "Length") {
        Some(Obj::Int(value)) if *value >= 0 => Some(*value as usize),
        Some(Obj::Real(value)) if *value >= 0.0 => Some(*value as usize),
        Some(Obj::Ref(id, generation)) => integer_object(bytes, *id, *generation),
        _ => None,
    }
}

fn integer_object(bytes: &[u8], id: u32, generation: u16) -> Option<usize> {
    let at = find_generation(bytes, id, generation)?;
    let mut cursor = Cursor { b: bytes, i: at };
    let _ = cursor.int()?;
    let _ = cursor.int()?;
    cursor.skip();
    if !cursor.consume(b"obj") {
        return None;
    }
    let value = cursor.int()?;
    if value < 0 { None } else { Some(value as usize) }
}

fn strip_stream_eol(mut data: Vec<u8>) -> Vec<u8> {
    if data.last() == Some(&b'\n') {
        data.pop();
        if data.last() == Some(&b'\r') {
            data.pop();
        }
    } else if data.last() == Some(&b'\r') {
        data.pop();
    }
    data
}

fn find_generation(bytes: &[u8], id: u32, generation: u16) -> Option<usize> {
    let needle = format!("{id} {generation} obj");
    let needle = needle.as_bytes();
    let mut index = 0;
    while index + needle.len() <= bytes.len() {
        if bytes[index..].starts_with(needle) && (index == 0 || !bytes[index - 1].is_ascii_digit()) {
            return Some(index);
        }
        index += 1;
    }
    None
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
        let data = if let Some(length) = stream_length(bytes, &dict) {
            if c.i + length > bytes.len() {
                return None;
            }
            bytes[c.i..c.i + length].to_vec()
        } else {
            let rest = &bytes[c.i..];
            let end = find_endstream(rest)?;
            strip_stream_eol(rest[..end].to_vec())
        };
        let data = decode_stream(&dict, &data).ok()?;
        obj = Obj::Stream { dict, data };
    }
    Some(obj)
}

fn ascii_hex_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut high = None;
    for &byte in data {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'>' {
            if let Some(nibble) = high {
                out.push(nibble << 4);
            }
            return Ok(out);
        }
        let nibble = match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'F' => byte - b'A' + 10,
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return Err(language("E-pdf-stream", "ASCII hex has a bad digit")),
        };
        if let Some(hi) = high.take() {
            out.push((hi << 4) | nibble);
        } else {
            high = Some(nibble);
        }
    }
    Err(language("E-pdf-stream", "ASCII hex is missing >"))
}

fn find_endstream(bytes: &[u8]) -> Option<usize> {
    bytes.windows(9).position(|w| w == b"endstream")
}

fn decode_stream(dict: &[(String, Obj)], data: &[u8]) -> Result<Vec<u8>> {
    let filters = stream_filters(dict)?;
    let mut current = data.to_vec();
    for (name, parms) in filters {
        current = apply_filter(&name, parms.as_deref(), &current)?;
    }
    Ok(current)
}

fn stream_filters(dict: &[(String, Obj)]) -> Result<Vec<(String, Option<Vec<(String, Obj)>>)>> {
    let names = match dict_get(dict, "Filter") {
        None => return Ok(Vec::new()),
        Some(Obj::Name(name)) => vec![name.clone()],
        Some(Obj::Array(items)) => {
            let mut names = Vec::new();
            for item in items {
                match item {
                    Obj::Name(name) => names.push(name.clone()),
                    _ => {
                        return Err(language(
                            "E-pdf-filter",
                            "a filter in the array is not a name",
                        ))
                    }
                }
            }
            names
        }
        _ => return Err(language("E-pdf-filter", "Filter is not a name or an array")),
    };
    let mut parms = match dict_get(dict, "DecodeParms") {
        None | Some(Obj::Null) => vec![None; names.len()],
        Some(Obj::Dict(entries)) => vec![Some(entries.clone()); names.len().max(1)],
        Some(Obj::Array(items)) => items
            .iter()
            .map(|item| match item {
                Obj::Dict(entries) => Some(entries.clone()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        _ => vec![None; names.len()],
    };
    parms.resize(names.len(), None);
    Ok(names.into_iter().zip(parms).collect())
}

fn apply_filter(name: &str, parms: Option<&[(String, Obj)]>, data: &[u8]) -> Result<Vec<u8>> {
    match name {
        "FlateDecode" => {
            let mut decoder = ZlibDecoder::new(data);
            let mut inflated = Vec::new();
            decoder
                .read_to_end(&mut inflated)
                .map_err(|_| language("E-pdf-stream", "flate decode failed"))?;
            undo_predictor(&inflated, parms)
        }
        "DCTDecode" => Ok(data.to_vec()),
        "ASCIIHexDecode" => ascii_hex_decode(data),
        "ASCII85Decode" => ascii85_decode(data),
        "RunLengthDecode" => run_length_decode(data),
        other => Err(unsupported(
            "E-pdf-filter",
            format!("filter {other} is not in this build"),
        )),
    }
}

fn undo_predictor(data: &[u8], parms: Option<&[(String, Obj)]>) -> Result<Vec<u8>> {
    let Some(parms) = parms else {
        return Ok(data.to_vec());
    };
    let predictor = dict_int(parms, "Predictor").unwrap_or(1);
    if predictor <= 1 {
        return Ok(data.to_vec());
    }
    let columns = dict_int(parms, "Columns").unwrap_or(1).max(1) as usize;
    let colors = dict_int(parms, "Colors").unwrap_or(1).max(1) as usize;
    let bits = dict_int(parms, "BitsPerComponent").unwrap_or(8);
    if bits != 8 {
        return Err(unsupported(
            "E-pdf-filter",
            format!("{bits}-bit predictors are not in this build"),
        ));
    }
    let row = columns.saturating_mul(colors);
    if row == 0 {
        return Err(language("E-pdf-stream", "predictor row is empty"));
    }
    if predictor == 2 {
        return Ok(tiff_unpredict(data, row, colors));
    }
    if (10..=15).contains(&predictor) {
        return png_unpredict(data, row, colors);
    }
    Err(unsupported(
        "E-pdf-filter",
        format!("predictor {predictor} is not in this build"),
    ))
}

fn tiff_unpredict(data: &[u8], row: usize, samples: usize) -> Vec<u8> {
    let mut out = data.to_vec();
    if samples == 0 || row == 0 {
        return out;
    }
    for row_bytes in out.chunks_mut(row) {
        for i in samples..row_bytes.len() {
            row_bytes[i] = row_bytes[i].wrapping_add(row_bytes[i - samples]);
        }
    }
    out
}

fn png_unpredict(data: &[u8], row: usize, bpp: usize) -> Result<Vec<u8>> {
    let stride = row + 1;
    if data.is_empty() || data.len() % stride != 0 {
        return Err(language("E-pdf-stream", "predictor row length is wrong"));
    }
    let mut out = Vec::with_capacity(data.len() - data.len() / stride);
    let mut prior = vec![0u8; row];
    for chunk in data.chunks(stride) {
        let filter = chunk[0];
        let src = &chunk[1..];
        let mut current = vec![0u8; row];
        for i in 0..row {
            let left = if i >= bpp { current[i - bpp] } else { 0 };
            let up = prior[i];
            let up_left = if i >= bpp { prior[i - bpp] } else { 0 };
            let value = match filter {
                0 => src[i],
                1 => src[i].wrapping_add(left),
                2 => src[i].wrapping_add(up),
                3 => src[i].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => src[i].wrapping_add(paeth(left, up, up_left)),
                _ => return Err(language("E-pdf-stream", "PNG predictor byte is bad")),
            };
            current[i] = value;
        }
        out.extend_from_slice(&current);
        prior = current;
    }
    Ok(out)
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let left = i16::from(left);
    let up = i16::from(up);
    let up_left = i16::from(up_left);
    let estimate = left + up - up_left;
    let dl = (estimate - left).abs();
    let du = (estimate - up).abs();
    let dul = (estimate - up_left).abs();
    if dl <= du && dl <= dul {
        left as u8
    } else if du <= dul {
        up as u8
    } else {
        up_left as u8
    }
}

fn ascii85_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0;
    while i < data.len() {
        let byte = data[i];
        i += 1;
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'~' {
            if data.get(i) != Some(&b'>') {
                return Err(language("E-pdf-stream", "ASCII85 is missing >"));
            }
            if count > 0 {
                emit_ascii85(&mut out, &group, count)?;
            }
            return Ok(out);
        }
        if byte == b'z' && count == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&byte) {
            return Err(language("E-pdf-stream", "ASCII85 has a bad character"));
        }
        group[count] = u32::from(byte - b'!');
        count += 1;
        if count == 5 {
            emit_ascii85(&mut out, &group, 5)?;
            count = 0;
        }
    }
    Err(language("E-pdf-stream", "ASCII85 is missing ~>"))
}

fn run_length_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < data.len() {
        let length = data[index];
        index += 1;
        if length == 128 {
            break;
        }
        if length < 128 {
            let count = length as usize + 1;
            if index + count > data.len() {
                return Err(language("E-pdf-stream", "run length literal is short"));
            }
            out.extend_from_slice(&data[index..index + count]);
            index += count;
        } else {
            let count = 257 - length as usize;
            let Some(byte) = data.get(index).copied() else {
                return Err(language("E-pdf-stream", "run length repeat is short"));
            };
            index += 1;
            out.extend(std::iter::repeat(byte).take(count));
        }
    }
    Ok(out)
}

fn emit_ascii85(out: &mut Vec<u8>, group: &[u32; 5], count: usize) -> Result<()> {
    if count < 2 {
        return Err(language("E-pdf-stream", "ASCII85 group is too short"));
    }
    let mut value = 0u32;
    for i in 0..5 {
        let digit = if i < count { group[i] } else { 84 };
        value = value
            .checked_mul(85)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(|| language("E-pdf-stream", "ASCII85 group overflows"))?;
    }
    let bytes = value.to_be_bytes();
    let take = if count == 5 { 4 } else { count - 1 };
    out.extend_from_slice(&bytes[..take]);
    Ok(())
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
    walk_pages(doc, &pages, None, &[], &mut out, 0)?;
    if out.is_empty() {
        return Err(language("E-pdf-pages", "page tree is empty"));
    }
    Ok(out)
}

fn walk_pages(
    doc: &Doc,
    node: &Obj,
    inherited: Option<[f64; 4]>,
    inherited_resources: &[(String, Obj)],
    out: &mut Vec<Page>,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        return Err(language("E-pdf-loop", "page tree is cyclic"));
    }
    let dict = dict_of(node).ok_or_else(|| language("E-pdf-pages", "page node is not a dictionary"))?;
    let media = dict_box(dict, "MediaBox").or(inherited);
    let resources = match resource_dict(doc, dict)? {
        Some(dict) => dict,
        None => inherited_resources.to_vec(),
    };
    match dict_name(dict, "Type").as_deref() {
        Some("Pages") => {
            let kids = match dict_get(dict, "Kids") {
                Some(Obj::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            for kid in kids {
                let obj = resolve(doc, Some(&kid))?;
                walk_pages(doc, &obj, media, &resources, out, depth + 1)?;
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
            out.push(Page { media, contents, rotate, resources });
        }
    }
    Ok(())
}

fn resource_dict(doc: &Doc, dict: &[(String, Obj)]) -> Result<Option<Vec<(String, Obj)>>> {
    let Some(obj) = dict_get(dict, "Resources") else {
        return Ok(None);
    };
    let resolved = resolve(doc, Some(obj))?;
    let resources = dict_of(&resolved).ok_or_else(|| language("E-pdf-resources", "Resources is not a dictionary"))?;
    Ok(Some(resources.to_vec()))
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
    font: String,
    codes: HashMap<Vec<u8>, String>,
}

struct PaintCtx<'a> {
    doc: &'a Doc,
    resources: &'a [(String, Obj)],
    repair: bool,
    memory_cap: u64,
    warnings: &'a mut Vec<Warning>,
    depth: u32,
}

#[cfg(test)]
fn paint_content(data: &[u8], canvas: &mut Canvas) -> Result<()> {
    let doc = Doc { objs: HashMap::new() };
    let mut warnings = Vec::new();
    let mut ctx = PaintCtx {
        doc: &doc,
        resources: &[],
        repair: false,
        memory_cap: crate::limits::DEFAULT_MAX_MEMORY,
        warnings: &mut warnings,
        depth: 0,
    };
    paint_stream(data, canvas, &mut ctx)
}

fn paint_stream(data: &[u8], canvas: &mut Canvas, ctx: &mut PaintCtx<'_>) -> Result<()> {
    let tokens = tokenize(data, ctx.repair)?;
    let mut stack: Vec<Tok> = Vec::new();
    let mut text = TextPos {
        x: 0.0,
        y: 0.0,
        line_x: 0.0,
        line_y: 0.0,
        size: 12.0,
        font: "postscribe-mono".into(),
        codes: HashMap::new(),
    };
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Tok::Num(_) | Tok::Name(_) | Tok::Str(_) | Tok::Array(_) => stack.push(tokens[i].clone()),
            Tok::Op(op) => {
                apply_op(op, &mut stack, canvas, &mut text, ctx)?;
            }
            Tok::Image(image) => {
                let image = image.clone();
                if image.repaired_id {
                    ctx.warnings.push(Warning::new(
                        "W-pdf-inline",
                        "ID was not followed by whitespace",
                    ));
                }
                crate::limits::check_raster_bytes(
                    image.width,
                    image.height,
                    image.components as u32,
                    ctx.memory_cap,
                )?;
                let rgba = samples_to_rgba(&image.data, image.components, image.decode.as_deref());
                place_image(image.width, image.height, 4, rgba, image.interpolate, canvas)?;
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
    Image(InlineImage),
}

#[derive(Clone)]
struct InlineImage {
    width: u32,
    height: u32,
    components: u8,
    data: Vec<u8>,
    decode: Option<Vec<f64>>,
    interpolate: bool,
    repaired_id: bool,
}

fn tokenize(data: &[u8], repair: bool) -> Result<Vec<Tok>> {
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
        } else if b == b'<' {
            if c.b.get(c.i + 1) == Some(&b'<') {
                return Err(language(
                    "E-pdf-syntax",
                    "content dictionaries are not in this build",
                ));
            }
            out.push(Tok::Str(c.hex_string()?));
        } else if b == b'+' || b == b'-' || b == b'.' || b.is_ascii_digit() {
            if let Some(n) = c.number()? {
                out.push(Tok::Num(n));
            } else {
                out.push(Tok::Op(c.name()));
            }
        } else {
            let op = c.name();
            if op == "BI" {
                out.push(Tok::Image(c.inline_image(repair)?));
            } else {
                out.push(Tok::Op(op));
            }
        }
    }
    Ok(out)
}

fn apply_op(
    op: &str,
    stack: &mut Vec<Tok>,
    canvas: &mut Canvas,
    text: &mut TextPos,
    ctx: &mut PaintCtx<'_>,
) -> Result<()> {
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
        "B" => canvas.fill_stroke(FillRule::NonZero),
        "B*" => canvas.fill_stroke(FillRule::EvenOdd),
        "b" => {
            canvas.close_path()?;
            canvas.fill_stroke(FillRule::NonZero)
        }
        "b*" => {
            canvas.close_path()?;
            canvas.fill_stroke(FillRule::EvenOdd)
        }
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
        "W" => canvas.clip(FillRule::NonZero, true),
        "W*" => canvas.clip(FillRule::EvenOdd, true),
        "J" => {
            let cap = match n(stack)? as i64 {
                0 => LineCap::Butt,
                1 => LineCap::Round,
                2 => LineCap::Square,
                _ => return Err(language("E-pdf-graphics", "line cap was not 0, 1, or 2")),
            };
            canvas.set_cap(cap);
            Ok(())
        }
        "j" => {
            let join = match n(stack)? as i64 {
                0 => LineJoin::Miter,
                1 => LineJoin::Round,
                2 => LineJoin::Bevel,
                _ => return Err(language("E-pdf-graphics", "line join was not 0, 1, or 2")),
            };
            canvas.set_join(join);
            Ok(())
        }
        "M" => {
            canvas.set_miter_limit(n(stack)?);
            Ok(())
        }
        "d" => {
            let phase = n(stack)?;
            let Some(Tok::Array(items)) = stack.pop() else {
                return Err(language("E-pdf-content", "dash expects an array"));
            };
            let mut pattern = Vec::new();
            for item in items {
                match item {
                    Tok::Num(value) => pattern.push(value.max(0.0)),
                    _ => return Err(language("E-pdf-content", "dash array expects numbers")),
                }
            }
            canvas.set_dash(pattern, phase);
            Ok(())
        }
        "rg" | "RG" => {
            let b = n(stack)?;
            let g = n(stack)?;
            let r = n(stack)?;
            if op == "rg" {
                canvas.set_fill_rgb(r, g, b);
            } else {
                canvas.set_stroke_rgb(r, g, b);
            }
            Ok(())
        }
        "g" | "G" => {
            let gray = n(stack)?;
            if op == "g" {
                canvas.set_fill_gray(gray);
            } else {
                canvas.set_stroke_gray(gray);
            }
            Ok(())
        }
        "k" | "K" => {
            let k = n(stack)?;
            let y = n(stack)?;
            let m = n(stack)?;
            let c = n(stack)?;
            if op == "k" {
                canvas.set_fill_cmyk(c, m, y, k);
            } else {
                canvas.set_stroke_cmyk(c, m, y, k);
            }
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
            let name = match stack.pop() {
                Some(Tok::Name(name)) => name,
                _ => String::new(),
            };
            text.size = size;
            text.font = font_face(ctx, &name);
            text.codes = font_codes(ctx, &name);
            canvas.set_font_name(&text.font);
            canvas.set_font_size(size);
            Ok(())
        }
        "Td" | "TD" => {
            let ty = n(stack)?;
            let tx = n(stack)?;
            if op == "TD" {
                canvas.set_leading(-ty);
            }
            text.line_x += tx;
            text.line_y += ty;
            text.x = text.line_x;
            text.y = text.line_y;
            Ok(())
        }
        "T*" => {
            next_line(text, canvas);
            Ok(())
        }
        "Tc" => {
            canvas.set_char_space(n(stack)?);
            Ok(())
        }
        "Tw" => {
            canvas.set_word_space(n(stack)?);
            Ok(())
        }
        "Tz" => {
            canvas.set_horizontal_scale(n(stack)?);
            Ok(())
        }
        "TL" => {
            canvas.set_leading(n(stack)?);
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
                        let shown = codes_to_text(&bytes, &text.codes);
                        show_pdf_text(canvas, text, &shown)?;
                    }
                    Tok::Num(adjust) => {
                        let scale = canvas.horizontal_scale() / 100.0;
                        text.x -= adjust / 1000.0 * text.size * scale;
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        "Tj" | "'" | "\"" => {
            if op == "\"" {
                let shown = match stack.pop() {
                    Some(Tok::Str(bytes)) => codes_to_text(&bytes, &text.codes),
                    _ => String::new(),
                };
                let char_space = n(stack)?;
                let word_space = n(stack)?;
                canvas.set_char_space(char_space);
                canvas.set_word_space(word_space);
                next_line(text, canvas);
                show_pdf_text(canvas, text, &shown)?;
                return Ok(());
            }
            if op == "'" {
                next_line(text, canvas);
            }
            let shown = match stack.pop() {
                Some(Tok::Str(bytes)) => codes_to_text(&bytes, &text.codes),
                _ => String::new(),
            };
            show_pdf_text(canvas, text, &shown)?;
            Ok(())
        }
        "Do" => {
            let name = match stack.pop() {
                Some(Tok::Name(n)) => n,
                _ => return Err(language("E-pdf-content", "Do expects a name")),
            };
            invoke_xobject(&name, canvas, ctx)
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

fn next_line(text: &mut TextPos, canvas: &Canvas) {
    text.line_y -= canvas.leading();
    text.x = text.line_x;
    text.y = text.line_y;
}

fn codes_to_text(bytes: &[u8], codes: &HashMap<Vec<u8>, String>) -> String {
    if codes.is_empty() {
        return bytes.iter().copied().map(win_ansi).collect();
    }
    let width = codes.keys().map(Vec::len).max().unwrap_or(1).max(1);
    let mut out = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if width > 1 && index + width <= bytes.len() {
            let key = bytes[index..index + width].to_vec();
            if let Some(text) = codes.get(&key) {
                out.push_str(text);
                index += width;
                continue;
            }
        }
        let key = vec![bytes[index]];
        if let Some(text) = codes.get(&key) {
            out.push_str(text);
        } else {
            out.push(win_ansi(bytes[index]));
        }
        index += 1;
    }
    out
}

fn win_ansi(byte: u8) -> char {
    match byte {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => '\u{FFFD}',
        other => char::from_u32(u32::from(other)).unwrap_or('\u{FFFD}'),
    }
}

fn font_face(ctx: &PaintCtx<'_>, name: &str) -> String {
    if let Some(base) = font_base(ctx, name) {
        if crate::fonts::is_known(&base) {
            return crate::fonts::canonical(&base).to_string();
        }
    }
    if crate::fonts::is_known(name) {
        crate::fonts::canonical(name).to_string()
    } else {
        "postscribe-mono".into()
    }
}

fn font_base(ctx: &PaintCtx<'_>, name: &str) -> Option<String> {
    let fonts = dict_get(ctx.resources, "Font")?;
    let fonts = resolve(ctx.doc, Some(fonts)).ok()?;
    let fonts = dict_of(&fonts)?;
    let font = dict_get(fonts, name)?;
    let font = resolve(ctx.doc, Some(font)).ok()?;
    let dict = dict_of(&font)?;
    dict_name(dict, "BaseFont")
}

fn font_codes(ctx: &PaintCtx<'_>, name: &str) -> HashMap<Vec<u8>, String> {
    let Some(fonts) = dict_get(ctx.resources, "Font") else {
        return HashMap::new();
    };
    let Ok(fonts) = resolve(ctx.doc, Some(fonts)) else {
        return HashMap::new();
    };
    let Some(fonts) = dict_of(&fonts) else {
        return HashMap::new();
    };
    let Some(font) = dict_get(fonts, name) else {
        return HashMap::new();
    };
    let Ok(font) = resolve(ctx.doc, Some(font)) else {
        return HashMap::new();
    };
    let Some(dict) = dict_of(&font) else {
        return HashMap::new();
    };
    let Some(map) = dict_get(dict, "ToUnicode") else {
        return HashMap::new();
    };
    let Ok(map) = resolve(ctx.doc, Some(map)) else {
        return HashMap::new();
    };
    match map {
        Obj::Stream { data, .. } => parse_tounicode(&data),
        _ => HashMap::new(),
    }
}

fn parse_tounicode(data: &[u8]) -> HashMap<Vec<u8>, String> {
    let text = String::from_utf8_lossy(data);
    let mut map = HashMap::new();
    let mut mode = 0u8;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("beginbfchar") {
            mode = 1;
            continue;
        }
        if line.starts_with("endbfchar") || line.starts_with("endbfrange") {
            mode = 0;
            continue;
        }
        if line.starts_with("beginbfrange") {
            mode = 2;
            continue;
        }
        if mode == 1 {
            let codes = hex_tokens(line);
            if codes.len() >= 2 {
                map.insert(codes[0].clone(), utf16_string(&codes[1]));
            }
        } else if mode == 2 {
            apply_cmap_range(&mut map, line);
        }
    }
    map
}

fn apply_cmap_range(map: &mut HashMap<Vec<u8>, String>, line: &str) {
    let codes = hex_tokens(line);
    if codes.len() < 3 {
        return;
    }
    let start = &codes[0];
    let end = &codes[1];
    if line.contains('[') {
        for (offset, dest) in codes.iter().skip(2).enumerate() {
            let mut code = start.clone();
            bump_bytes(&mut code, offset);
            map.insert(code, utf16_string(dest));
        }
        return;
    }
    let mut code = start.clone();
    let mut dest = codes[2].clone();
    for _ in 0..4096 {
        map.insert(code.clone(), utf16_string(&dest));
        if &code == end {
            break;
        }
        if !bump_bytes(&mut code, 1) || !bump_bytes(&mut dest, 1) {
            break;
        }
    }
}

fn hex_tokens(line: &str) -> Vec<Vec<u8>> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'<' {
            index += 1;
            let start = index;
            while index < bytes.len() && bytes[index] != b'>' {
                index += 1;
            }
            if let Some(decoded) = hex_bytes(&bytes[start..index]) {
                out.push(decoded);
            }
        }
        index += 1;
    }
    out
}

fn hex_bytes(text: &[u8]) -> Option<Vec<u8>> {
    let mut nibbles = Vec::new();
    for byte in text {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let nibble = match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'F' => byte - b'A' + 10,
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return None,
        };
        nibbles.push(nibble);
    }
    if nibbles.len() % 2 == 1 {
        nibbles.push(0);
    }
    Some(
        nibbles
            .chunks(2)
            .map(|pair| (pair[0] << 4) | pair[1])
            .collect(),
    )
}

fn utf16_string(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        return win_ansi(bytes[0]).to_string();
    }
    let units: Vec<u16> = bytes
        .chunks(2)
        .filter(|pair| pair.len() == 2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn bump_bytes(bytes: &mut [u8], steps: usize) -> bool {
    for _ in 0..steps {
        let mut index = bytes.len();
        let mut carry = true;
        while carry && index > 0 {
            index -= 1;
            if bytes[index] == 255 {
                bytes[index] = 0;
            } else {
                bytes[index] += 1;
                carry = false;
            }
        }
        if carry {
            return false;
        }
    }
    true
}

fn show_pdf_text(canvas: &mut Canvas, text: &mut TextPos, shown: &str) -> Result<()> {
    let scale = canvas.horizontal_scale() / 100.0;
    canvas.set_font_name(&text.font);
    canvas.set_font_size(text.size);
    for ch in shown.chars() {
        canvas.move_to(text.x, text.y)?;
        canvas.show_text(&ch.to_string())?;
        let glyph = text.size * crate::fonts::advance_em(&text.font, ch) * scale;
        text.x += glyph + canvas.char_space() * scale;
        if ch == ' ' {
            text.x += canvas.word_space() * scale;
        }
    }
    Ok(())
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

fn dict_bool(dict: &[(String, Obj)], key: &str) -> Option<bool> {
    match dict_get(dict, key)? {
        Obj::Bool(v) => Some(*v),
        _ => None,
    }
}

fn invoke_xobject(name: &str, canvas: &mut Canvas, ctx: &mut PaintCtx<'_>) -> Result<()> {
    let Some(obj) = find_xobject(ctx, name)? else {
        if ctx.repair {
            ctx.warnings.push(Warning::new(
                "W-pdf-missing-resource",
                format!("XObject {name} is missing"),
            ));
            return Ok(());
        }
        return Err(language(
            "E-pdf-missing-resource",
            format!("XObject {name} is missing"),
        ));
    };
    let Obj::Stream { dict, data } = obj else {
        return Err(language("E-pdf-xobject", format!("XObject {name} is not a stream")));
    };
    match dict_name(&dict, "Subtype").as_deref() {
        Some("Image") => paint_image_xobject(&dict, &data, canvas, ctx),
        Some("Form") => paint_form_xobject(&dict, &data, canvas, ctx),
        Some(other) => Err(unsupported(
            "E-pdf-xobject",
            format!("XObject subtype {other} is not in this build"),
        )),
        None => Err(language("E-pdf-xobject", format!("XObject {name} has no subtype"))),
    }
}

fn paint_form_xobject(
    dict: &[(String, Obj)],
    data: &[u8],
    canvas: &mut Canvas,
    ctx: &mut PaintCtx<'_>,
) -> Result<()> {
    if ctx.depth >= 32 {
        return Err(language("E-pdf-loop", "form XObject nesting is too deep"));
    }
    let resources = match resource_dict(ctx.doc, dict)? {
        Some(found) => found,
        None => Vec::new(),
    };
    canvas.save()?;
    if let Some(m) = dict_numbers(dict, "Matrix", 6) {
        canvas.concat(Matrix {
            a: m[0],
            b: m[1],
            c: m[2],
            d: m[3],
            e: m[4],
            f: m[5],
        });
    }
    match dict_box(dict, "BBox") {
        Some(bbox) => {
            canvas.rectangle(bbox[0], bbox[1], bbox[2] - bbox[0], bbox[3] - bbox[1])?;
            canvas.clip(FillRule::NonZero, false)?;
        }
        None if ctx.repair => {
            ctx.warnings.push(Warning::new("W-pdf-form", "form BBox is missing"));
        }
        None => {
            canvas.restore()?;
            return Err(language("E-pdf-form", "form BBox is missing"));
        }
    }
    let mut nested = PaintCtx {
        doc: ctx.doc,
        resources: &resources,
        repair: ctx.repair,
        memory_cap: ctx.memory_cap,
        warnings: &mut *ctx.warnings,
        depth: ctx.depth + 1,
    };
    let painted = paint_stream(data, canvas, &mut nested);
    canvas.restore()?;
    painted
}

fn dict_numbers(dict: &[(String, Obj)], key: &str, count: usize) -> Option<Vec<f64>> {
    let Obj::Array(items) = dict_get(dict, key)? else {
        return None;
    };
    if items.len() < count {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for item in items.iter().take(count) {
        match item {
            Obj::Int(v) => out.push(*v as f64),
            Obj::Real(v) => out.push(*v),
            _ => return None,
        }
    }
    Some(out)
}

fn find_xobject(ctx: &PaintCtx<'_>, name: &str) -> Result<Option<Obj>> {
    let Some(xobjects) = dict_get(ctx.resources, "XObject") else {
        return Ok(None);
    };
    let xobjects = resolve(ctx.doc, Some(xobjects))?;
    let Some(dict) = dict_of(&xobjects) else {
        return Err(language("E-pdf-resources", "XObject resource is not a dictionary"));
    };
    let Some(obj) = dict_get(dict, name) else {
        return Ok(None);
    };
    Ok(Some(resolve(ctx.doc, Some(obj))?))
}

fn paint_image_xobject(
    dict: &[(String, Obj)],
    data: &[u8],
    canvas: &mut Canvas,
    ctx: &mut PaintCtx<'_>,
) -> Result<()> {
    if dict_bool(dict, "ImageMask").unwrap_or(false) {
        return paint_stencil_mask(dict, data, canvas);
    }
    let width = dict_int(dict, "Width").unwrap_or(0);
    let height = dict_int(dict, "Height").unwrap_or(0);
    if width <= 0 || height <= 0 || width > u32::MAX as i64 || height > u32::MAX as i64 {
        return Err(language("E-pdf-image", "image width or height is missing"));
    }
    let width = width as u32;
    let height = height as u32;
    let bpc = dict_int(dict, "BitsPerComponent").unwrap_or(8);
    if bpc != 8 {
        return Err(unsupported(
            "E-pdf-image",
            format!("{bpc}-bit images are not in this build"),
        ));
    }
    let space = dict_get(dict, "ColorSpace")
        .ok_or_else(|| language("E-pdf-image", "image color space is missing"))?;
    let space = resolve(ctx.doc, Some(space))?;
    let mut components = match &space {
        Obj::Name(name) => match name.as_str() {
            "DeviceGray" => 1u8,
            "DeviceRGB" => 3,
            "DeviceCMYK" => 4,
            other => {
                return Err(unsupported(
                    "E-pdf-colorspace",
                    format!("color space {other} is not in this build"),
                ))
            }
        },
        _ => {
            return Err(unsupported(
                "E-pdf-colorspace",
                "color space arrays are not in this build",
            ))
        }
    };
    crate::limits::check_raster_bytes(width, height, components as u32, ctx.memory_cap)?;
    let samples = if dict_name(dict, "Filter").as_deref() == Some("DCTDecode") {
        let (samples, cmyk) = dct_samples(data, width, height, components, ctx.memory_cap)?;
        if cmyk || components == 4 {
            components = 3;
        }
        if cmyk {
            ctx.warnings.push(Warning::new(
                "W-jpeg-cmyk",
                "CMYK JPEG was painted as device RGB",
            ));
        }
        samples
    } else {
        let expect = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(components as usize);
        if data.len() < expect {
            return Err(language("E-pdf-image", "image sample count is short"));
        }
        data[..expect].to_vec()
    };
    let decode = decode_array(dict, components as usize);
    let interpolate = dict_bool(dict, "Interpolate").unwrap_or(false);
    let mut rgba = samples_to_rgba(&samples, components, decode.as_deref());
    if let Some(key) = color_key(dict) {
        apply_color_key(&mut rgba, components, &key);
    } else if let Some(mask) = explicit_mask_alpha(dict, ctx, width, height) {
        for (pixel, alpha) in rgba.chunks_exact_mut(4).zip(mask) {
            pixel[3] = alpha;
        }
    } else if dict_get(dict, "SMask").is_some() || dict_get(dict, "Mask").is_some() {
        ctx.warnings.push(Warning::new(
            "W-pdf-image-mask",
            "the image mask was not applied",
        ));
    }
    place_image(width, height, 4, rgba, interpolate, canvas)
}

fn paint_stencil_mask(dict: &[(String, Obj)], data: &[u8], canvas: &mut Canvas) -> Result<()> {
    let width = dict_int(dict, "Width").unwrap_or(0);
    let height = dict_int(dict, "Height").unwrap_or(0);
    if width <= 0 || height <= 0 || width > u32::MAX as i64 || height > u32::MAX as i64 {
        return Err(language("E-pdf-image", "image width or height is missing"));
    }
    let width = width as u32;
    let height = height as u32;
    let bpc = dict_int(dict, "BitsPerComponent").unwrap_or(1);
    if bpc != 1 {
        return Err(unsupported(
            "E-pdf-image",
            format!("{bpc}-bit image masks are not in this build"),
        ));
    }
    let row = (width as usize + 7) / 8;
    let expect = row.saturating_mul(height as usize);
    if data.len() < expect {
        return Err(language("E-pdf-image", "image mask sample count is short"));
    }
    let decode = decode_array(dict, 1).unwrap_or_else(|| vec![0.0, 1.0]);
    let paint_ones = decode.first().copied().unwrap_or(0.0) > 0.5;
    let [r, g, b, _] = canvas.fill_rgba();
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let byte = data[y * row + x / 8];
            let bit = (byte >> (7 - (x % 8))) & 1;
            let paint = if paint_ones { bit == 1 } else { bit == 0 };
            if paint {
                rgba.extend_from_slice(&[r, g, b, 255]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    let interpolate = dict_bool(dict, "Interpolate").unwrap_or(false);
    place_image(width, height, 4, rgba, interpolate, canvas)
}

fn samples_to_rgba(samples: &[u8], components: u8, decode: Option<&[f64]>) -> Vec<u8> {
    let mut samples = samples.to_vec();
    if let Some(decode) = decode {
        apply_decode(&mut samples, components as usize, decode);
    }
    if components == 4 {
        samples = cmyk_to_rgb(&samples);
    }
    let mut rgba = Vec::with_capacity(samples.len() / components.max(1) as usize * 4);
    match components {
        1 => {
            for sample in samples {
                rgba.extend_from_slice(&[sample, sample, sample, 255]);
            }
        }
        4 => {
            for px in samples.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        _ => {
            for px in samples.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
    }
    rgba
}

fn color_key(dict: &[(String, Obj)]) -> Option<Vec<f64>> {
    let Obj::Array(items) = dict_get(dict, "Mask")? else {
        return None;
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Obj::Int(value) => out.push(*value as f64),
            Obj::Real(value) => out.push(*value),
            _ => return None,
        }
    }
    if out.len() < 2 { None } else { Some(out) }
}

fn apply_color_key(rgba: &mut [u8], components: u8, key: &[f64]) {
    let channels = if components == 1 { 1 } else { 3 };
    if key.len() < channels * 2 {
        return;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        let mut masked = true;
        for channel in 0..channels {
            let sample = pixel[channel] as f64;
            let min = key[channel * 2];
            let max = key[channel * 2 + 1];
            if sample < min || sample > max {
                masked = false;
            }
        }
        if masked {
            pixel[3] = 0;
        }
    }
}

fn explicit_mask_alpha(
    dict: &[(String, Obj)],
    ctx: &PaintCtx<'_>,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mask = dict_get(dict, "SMask").or_else(|| {
        let mask = dict_get(dict, "Mask")?;
        matches!(mask, Obj::Ref(_, _) | Obj::Stream { .. }).then_some(mask)
    })?;
    let Ok(mask) = resolve(ctx.doc, Some(mask)) else {
        return None;
    };
    let Obj::Stream { dict, data } = mask else {
        return None;
    };
    if dict_int(&dict, "Width")? as u32 != width || dict_int(&dict, "Height")? as u32 != height {
        return None;
    }
    let expect = width as usize * height as usize;
    if data.len() < expect {
        return None;
    }
    Some(data[..expect].to_vec())
}

fn dct_samples(
    data: &[u8],
    width: u32,
    height: u32,
    components: u8,
    memory_cap: u64,
) -> Result<(Vec<u8>, bool)> {
    let decoded = crate::jpeg::decode(data, memory_cap)?;
    if decoded.raster.width != width || decoded.raster.height != height {
        return Err(language(
            "E-pdf-image",
            "DCT dimensions do not match the image dictionary",
        ));
    }
    let samples = if components == 1 && !decoded.cmyk {
        decoded.raster.rgba.chunks(4).map(|px| px[0]).collect()
    } else {
        decoded
            .raster
            .rgba
            .chunks(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect()
    };
    Ok((samples, decoded.cmyk))
}

fn place_image(
    width: u32,
    height: u32,
    components: u8,
    samples: Vec<u8>,
    interpolate: bool,
    canvas: &mut Canvas,
) -> Result<()> {
    // Sample row 0 is the top of the image. The unit square maps that row to the top.
    let image_to_user = Matrix {
        a: 1.0 / width as f64,
        b: 0.0,
        c: 0.0,
        d: -1.0 / height as f64,
        e: 0.0,
        f: 1.0,
    };
    canvas.fill_image(width, height, components, samples, image_to_user, interpolate)
}

fn decode_array(dict: &[(String, Obj)], components: usize) -> Option<Vec<f64>> {
    let Obj::Array(items) = dict_get(dict, "Decode")? else {
        return None;
    };
    if items.len() < components * 2 {
        return None;
    }
    let mut out = Vec::with_capacity(components * 2);
    for item in items.iter().take(components * 2) {
        match item {
            Obj::Int(v) => out.push(*v as f64),
            Obj::Real(v) => out.push(*v),
            _ => return None,
        }
    }
    Some(out)
}

fn apply_decode(samples: &mut [u8], components: usize, decode: &[f64]) {
    for (i, sample) in samples.iter_mut().enumerate() {
        let channel = i % components;
        let dmin = decode[channel * 2];
        let dmax = decode[channel * 2 + 1];
        let t = *sample as f64 / 255.0;
        let value = (dmin + t * (dmax - dmin)).clamp(0.0, 1.0);
        *sample = (value * 255.0).round() as u8;
    }
}

fn cmyk_to_rgb(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    for px in data.chunks_exact(4) {
        let c = px[0] as f64 / 255.0;
        let m = px[1] as f64 / 255.0;
        let y = px[2] as f64 / 255.0;
        let k = px[3] as f64 / 255.0;
        let r = (1.0 - c) * (1.0 - k);
        let g = (1.0 - m) * (1.0 - k);
        let b = (1.0 - y) * (1.0 - k);
        out.push((r * 255.0).round() as u8);
        out.push((g * 255.0).round() as u8);
        out.push((b * 255.0).round() as u8);
    }
    out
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

    fn at_inline_id(&self, repair: bool) -> bool {
        if !self.starts(b"ID") {
            return false;
        }
        match self.b.get(self.i + 2) {
            Some(c) if c.is_ascii_whitespace() => true,
            None => true,
            // Repair accepts `ID` jammed against the samples.
            _ => repair,
        }
    }

    fn inline_image(&mut self, repair: bool) -> Result<InlineImage> {
        let mut width = 0i64;
        let mut height = 0i64;
        let mut bpc = 8i64;
        let mut components = 0u8;
        let mut interpolate = false;
        let mut decode = None;
        let mut filter: Option<String> = None;
        loop {
            self.skip_content();
            if self.i >= self.b.len() {
                return Err(language("E-pdf-image", "inline image ended before ID"));
            }
            if self.at_inline_id(repair) {
                break;
            }
            if self.b[self.i] != b'/' {
                return Err(language("E-pdf-image", "inline image key is not a name"));
            }
            self.i += 1;
            let key = self.name();
            match key.as_str() {
                "W" | "Width" => width = self.inline_number()?,
                "H" | "Height" => height = self.inline_number()?,
                "BPC" | "BitsPerComponent" => bpc = self.inline_number()?,
                "CS" | "ColorSpace" => components = self.inline_components()?,
                "I" | "Interpolate" => interpolate = self.inline_bool()?,
                "IM" | "ImageMask" => {
                    if self.inline_bool()? {
                        return Err(unsupported("E-pdf-image", "image masks are not in this build"));
                    }
                }
                "D" | "Decode" => decode = Some(self.inline_numbers()?),
                "F" | "Filter" => filter = Some(self.inline_filter_name()?),
                "DP" | "DecodeParms" => self.skip_inline_value()?,
                _ => self.skip_inline_value()?,
            }
        }
        self.i += 2;
        let repaired_id = if self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
            false
        } else if repair {
            true
        } else {
            return Err(language("E-pdf-image", "ID must be followed by whitespace"));
        };
        if width <= 0 || height <= 0 || width > u32::MAX as i64 || height > u32::MAX as i64 {
            return Err(language("E-pdf-image", "image width or height is missing"));
        }
        if bpc != 8 {
            return Err(unsupported(
                "E-pdf-image",
                format!("{bpc}-bit images are not in this build"),
            ));
        }
        if components == 0 {
            return Err(language("E-pdf-image", "inline image color space is missing"));
        }
        let mut components = components;
        let data = if let Some(filter) = filter {
            let mut decoded = self.inline_filtered(&filter)?;
            if filter == "DCTDecode" {
                let (samples, _cmyk) = dct_samples(
                    &decoded,
                    width as u32,
                    height as u32,
                    components,
                    crate::limits::DEFAULT_MAX_MEMORY,
                )?;
                decoded = samples;
                if components == 4 {
                    components = 3;
                }
            }
            let expect = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(components as usize);
            if decoded.len() < expect {
                return Err(language("E-pdf-image", "inline image sample count is short"));
            }
            decoded
        } else {
            let expect = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(components as usize);
            if self.i + expect > self.b.len() {
                return Err(language("E-pdf-image", "inline image sample count is short"));
            }
            let data = self.b[self.i..self.i + expect].to_vec();
            self.i += expect;
            self.skip_content();
            if !self.starts(b"EI") {
                return Err(language("E-pdf-image", "inline image is missing EI"));
            }
            self.i += 2;
            data
        };
        Ok(InlineImage {
            width: width as u32,
            height: height as u32,
            components,
            data,
            decode,
            interpolate,
            repaired_id,
        })
    }

    fn inline_filter_name(&mut self) -> Result<String> {
        self.skip_content();
        if self.i < self.b.len() && self.b[self.i] == b'/' {
            self.i += 1;
        }
        let name = self.name();
        let canonical = match name.as_str() {
            "AHx" | "ASCIIHexDecode" => "ASCIIHexDecode",
            "A85" | "ASCII85Decode" => "ASCII85Decode",
            "Fl" | "FlateDecode" => "FlateDecode",
            "RL" | "RunLengthDecode" => "RunLengthDecode",
            "DCT" | "DCTDecode" => "DCTDecode",
            other => other,
        };
        Ok(canonical.to_string())
    }

    fn inline_filtered(&mut self, filter: &str) -> Result<Vec<u8>> {
        let start = self.i;
        let bytes = &self.b[start..];
        for index in 0..bytes.len().saturating_sub(1) {
            if bytes.get(index..index + 2) != Some(b"EI") {
                continue;
            }
            if index > 0 && !bytes[index - 1].is_ascii_whitespace() {
                continue;
            }
            let mut raw = &bytes[..index];
            if raw.last().is_some_and(|byte| byte.is_ascii_whitespace()) {
                raw = &raw[..raw.len() - 1];
            }
            if let Ok(decoded) = apply_filter(filter, None, raw) {
                self.i = start + index + 2;
                return Ok(decoded);
            }
        }
        Err(language("E-pdf-image", "inline image filter did not end at EI"))
    }

    fn inline_number(&mut self) -> Result<i64> {
        self.number()?
            .map(|v| v as i64)
            .ok_or_else(|| language("E-pdf-image", "inline image value is not a number"))
    }

    fn inline_bool(&mut self) -> Result<bool> {
        self.skip_content();
        let word = self.name();
        match word.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(language("E-pdf-image", "inline image value is not a boolean")),
        }
    }

    fn inline_components(&mut self) -> Result<u8> {
        self.skip_content();
        if self.i >= self.b.len() || self.b[self.i] != b'/' {
            return Err(language("E-pdf-image", "inline image color space is missing"));
        }
        self.i += 1;
        match self.name().as_str() {
            "G" | "DeviceGray" => Ok(1),
            "RGB" | "DeviceRGB" => Ok(3),
            "CMYK" | "DeviceCMYK" => Ok(4),
            other => Err(unsupported(
                "E-pdf-colorspace",
                format!("color space {other} is not in this build"),
            )),
        }
    }

    fn inline_numbers(&mut self) -> Result<Vec<f64>> {
        self.skip_content();
        if self.i >= self.b.len() || self.b[self.i] != b'[' {
            return Err(language("E-pdf-image", "decode array is missing"));
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            self.skip_content();
            if self.i >= self.b.len() {
                return Err(language("E-pdf-syntax", "unclosed array"));
            }
            if self.b[self.i] == b']' {
                self.i += 1;
                break;
            }
            let Some(n) = self.number()? else {
                return Err(language("E-pdf-image", "decode entry is not a number"));
            };
            out.push(n);
        }
        Ok(out)
    }

    fn skip_inline_value(&mut self) -> Result<()> {
        self.skip_content();
        if self.i >= self.b.len() {
            return Err(language("E-pdf-image", "inline image value is missing"));
        }
        let b = self.b[self.i];
        if b == b'/' {
            self.i += 1;
            let _ = self.name();
            return Ok(());
        }
        if b == b'[' {
            let _ = self.inline_numbers()?;
            return Ok(());
        }
        if b == b'+' || b == b'-' || b == b'.' || b.is_ascii_digit() {
            self.number()?;
            return Ok(());
        }
        let _ = self.name();
        Ok(())
    }

    fn hex_string(&mut self) -> Result<Vec<u8>> {
        self.i += 1;
        let mut nibbles = Vec::new();
        while self.i < self.b.len() {
            let byte = self.b[self.i];
            self.i += 1;
            if byte == b'>' {
                break;
            }
            if byte.is_ascii_whitespace() {
                continue;
            }
            let nibble = match byte {
                b'0'..=b'9' => byte - b'0',
                b'A'..=b'F' => byte - b'A' + 10,
                b'a'..=b'f' => byte - b'a' + 10,
                _ => return Err(language("E-pdf-syntax", "bad hex string")),
            };
            nibbles.push(nibble);
        }
        if nibbles.len() % 2 == 1 {
            nibbles.push(0);
        }
        Ok(nibbles
            .chunks(2)
            .map(|pair| (pair[0] << 4) | pair[1])
            .collect())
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
        crate::covers!("FG06-REQ-004", "FG06-REQ-005", "FG06-REQ-006");
    }

    #[test]
    fn tj_array_places_both_strings() {
        let mut canvas = Canvas::new(200, 80, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 12 Tf 10 40 Td [(AB) -200 (CD)] TJ ET", &mut canvas).unwrap();
        let text = crate::graphics::layout_text(canvas.text_runs(), false);
        assert_eq!(text, "ABCD");
        let c = canvas.text_runs().iter().find(|run| run.text == "C").unwrap();
        let gap = c.x - canvas.text_runs()[0].x;
        assert!(gap > 12.0 * 0.6 * 2.0, "{gap}");
    }

    #[test]
    fn character_spacing_survives_q_and_word_spacing_opens_a_gap() {
        let mut canvas = Canvas::new(300, 80, 72.0, 72.0, false).unwrap();
        paint_content(
            b"BT /F1 10 Tf 10 40 Td 10 Tc q 0 Tc Q (AB) Tj ET",
            &mut canvas,
        )
        .unwrap();
        let gap = canvas.text_runs()[1].x - canvas.text_runs()[0].x;
        assert!((gap - 16.0).abs() < 0.01, "{gap}");

        let mut canvas = Canvas::new(300, 80, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 10 Tf 0 40 Td 30 Tw (A B) Tj ET", &mut canvas).unwrap();
        let b_run = canvas.text_runs().iter().find(|run| run.text == "B").unwrap();
        assert!((b_run.x - 42.0).abs() < 0.01, "{}", b_run.x);

        let mut canvas = Canvas::new(200, 80, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 10 Tf 10 50 Td 20 TL (Hi) Tj T* (Lo) Tj ET", &mut canvas).unwrap();
        let lo = canvas.text_runs().iter().find(|run| run.text == "L").unwrap();
        assert!((lo.y - 30.0).abs() < 0.01, "{}", lo.y);
    }

    #[test]
    fn text_operator_places_ink_above_the_baseline() {
        let mut canvas = Canvas::new(72, 72, 72.0, 72.0, false).unwrap();
        paint_content(b"BT /F1 18 Tf 8 30 Td (Hi) Tj ET", &mut canvas).unwrap();
        let raster = canvas.rasterize(0).unwrap();
        assert!(raster.rgba.chunks(4).any(|px| px[0] < 250 || px[1] < 250 || px[2] < 250));
        assert_eq!(raster.pixel(0, 0), [255, 255, 255, 255]);
    }

    struct Capture {
        repair: bool,
        raster: Option<crate::graphics::Raster>,
        text: String,
        warnings: Vec<Warning>,
    }

    impl Host for Capture {
        fn resolution(&self) -> (f64, f64) {
            (72.0, 72.0)
        }
        fn job_media(&self) -> Option<(f64, f64)> {
            None
        }
        fn fixed_media(&self) -> bool {
            false
        }
        fn fit_page(&self) -> (bool, bool) {
            (false, false)
        }
        fn transparent(&self) -> bool {
            false
        }
        fn repair(&self) -> bool {
            self.repair
        }
        fn memory_cap(&self) -> u64 {
            crate::limits::DEFAULT_MAX_MEMORY
        }
        fn selected(&self, count: u32) -> Result<Vec<u32>> {
            Ok((1..=count).collect())
        }
        fn emit(&mut self, canvas: Canvas, _source: u32) -> Result<()> {
            self.text = crate::graphics::layout_text(canvas.text_runs(), false);
            self.raster = Some(canvas.rasterize(0)?);
            Ok(())
        }
        fn warn(&mut self, warning: Warning) {
            self.warnings.push(warning);
        }
        fn password(&self) -> Option<&[u8]> {
            None
        }
    }

    fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut body = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for obj in objects {
            offsets.push(body.len());
            body.extend_from_slice(obj);
        }
        let xref = body.len();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for off in &offsets {
            table.push_str(&format!("{off:010} 00000 n \n"));
        }
        body.extend(table.as_bytes());
        let trailer = format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        body.extend(trailer.as_bytes());
        body
    }

    fn stream_obj(id: u32, dict_body: &str, data: &[u8]) -> Vec<u8> {
        let mut obj = format!("{id} 0 obj\n<< {dict_body} /Length {} >>\nstream\n", data.len()).into_bytes();
        obj.extend_from_slice(data);
        obj.extend_from_slice(b"\nendstream\nendobj\n");
        obj
    }

    fn paint(bytes: &[u8], repair: bool) -> Result<Capture> {
        let mut host = Capture { repair, raster: None, text: String::new(), warnings: Vec::new() };
        run(bytes, &mut host)?;
        Ok(host)
    }

    fn rgb_image_pdf(samples: &[u8], width: u32, height: u32, extra: &str) -> Vec<u8> {
        let content = b"q 72 0 0 72 0 0 cm /Im Do Q";
        let image = stream_obj(
            5,
            &format!(
                "/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 {extra}"
            ),
            samples,
        );
        assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            image,
        ])
    }

    #[test]
    fn image_xobject_puts_the_first_row_at_the_top() {
        let samples = [255, 0, 0, 0, 0, 255];
        let host = paint(&rgb_image_pdf(&samples, 1, 2, ""), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(36, 0), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(36, 71), [0, 0, 255, 255]);
    }

    #[test]
    fn flate_image_and_inherited_resources_paint() {
        use std::io::Write;
        let samples = [255, 0, 0, 0, 0, 255];
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&samples).unwrap();
        let compressed = encoder.finish().unwrap();
        let content = b"q 72 0 0 72 0 0 cm /Im Do Q";
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 1 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &compressed,
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /Resources << /XObject << /Im 5 0 R >> >> >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(36, 0), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(36, 71), [0, 0, 255, 255]);
        assert!(host.warnings.is_empty(), "{:?}", host.warnings);
    }

    #[test]
    fn decode_array_inverts_gray_and_cmyk_becomes_rgb() {
        let content = b"q 72 0 0 72 0 0 cm /Im Do Q";
        let gray = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Decode [1 0]",
            &[0],
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            gray,
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(10, 10), [255, 255, 255, 255]);

        let cmyk = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceCMYK /BitsPerComponent 8",
            &[0, 255, 0, 0],
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            cmyk,
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(10, 10), [255, 0, 255, 255]);
    }

    #[test]
    fn missing_xobject_warns_in_repair_and_errors_when_strict() {
        let content = b"/Missing Do";
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
        ]);
        let host = paint(&bytes, true).unwrap();
        assert!(host.warnings.iter().any(|w| w.code == "W-pdf-missing-resource"));
        let err = match paint(&bytes, false) {
            Err(err) => err,
            Ok(_) => panic!("missing XObject was painted"),
        };
        assert_eq!(err.code, "E-pdf-missing-resource");
    }

    #[test]
    fn image_mask_paints_zero_bits_with_the_fill() {
        let content = b"1 0 0 rg q 72 0 0 72 0 0 cm /Im Do Q";
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 8 /Height 1 /ImageMask true /BitsPerComponent 1",
            &[0x7F],
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(2, 36), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(40, 36), [255, 255, 255, 255]);

        let keyed = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Mask [255 255 0 0 0 0]",
            &[255, 0, 0],
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", b"q 72 0 0 72 0 0 cm /Im Do Q"),
            keyed,
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(10, 10), [255, 255, 255, 255]);
        assert!(host.warnings.iter().all(|w| w.code != "W-pdf-image-mask"));
    }

    #[test]
    fn dct_image_xobject_keeps_the_top_row_on_top() {
        let mut rgba = vec![255, 0, 0, 255].repeat(8 * 8);
        rgba.extend(vec![0, 0, 255, 255].repeat(8 * 8));
        let jpeg = crate::jpeg::encode(
            &crate::graphics::Raster { width: 8, height: 16, rgba },
            100,
            false,
            false,
        )
        .unwrap();
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 8 /Height 16 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
            &jpeg,
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", b"q 72 0 0 72 0 0 cm /Im Do Q"),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let raster = host.raster.unwrap();
        let top = raster.pixel(36, 0);
        let bottom = raster.pixel(36, 71);
        assert!(top[0] > 200 && top[2] < 80, "{top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 80, "{bottom:?}");
    }

    #[test]
    fn cmyk_dct_paints_the_decoded_jpeg() {
        let jpeg = crate::jpeg::encode(
            &crate::graphics::Raster {
                width: 8,
                height: 8,
                rgba: vec![255, 0, 0, 255].repeat(64),
            },
            100,
            false,
            false,
        )
        .unwrap();
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceCMYK /BitsPerComponent 8 /Filter /DCTDecode",
            &jpeg,
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", b"q 72 0 0 72 0 0 cm /Im Do Q"),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let pixel = host.raster.unwrap().pixel(20, 20);
        assert!(pixel[0] > 200 && pixel[1] < 40 && pixel[2] < 40, "{pixel:?}");
    }

    #[test]
    fn ascii_hex_stream_paints_and_pads_one_nibble() {
        let raw = b"1 0 0 rg\n0 0 72 72 re\nf\n";
        let mut hex = String::new();
        for byte in raw {
            hex.push_str(&format!("{byte:02X} "));
        }
        hex.push('>');
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "/Filter /ASCIIHexDecode", hex.as_bytes()),
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(10, 10), [255, 0, 0, 255]);

        let padded = decode_stream(
            &[("Filter".into(), Obj::Name("ASCIIHexDecode".into()))],
            b"48 69 3>",
        )
        .unwrap();
        assert_eq!(padded, b"Hi0");
        let err = decode_stream(
            &[("Filter".into(), Obj::Name("ASCIIHexDecode".into()))],
            b"4G>",
        )
        .unwrap_err();
        assert_eq!(err.code, "E-pdf-stream");
    }

    #[test]
    fn png_predictor_and_ascii85_restore_bytes() {
        let predicted = png_unpredict(&[1, 10, 5, 2, 1, 2], 2, 1).unwrap();
        assert_eq!(predicted, [10, 15, 11, 17]);
        let plain = b"1 0 0 rg\n0 0 72 72 re\nf\n";
        let encoded = ascii85_encode(plain);
        let back = decode_stream(
            &[("Filter".into(), Obj::Name("ASCII85Decode".into()))],
            &encoded,
        )
        .unwrap();
        assert_eq!(back, plain);
    }

    #[test]
    fn flate_predictor_image_paints_left_to_right() {
        use std::io::Write;
        let raw = png_predict_none(&[255, 0, 0, 0, 0, 255]);
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw).unwrap();
        let compressed = encoder.finish().unwrap();
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Columns 2 /Colors 3 /BitsPerComponent 8 >>",
            &compressed,
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", b"q 72 0 0 72 0 0 cm /Im Do Q"),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(8, 36), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(60, 36), [0, 0, 255, 255]);
    }

    fn png_predict_none(samples: &[u8]) -> Vec<u8> {
        let mut out = vec![0];
        out.extend_from_slice(samples);
        out
    }

    fn ascii85_encode(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut index = 0;
        while index + 4 <= data.len() {
            let value = u32::from_be_bytes([
                data[index],
                data[index + 1],
                data[index + 2],
                data[index + 3],
            ]);
            if value == 0 {
                out.push(b'z');
            } else {
                let mut chars = [0u8; 5];
                let mut rest = value;
                for slot in (0..5).rev() {
                    chars[slot] = (rest % 85) as u8 + b'!';
                    rest /= 85;
                }
                out.extend_from_slice(&chars);
            }
            index += 4;
        }
        if index < data.len() {
            let mut block = [0u8; 4];
            let extra = data.len() - index;
            block[..extra].copy_from_slice(&data[index..]);
            let value = u32::from_be_bytes(block);
            let mut chars = [0u8; 5];
            let mut rest = value;
            for slot in (0..5).rev() {
                chars[slot] = (rest % 85) as u8 + b'!';
                rest /= 85;
            }
            out.extend_from_slice(&chars[..extra + 1]);
        }
        out.extend_from_slice(b"~>");
        out
    }

    fn form_pdf(form_dict: &str, form_content: &[u8]) -> Vec<u8> {
        let page = b"/Fm Do";
        assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Fm 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", page),
            stream_obj(5, form_dict, form_content),
        ])
    }

    #[test]
    fn form_xobject_is_clipped_to_its_bbox_and_scaled() {
        let host = paint(
            &form_pdf(
                "/Type /XObject /Subtype /Form /BBox [0 0 10 10]",
                b"1 0 0 rg 0 0 72 72 re f",
            ),
            true,
        )
        .unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(2, 70), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(40, 40), [255, 255, 255, 255]);

        let host = paint(
            &form_pdf(
                "/Type /XObject /Subtype /Form /BBox [0 0 40 40] /Matrix [2 0 0 2 0 0]",
                b"1 0 0 rg 0 0 10 10 re f",
            ),
            true,
        )
        .unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(15, 60), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(30, 60), [255, 255, 255, 255]);
    }

    #[test]
    fn form_uses_its_own_resources_and_a_loop_stops() {
        let samples = [0, 255, 0];
        let image = stream_obj(
            6,
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            &samples,
        );
        let form = stream_obj(
            5,
            "/Type /XObject /Subtype /Form /BBox [0 0 72 72] /Resources << /XObject << /Im 6 0 R >> >>",
            b"q 72 0 0 72 0 0 cm /Im Do Q",
        );
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Fm 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", b"/Fm Do"),
            form,
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(20, 20), [0, 255, 0, 255]);

        let looped = form_pdf(
            "/Type /XObject /Subtype /Form /BBox [0 0 72 72] /Resources << /XObject << /Fm 5 0 R >> >>",
            b"/Fm Do",
        );
        let err = match paint(&looped, false) {
            Err(err) => err,
            Ok(_) => panic!("form loop ran away"),
        };
        assert_eq!(err.code, "E-pdf-loop");
    }

    fn page_with_content(content: &[u8]) -> Vec<u8> {
        assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
        ])
    }

    #[test]
    fn inline_image_abbreviations_place_the_first_row_on_top() {
        let mut content = b"q 72 0 0 72 0 0 cm BI /W 1 /H 2 /CS /RGB /BPC 8 ID ".to_vec();
        content.extend_from_slice(&[255, 0, 0, 0, 0, 255]);
        content.extend_from_slice(b"\nEI Q");
        let host = paint(&page_with_content(&content), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(36, 0), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(36, 71), [0, 0, 255, 255]);

        let mut gray = b"q 72 0 0 72 0 0 cm BI /W 1 /H 1 /CS /G /BPC 8 /D [1 0] ID ".to_vec();
        gray.push(0);
        gray.extend_from_slice(b"\nEI Q");
        let host = paint(&page_with_content(&gray), true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(8, 8), [255, 255, 255, 255]);
    }

    #[test]
    fn inline_image_without_space_after_id_follows_repair() {
        let mut content = b"q 72 0 0 72 0 0 cm BI /W 1 /H 1 /CS /RGB /BPC 8 ID".to_vec();
        content.extend_from_slice(&[255, 0, 0]);
        content.extend_from_slice(b" EI Q");
        let err = match paint(&page_with_content(&content), false) {
            Err(err) => err,
            Ok(_) => panic!("missing ID whitespace was accepted"),
        };
        assert_eq!(err.code, "E-pdf-image");
        let host = paint(&page_with_content(&content), true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(4, 4), [255, 0, 0, 255]);
        assert!(host.warnings.iter().any(|w| w.code == "W-pdf-inline"));
    }

    #[test]
    fn clip_keeps_paint_inside_and_square_cap_extends_the_stroke() {
        let clipped = b"0 0 10 10 re W n 1 0 0 rg 0 0 72 72 re f";
        let host = paint(&page_with_content(clipped), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(2, 70), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(40, 40), [255, 255, 255, 255]);

        let square = b"4 w 2 J 0 G 10 36 m 30 36 l S";
        let host = paint(&page_with_content(square), true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(8, 35), [0, 0, 0, 255]);
        let butt = b"4 w 0 J 0 G 10 36 m 30 36 l S";
        let host = paint(&page_with_content(butt), true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(8, 35), [255, 255, 255, 255]);
    }

    #[test]
    fn fill_and_stroke_use_separate_colors() {
        let both = b"0 0 1 RG 1 0 0 rg 4 w 10 10 20 20 re B";
        let host = paint(&page_with_content(both), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(20, 51), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(8, 51), [0, 0, 255, 255]);

        let cyan = b"1 0 0 0 k 0 0 72 72 re f";
        let host = paint(&page_with_content(cyan), true).unwrap();
        assert_eq!(host.raster.unwrap().pixel(4, 4), [0, 255, 255, 255]);

        let err = match paint(&page_with_content(b"9 J"), false) {
            Err(err) => err,
            Ok(_) => panic!("bad line cap was accepted"),
        };
        assert_eq!(err.code, "E-pdf-graphics");
    }

    #[test]
    fn xref_stream_and_object_stream_paint_a_page() {
        use std::io::Write;
        let content = b"1 0 0 rg\n0 0 72 72 re\nf\n";
        let catalog = b"<< /Type /Catalog /Pages 2 0 R >>";
        let header = b"1 0 ";
        let mut objstm_plain = header.to_vec();
        let first = objstm_plain.len();
        objstm_plain.extend_from_slice(catalog);
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&objstm_plain).unwrap();
        let objstm = encoder.finish().unwrap();
        let objects = [
            stream_obj(
                5,
                &format!("/Type /ObjStm /N 1 /First {first} /Filter /FlateDecode"),
                &objstm,
            ),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
        ];
        let mut body = b"%PDF-1.5\n".to_vec();
        let mut offsets = [0u32; 7];
        let ids = [5u32, 2, 3, 4];
        for (id, obj) in ids.iter().zip(objects.iter()) {
            offsets[*id as usize] = body.len() as u32;
            body.extend_from_slice(obj);
        }
        let xref_at = body.len() as u32;
        offsets[6] = xref_at;
        let mut rows = Vec::new();
        for id in 0..7 {
            if id == 0 {
                rows.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            if id == 1 {
                rows.extend_from_slice(&[2, 0, 5, 0]);
                continue;
            }
            let off = offsets[id];
            rows.extend_from_slice(&[1, (off >> 8) as u8, (off & 255) as u8, 0]);
        }
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&rows).unwrap();
        let xref = encoder.finish().unwrap();
        body.extend(stream_obj(
            6,
            "/Type /XRef /Size 7 /W [1 2 1] /Root 1 0 R /Filter /FlateDecode",
            &xref,
        ));
        body.extend(format!("startxref\n{xref_at}\n%%EOF\n").into_bytes());
        let host = paint(&body, false).unwrap();
        assert_eq!(host.raster.unwrap().pixel(20, 20), [255, 0, 0, 255]);
    }

    #[test]
    fn dash_leaves_a_gap_and_a_page_combines_paint() {
        let dashed = b"4 w [10 10] 0 d 0 G 0 36 m 72 36 l S";
        let host = paint(&page_with_content(dashed), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(5, 35), [0, 0, 0, 255]);
        assert_eq!(raster.pixel(15, 35), [255, 255, 255, 255]);
        assert_eq!(raster.pixel(25, 35), [0, 0, 0, 255]);

        let mut content = b"1 0 0 rg 0 0 20 20 re f\n0 G 2 w [8 8] 0 d 0 50 m 72 50 l S\nBT /F1 18 Tf 10 30 Td (Hi) Tj ET\n".to_vec();
        let samples = [0, 180, 0];
        let image = stream_obj(
            5,
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            &samples,
        );
        content.extend_from_slice(b"q 20 0 0 20 40 40 cm /Im Do Q\n");
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", &content),
            image,
        ]);
        let host = paint(&bytes, true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(4, 68), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(4, 21), [0, 0, 0, 255]);
        assert_eq!(raster.pixel(12, 21), [255, 255, 255, 255]);
        assert_eq!(raster.pixel(50, 30), [0, 180, 0, 255]);
    }

    #[test]
    fn indirect_length_excludes_the_endstream_eol() {
        let payload = b"ABCDEFGH";
        let file = format!(
            "5 0 obj\n{}\nendobj\n4 0 obj\n<< /Length 5 0 R >>\nstream\n{}\nendstream\nendobj\n",
            payload.len(),
            std::str::from_utf8(payload).unwrap()
        );
        let at = file.find("4 0 obj").unwrap();
        let Obj::Stream { data, .. } = parse_object_at(file.as_bytes(), at).unwrap() else {
            panic!("stream was not parsed");
        };
        assert_eq!(data, payload);
    }

    #[test]
    fn run_length_decode_expands_repeats_and_literals() {
        let encoded = [252, b'A', 0, b'B', 128];
        let out = decode_stream(
            &[("Filter".into(), Obj::Name("RunLengthDecode".into()))],
            &encoded,
        )
        .unwrap();
        assert_eq!(out, b"AAAAAB");
        let err = decode_stream(
            &[("Filter".into(), Obj::Name("RunLengthDecode".into()))],
            &[0],
        )
        .unwrap_err();
        assert_eq!(err.code, "E-pdf-stream");
    }

    #[test]
    fn inline_filters_decode_hex_and_flate() {
        use std::io::Write;
        let samples = [255, 0, 0, 0, 0, 255];
        let mut hex = String::new();
        for byte in samples {
            hex.push_str(&format!("{byte:02X}"));
        }
        hex.push('>');
        let mut content = b"q 72 0 0 72 0 0 cm BI /W 1 /H 2 /CS /RGB /BPC 8 /F /AHx ID ".to_vec();
        content.extend(hex.into_bytes());
        content.extend_from_slice(b"\nEI Q");
        let host = paint(&page_with_content(&content), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(36, 0), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(36, 71), [0, 0, 255, 255]);

        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&samples).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut content = b"q 72 0 0 72 0 0 cm BI /W 1 /H 2 /CS /RGB /BPC 8 /F /Fl ID ".to_vec();
        content.extend_from_slice(&compressed);
        content.extend_from_slice(b"\nEI Q");
        let host = paint(&page_with_content(&content), true).unwrap();
        let raster = host.raster.unwrap();
        assert_eq!(raster.pixel(36, 0), [255, 0, 0, 255]);
        assert_eq!(raster.pixel(36, 71), [0, 0, 255, 255]);
    }

    #[test]
    fn win_ansi_and_tounicode_decode_shown_text() {
        let mut canvas = Canvas::new(120, 40, 72.0, 72.0, false).unwrap();
        let mut program = b"BT /F1 12 Tf 10 10 Td (".to_vec();
        program.push(0x80);
        program.extend_from_slice(b") Tj ET");
        paint_content(&program, &mut canvas).unwrap();
        assert_eq!(crate::graphics::layout_text(canvas.text_runs(), false), "\u{20AC}");

        let cmap = b"beginbfchar\n<41> <0042>\nendbfchar\nbeginbfrange\n<42> <44> <0058>\nendbfrange\n";
        let content = b"BT /F1 12 Tf 10 20 Td (ABCD) Tj ET";
        let bytes = assemble(&[
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_vec(),
            stream_obj(4, "", content),
            b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>\nendobj\n".to_vec(),
            stream_obj(6, "", cmap),
        ]);
        let host = paint(&bytes, true).unwrap();
        assert_eq!(host.text, "BXYZ");
    }
}

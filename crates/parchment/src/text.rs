//! Plain text becomes pages. Angle brackets are glyphs, not tags.

use crate::error::Result;
use crate::graphics::Canvas;
use crate::warning::Warning;

pub trait Host {
    fn media(&self) -> (f64, f64);
    fn resolution(&self) -> (f64, f64);
    fn margin(&self) -> f64;
    fn size(&self) -> f64;
    fn wrap(&self) -> bool;
    fn transparent(&self) -> bool;
    fn memory_cap(&self) -> u64;
    fn should_paint(&self, source_page: u32) -> bool;
    fn emit(&mut self, canvas: Canvas, source: u32) -> Result<()>;
    fn warn(&mut self, warning: Warning);
}

pub fn run(bytes: &[u8], host: &mut dyn Host) -> Result<()> {
    let text = String::from_utf8_lossy(bytes);
    let (mw, mh) = host.media();
    let (dpi_x, dpi_y) = host.resolution();
    let margin = host.margin();
    let size = host.size().max(1.0);
    let leading = size * 1.2;
    let usable_h = (mh - margin * 2.0).max(leading);
    let lines_per_page = (usable_h / leading).floor().max(1.0) as usize;
    let usable_w = (mw - margin * 2.0).max(size);
    let cols = if host.wrap() {
        (usable_w / (size * 0.6)).floor().max(1.0) as usize
    } else {
        usize::MAX
    };
    let mut logical: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        if raw.contains('\u{000c}') {
            for (i, part) in raw.split('\u{000c}').enumerate() {
                if i > 0 {
                    logical.push("\u{000c}".into());
                }
                push_wrapped(&mut logical, part, cols);
            }
        } else {
            push_wrapped(&mut logical, raw, cols);
        }
    }
    if logical.is_empty() {
        logical.push(String::new());
    }
    let mut page_lines: Vec<Vec<String>> = vec![Vec::new()];
    for line in logical {
        if line == "\u{000c}" || page_lines.last().map(|p| p.len()).unwrap_or(0) >= lines_per_page {
            page_lines.push(Vec::new());
            if line == "\u{000c}" {
                continue;
            }
        }
        page_lines.last_mut().unwrap().push(line);
    }
    let wpx = crate::geometry::points_to_pixels(mw, dpi_x)?;
    let hpx = crate::geometry::points_to_pixels(mh, dpi_y)?;
    for (idx, lines) in page_lines.iter().enumerate() {
        let source = (idx + 1) as u32;
        if !host.should_paint(source) {
            continue;
        }
        crate::limits::check_raster_bytes(wpx, hpx, 4, host.memory_cap())?;
        let mut canvas = Canvas::new(wpx, hpx, dpi_x, dpi_y, host.transparent())?;
        canvas.set_fill_gray(0.0);
        canvas.set_font_size(size);
        let mut y = mh - margin - size;
        for line in lines {
            if y < margin {
                break;
            }
            canvas.move_to(margin, y)?;
            canvas.show_text(line)?;
            y -= leading;
        }
        host.emit(canvas, source)?;
    }
    let _ = host;
    Ok(())
}

fn push_wrapped(out: &mut Vec<String>, line: &str, cols: usize) {
    if line.is_empty() {
        out.push(String::new());
        return;
    }
    if cols == usize::MAX || line.chars().count() <= cols {
        out.push(line.to_string());
        return;
    }
    let chars: Vec<char> = line.chars().collect();
    for chunk in chars.chunks(cols) {
        out.push(chunk.iter().collect());
    }
}

pub fn warn_unused(host: &mut dyn Host) {
    host.warn(Warning::new("W-text", "unused"));
}

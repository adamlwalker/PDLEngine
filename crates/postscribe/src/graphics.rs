//! FG-11 graphics model. Paths are filled at pixel centers in y-up device space.
//! The buffer origin is the top-left pixel.

use std::sync::Arc;

use crate::color::{blend_channel, device_to_rgba, BlendMode, ColorSpace, Rgba};
use crate::error::{language, limit, Result};
use crate::limits::PATH_ELEMENTS;
use crate::matrix::Matrix;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone)]
enum Item {
    Move(Point),
    Line(Point),
    Cubic(Point, Point, Point),
    Close,
}

#[derive(Debug, Clone, Default)]
pub struct Path {
    items: Vec<Item>,
}

impl Path {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    fn push(&mut self, item: Item) -> Result<()> {
        if self.items.len() >= PATH_ELEMENTS {
            return Err(limit("E-path-elements", "path element limit"));
        }
        self.items.push(item);
        Ok(())
    }

    pub fn move_to(&mut self, x: f64, y: f64) -> Result<()> {
        self.push(Item::Move(Point { x, y }))
    }

    pub fn line_to(&mut self, x: f64, y: f64) -> Result<()> {
        if self.items.is_empty() {
            self.move_to(x, y)?;
        }
        self.push(Item::Line(Point { x, y }))
    }

    pub fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) -> Result<()> {
        if self.items.is_empty() {
            self.move_to(x1, y1)?;
        }
        self.push(Item::Cubic(
            Point { x: x1, y: y1 },
            Point { x: x2, y: y2 },
            Point { x: x3, y: y3 },
        ))
    }

    pub fn close(&mut self) -> Result<()> {
        self.push(Item::Close)
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) -> Result<()> {
        self.move_to(x, y)?;
        self.line_to(x + w, y)?;
        self.line_to(x + w, y + h)?;
        self.line_to(x, y + h)?;
        self.close()
    }

    fn current(&self) -> Option<Point> {
        for item in self.items.iter().rev() {
            match *item {
                Item::Move(p) | Item::Line(p) | Item::Cubic(_, _, p) => return Some(p),
                Item::Close => {}
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    pts: Vec<Point>,
    closed: bool,
}

#[derive(Debug, Clone)]
struct Clip {
    shapes: Vec<(Vec<Subpath>, FillRule)>,
}

impl Clip {
    fn page(width: u32, height: u32) -> Self {
        let mut path = Path::default();
        path.rect(0.0, 0.0, width as f64, height as f64).ok();
        Self {
            shapes: vec![(flatten(&path, 0.25), FillRule::NonZero)],
        }
    }

    fn allows(&self, x: f64, y: f64) -> bool {
        self.shapes.iter().all(|(subs, rule)| inside(subs, x, y, *rule))
    }
}

#[derive(Debug, Clone)]
struct Paint {
    path: Path,
    ctm: Matrix,
    clip: Arc<Clip>,
    rule: FillRule,
    color: Rgba,
    blend: BlendMode,
    alpha: f64,
    glyphs: bool,
}

#[derive(Debug, Clone)]
struct ImagePaint {
    width: u32,
    height: u32,
    components: u8,
    data: Vec<u8>,
    image_to_user: Matrix,
    ctm: Matrix,
    clip: Arc<Clip>,
    interpolate: bool,
    alpha: f64,
}

#[derive(Debug, Clone)]
enum Op {
    Paint(Paint),
    Image(ImagePaint),
}

#[derive(Debug, Clone)]
struct GState {
    ctm: Matrix,
    path: Path,
    clip: Arc<Clip>,
    fill: [f64; 4],
    fill_n: usize,
    fill_cs: ColorSpace,
    stroke: [f64; 4],
    stroke_n: usize,
    stroke_cs: ColorSpace,
    line_width: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    dash: Vec<f64>,
    dash_phase: f64,
    flatness: f64,
    alpha: f64,
    blend: BlendMode,
    overprint_fill: bool,
    overprint_stroke: bool,
    font_size: f64,
    font_name: String,
    char_space: f64,
    word_space: f64,
    leading: f64,
    horiz_scale: f64,
}

pub struct Canvas {
    pub width: u32,
    pub height: u32,
    #[allow(dead_code)]
    dpi_x: f64,
    #[allow(dead_code)]
    dpi_y: f64,
    gs: GState,
    stack: Vec<GState>,
    ops: Vec<Op>,
    suppress: bool,
    transparent: bool,
    pub marked: bool,
    used_transparency: bool,
    text_runs: Vec<TextRun>,
    glyph_paint: bool,
}

/// Order text events for the text sink.
/// Reading order groups baselines within half a font size, top to bottom, then left to right.
pub fn layout_text(runs: &[TextRun], raw: bool) -> String {
    if raw {
        return runs.iter().map(|run| run.text.as_str()).collect();
    }
    let mut order: Vec<usize> = (0..runs.len()).collect();
    order.sort_by(|&a, &b| {
        runs[b].y
            .partial_cmp(&runs[a].y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| runs[a].x.partial_cmp(&runs[b].x).unwrap_or(std::cmp::Ordering::Equal))
    });
    let mut lines: Vec<Vec<usize>> = Vec::new();
    for index in order {
        let run = &runs[index];
        let same_line = lines.last().is_some_and(|line: &Vec<usize>| {
            let anchor = &runs[line[0]];
            (anchor.y - run.y).abs() <= anchor.size.min(run.size) * 0.5
        });
        if same_line {
            lines.last_mut().unwrap().push(index);
        } else {
            lines.push(vec![index]);
        }
    }
    lines
        .into_iter()
        .map(|mut line| {
            line.sort_by(|&a, &b| runs[a].x.partial_cmp(&runs[b].x).unwrap_or(std::cmp::Ordering::Equal));
            line.into_iter().map(|index| runs[index].text.as_str()).collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One text painting event, in user space. `y` is the baseline.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRun {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub size: f64,
}

#[derive(Debug, Clone)]
pub enum PathSeg {
    Move(f64, f64),
    Line(f64, f64),
    Curve(f64, f64, f64, f64, f64, f64),
    Close,
}

#[derive(Debug, Clone)]
pub struct RecordedFill {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub segments: Vec<PathSeg>,
}

#[derive(Debug, Clone)]
pub struct RecordedImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone)]
pub struct PageRecording {
    pub width_pt: f64,
    pub height_pt: f64,
    pub fills: Vec<RecordedFill>,
    pub images: Vec<RecordedImage>,
    pub text: Vec<TextRun>,
}

impl PageRecording {
    pub fn is_empty(&self) -> bool {
        self.fills.is_empty() && self.images.is_empty() && self.text.is_empty()
    }
}

impl Canvas {
    pub fn new(width: u32, height: u32, dpi_x: f64, dpi_y: f64, transparent: bool) -> Result<Self> {
        let bytes = (width as u64)
            .checked_mul(height as u64)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| limit("E-image-size", "pixel count overflow"))?;
        if bytes > crate::limits::DEFAULT_MAX_MEMORY {
            return Err(limit("E-image-size", "page exceeds the memory cap"));
        }
        let clip = Arc::new(Clip::page(width, height));
        Ok(Self {
            width,
            height,
            dpi_x,
            dpi_y,
            gs: GState {
                ctm: Matrix::scale(dpi_x / 72.0, dpi_y / 72.0),
                path: Path::default(),
                clip,
                fill: [0.0, 0.0, 0.0, 0.0],
                fill_n: 1,
                fill_cs: ColorSpace::DeviceGray,
                stroke: [0.0, 0.0, 0.0, 0.0],
                stroke_n: 1,
                stroke_cs: ColorSpace::DeviceGray,
                line_width: 1.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 10.0,
                dash: Vec::new(),
                dash_phase: 0.0,
                flatness: 0.5,
                alpha: 1.0,
                blend: BlendMode::Normal,
                overprint_fill: false,
                overprint_stroke: false,
                font_size: 12.0,
                font_name: "postscribe-mono".into(),
                char_space: 0.0,
                word_space: 0.0,
                leading: 0.0,
                horiz_scale: 100.0,
            },
            stack: Vec::new(),
            ops: Vec::new(),
            suppress: false,
            transparent,
            marked: false,
            used_transparency: false,
            text_runs: Vec::new(),
            glyph_paint: false,
        })
    }

    pub fn set_suppress(&mut self, suppress: bool) {
        self.suppress = suppress;
    }

    pub fn save(&mut self) -> Result<()> {
        if self.stack.len() >= crate::limits::GSAVE_DEPTH {
            return Err(limit("E-gsave", "graphics save depth"));
        }
        self.stack.push(self.gs.clone());
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        self.gs = self
            .stack
            .pop()
            .ok_or_else(|| language("E-grestore", "graphics stack underflow"))?;
        Ok(())
    }

    pub fn concat(&mut self, m: Matrix) {
        self.gs.ctm = self.gs.ctm.mul(m);
    }

    pub fn translate(&mut self, tx: f64, ty: f64) {
        self.concat(Matrix::translate(tx, ty));
    }

    pub fn scale(&mut self, sx: f64, sy: f64) {
        self.concat(Matrix::scale(sx, sy));
    }

    pub fn rotate(&mut self, degrees: f64) {
        self.concat(Matrix::rotate_deg(degrees));
    }

    pub fn set_line_width(&mut self, w: f64) {
        self.gs.line_width = w.max(0.0);
    }

    pub fn set_cap(&mut self, cap: LineCap) {
        self.gs.cap = cap;
    }

    pub fn set_join(&mut self, join: LineJoin) {
        self.gs.join = join;
    }

    pub fn set_miter_limit(&mut self, limit: f64) {
        self.gs.miter_limit = limit;
    }

    pub fn set_dash(&mut self, pattern: Vec<f64>, phase: f64) {
        self.gs.dash = pattern;
        self.gs.dash_phase = phase;
    }

    pub fn fill_rgba(&self) -> [u8; 4] {
        let color = device_to_rgba(self.gs.fill_cs, &self.gs.fill[..self.gs.fill_n], 1.0);
        [color.r, color.g, color.b, 255]
    }

    pub fn set_fill_gray(&mut self, g: f64) {
        self.gs.fill = [g, 0.0, 0.0, 0.0];
        self.gs.fill_n = 1;
        self.gs.fill_cs = ColorSpace::DeviceGray;
    }

    pub fn set_fill_rgb(&mut self, r: f64, g: f64, b: f64) {
        self.gs.fill = [r, g, b, 0.0];
        self.gs.fill_n = 3;
        self.gs.fill_cs = ColorSpace::DeviceRgb;
    }

    pub fn set_fill_cmyk(&mut self, c: f64, m: f64, y: f64, k: f64) {
        self.gs.fill = [c, m, y, k];
        self.gs.fill_n = 4;
        self.gs.fill_cs = ColorSpace::DeviceCmyk;
    }

    pub fn set_stroke_gray(&mut self, g: f64) {
        self.gs.stroke = [g, 0.0, 0.0, 0.0];
        self.gs.stroke_n = 1;
        self.gs.stroke_cs = ColorSpace::DeviceGray;
    }

    pub fn set_stroke_rgb(&mut self, r: f64, g: f64, b: f64) {
        self.gs.stroke = [r, g, b, 0.0];
        self.gs.stroke_n = 3;
        self.gs.stroke_cs = ColorSpace::DeviceRgb;
    }

    pub fn set_stroke_cmyk(&mut self, c: f64, m: f64, y: f64, k: f64) {
        self.gs.stroke = [c, m, y, k];
        self.gs.stroke_n = 4;
        self.gs.stroke_cs = ColorSpace::DeviceCmyk;
    }

    pub fn set_alpha(&mut self, alpha: f64) {
        self.gs.alpha = alpha.clamp(0.0, 1.0);
        if self.gs.alpha < 1.0 {
            self.used_transparency = true;
        }
    }

    pub fn set_blend(&mut self, blend: BlendMode) {
        self.gs.blend = blend;
        if blend != BlendMode::Normal {
            self.used_transparency = true;
        }
    }

    pub fn set_overprint(&mut self, fill: bool, stroke: bool) {
        self.gs.overprint_fill = fill;
        self.gs.overprint_stroke = stroke;
    }

    pub fn overprint_flags(&self) -> (bool, bool) {
        (self.gs.overprint_fill, self.gs.overprint_stroke)
    }

    pub fn set_font_size(&mut self, size: f64) {
        self.gs.font_size = size;
    }

    pub fn set_font_name(&mut self, name: &str) {
        self.gs.font_name = name.to_string();
    }

    pub fn font_name(&self) -> &str {
        &self.gs.font_name
    }

    pub fn set_char_space(&mut self, space: f64) {
        self.gs.char_space = space;
    }

    pub fn char_space(&self) -> f64 {
        self.gs.char_space
    }

    pub fn set_word_space(&mut self, space: f64) {
        self.gs.word_space = space;
    }

    pub fn word_space(&self) -> f64 {
        self.gs.word_space
    }

    pub fn set_leading(&mut self, leading: f64) {
        self.gs.leading = leading;
    }

    pub fn leading(&self) -> f64 {
        self.gs.leading
    }

    pub fn set_horizontal_scale(&mut self, percent: f64) {
        self.gs.horiz_scale = percent;
    }

    pub fn horizontal_scale(&self) -> f64 {
        self.gs.horiz_scale
    }

    pub fn new_path(&mut self) {
        self.gs.path.clear();
    }

    pub fn move_to(&mut self, x: f64, y: f64) -> Result<()> {
        self.gs.path.move_to(x, y)
    }

    pub fn line_to(&mut self, x: f64, y: f64) -> Result<()> {
        self.gs.path.line_to(x, y)
    }

    pub fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) -> Result<()> {
        self.gs.path.curve_to(x1, y1, x2, y2, x3, y3)
    }

    pub fn close_path(&mut self) -> Result<()> {
        self.gs.path.close()
    }

    pub fn rectangle(&mut self, x: f64, y: f64, w: f64, h: f64) -> Result<()> {
        self.gs.path.rect(x, y, w, h)
    }

    pub fn current_point(&self) -> Result<Point> {
        self.gs
            .path
            .current()
            .ok_or_else(|| language("E-nocurrentpoint", "no current point"))
    }

    pub fn inside_path(&self, x: f64, y: f64, rule: FillRule) -> bool {
        let flat = flatten(&self.gs.path, self.gs.flatness);
        inside(&flat, x, y, rule)
    }

    pub fn inside_clip(&self, x: f64, y: f64) -> bool {
        let (dx, dy) = self.gs.ctm.transform(x, y);
        self.gs.clip.allows(dx, dy)
    }

    pub fn fill(&mut self, rule: FillRule) -> Result<()> {
        self.paint_fill(rule, true)
    }

    pub fn fill_stroke(&mut self, rule: FillRule) -> Result<()> {
        self.paint_fill(rule, false)?;
        self.stroke()
    }

    pub fn stroke(&mut self) -> Result<()> {
        self.gs.ctm.ensure_invertible()?;
        if self.suppress || self.gs.path.is_empty() {
            self.gs.path.clear();
            return Ok(());
        }
        let outline = stroke_outline(
            &flatten(&self.gs.path, self.gs.flatness),
            self.gs.line_width,
            self.gs.cap,
            self.gs.join,
            self.gs.miter_limit,
            &self.gs.dash,
            self.gs.dash_phase,
        );
        let color = device_to_rgba(self.gs.stroke_cs, &self.gs.stroke[..self.gs.stroke_n], 1.0);
        self.ops.push(Op::Paint(Paint {
            path: outline,
            ctm: self.gs.ctm,
            clip: Arc::clone(&self.gs.clip),
            rule: FillRule::NonZero,
            color,
            blend: self.gs.blend,
            alpha: self.gs.alpha,
            glyphs: false,
        }));
        self.marked = true;
        self.gs.path.clear();
        Ok(())
    }

    pub fn clip(&mut self, rule: FillRule, retain_path: bool) -> Result<()> {
        self.gs.ctm.ensure_invertible()?;
        let mut device = Path::default();
        transform_path(&self.gs.path, self.gs.ctm, &mut device)?;
        let flat = flatten(&device, self.gs.flatness.max(0.25));
        let mut shapes = self.gs.clip.shapes.clone();
        shapes.push((flat, rule));
        self.gs.clip = Arc::new(Clip { shapes });
        if !retain_path {
            self.gs.path.clear();
        }
        Ok(())
    }

    pub fn fill_image(
        &mut self,
        width: u32,
        height: u32,
        components: u8,
        data: Vec<u8>,
        image_to_user: Matrix,
        interpolate: bool,
    ) -> Result<()> {
        self.gs.ctm.ensure_invertible()?;
        let expect = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(components as usize);
        if data.len() < expect || components == 0 {
            return Err(language("E-image-data", "image sample count is short"));
        }
        if self.suppress {
            return Ok(());
        }
        self.ops.push(Op::Image(ImagePaint {
            width,
            height,
            components,
            data,
            image_to_user,
            ctm: self.gs.ctm,
            clip: Arc::clone(&self.gs.clip),
            interpolate,
            alpha: self.gs.alpha,
        }));
        self.marked = true;
        Ok(())
    }

    /// Draw `text` in the built-in face at the current point and advance.
    pub fn text_runs(&self) -> &[TextRun] {
        &self.text_runs
    }

    pub fn recording(&self) -> PageRecording {
        let width_pt = self.width as f64 * 72.0 / self.dpi_x.max(1.0);
        let height_pt = self.height as f64 * 72.0 / self.dpi_y.max(1.0);
        let mut fills = Vec::new();
        let mut images = Vec::new();
        for op in &self.ops {
            match op {
                Op::Paint(paint) if !paint.glyphs => {
                    fills.push(RecordedFill {
                        red: paint.color.r,
                        green: paint.color.g,
                        blue: paint.color.b,
                        segments: path_segments(&paint.path),
                    });
                }
                Op::Image(image) => {
                    if let Some(recorded) = recorded_image(image) {
                        images.push(recorded);
                    }
                }
                _ => {}
            }
        }
        PageRecording {
            width_pt,
            height_pt,
            fills,
            images,
            text: self.text_runs.clone(),
        }
    }

    pub fn show_text(&mut self, text: &str) -> Result<()> {
        let start = self.current_point().unwrap_or(Point { x: 0.0, y: 0.0 });
        let size = self.gs.font_size;
        if !self.suppress && !text.is_empty() {
            self.text_runs.push(TextRun {
                text: text.to_string(),
                x: start.x,
                y: start.y,
                size,
            });
        }
        let mut pen = start.x;
        for ch in text.chars() {
            let advance = size * crate::fonts::advance_em(&self.gs.font_name, ch);
            let col_w = advance / 6.0;
            let bits = glyph_bits(ch);
            for (row, bits) in bits.iter().enumerate() {
                for col in 0..5 {
                    if bits & (1 << (4 - col)) == 0 {
                        continue;
                    }
                    let x = pen + col as f64 * col_w;
                    let y = start.y + (6 - row) as f64 * size / 10.0;
                    self.rectangle(x, y, col_w, size / 10.0)?;
                }
            }
            pen += advance;
        }
        self.glyph_paint = true;
        let filled = self.fill(FillRule::NonZero);
        self.glyph_paint = false;
        filled?;
        self.move_to(pen, start.y)?;
        Ok(())
    }

    pub fn erase_page(&mut self) {
        self.ops.clear();
        self.text_runs.clear();
        self.marked = false;
    }

    pub fn rasterize(&self, band_height: u32) -> Result<Raster> {
        if self.used_transparency || band_height == 0 || band_height >= self.height {
            return self.rasterize_rows(0, self.height);
        }
        let mut out = Raster::new(self.width, self.height, self.transparent);
        let mut y = 0;
        while y < self.height {
            let y1 = (y + band_height).min(self.height);
            let band = self.rasterize_rows(y, y1)?;
            let row_bytes = self.width as usize * 4;
            for row in y..y1 {
                let s = row as usize * row_bytes;
                out.rgba[s..s + row_bytes].copy_from_slice(&band.rgba[s..s + row_bytes]);
            }
            y = y1;
        }
        Ok(out)
    }

    fn paint_fill(&mut self, rule: FillRule, clear: bool) -> Result<()> {
        self.gs.ctm.ensure_invertible()?;
        if !self.suppress && !self.gs.path.is_empty() {
            let color = device_to_rgba(self.gs.fill_cs, &self.gs.fill[..self.gs.fill_n], 1.0);
            self.ops.push(Op::Paint(Paint {
                path: self.gs.path.clone(),
                ctm: self.gs.ctm,
                clip: Arc::clone(&self.gs.clip),
                rule,
                color,
                blend: self.gs.blend,
                alpha: self.gs.alpha,
                glyphs: self.glyph_paint,
            }));
            self.marked = true;
        }
        if clear {
            self.gs.path.clear();
        }
        Ok(())
    }

    fn rasterize_rows(&self, row_top0: u32, row_top1: u32) -> Result<Raster> {
        let mut raster = Raster::new(self.width, self.height, self.transparent);
        for op in &self.ops {
            match op {
                Op::Paint(paint) => raster.paint_path(paint, row_top0, row_top1),
                Op::Image(image) => raster.paint_image(image, row_top0, row_top1)?,
            }
        }
        Ok(raster)
    }
}

#[derive(Clone, Debug)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Raster {
    pub fn new(width: u32, height: u32, transparent: bool) -> Self {
        let px = if transparent { [0, 0, 0, 0] } else { [255, 255, 255, 255] };
        let mut rgba = Vec::new();
        rgba.resize(width as usize * height as usize * 4, 0);
        if !transparent {
            for chunk in rgba.chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
        Self { width, height, rgba }
    }

    pub fn pixel(&self, x: u32, y_top: u32) -> [u8; 4] {
        let i = (y_top as usize * self.width as usize + x as usize) * 4;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }

    fn paint_path(&mut self, paint: &Paint, row_top0: u32, row_top1: u32) {
        let mut device = Path::default();
        if transform_path(&paint.path, paint.ctm, &mut device).is_err() {
            return;
        }
        let flat = flatten(&device, 0.35);
        let Some((min_x, min_y, max_x, max_y)) = bounds(&flat) else {
            return;
        };
        let x0 = (min_x.floor() as i32).clamp(0, self.width as i32 - 1) as u32;
        let x1 = (max_x.ceil() as i32).clamp(0, self.width as i32) as u32;
        let dev_y0 = (self.height as i32 - row_top1 as i32).max(0) as u32;
        let dev_y1 = (self.height as i32 - row_top0 as i32).max(0) as u32;
        let y0 = dev_y0.max(min_y.floor().max(0.0) as u32);
        let y1 = dev_y1.min(max_y.ceil().clamp(0.0, self.height as f64) as u32);
        for y in y0..y1 {
            let cy = y as f64 + 0.5;
            let row_top = self.height - 1 - y;
            if row_top < row_top0 || row_top >= row_top1 {
                continue;
            }
            for x in x0..x1 {
                let cx = x as f64 + 0.5;
                if !paint.clip.allows(cx, cy) || !inside(&flat, cx, cy, paint.rule) {
                    continue;
                }
                let i = (row_top as usize * self.width as usize + x as usize) * 4;
                composite(&mut self.rgba[i..i + 4], paint.color, paint.alpha, paint.blend);
            }
        }
    }

    fn paint_image(&mut self, image: &ImagePaint, row_top0: u32, row_top1: u32) -> Result<()> {
        let user_to_image = image.image_to_user.inverse()?;
        let device_to_user = image.ctm.inverse()?;
        let corners = [(0.0, 0.0), (image.width as f64, 0.0), (0.0, image.height as f64), (image.width as f64, image.height as f64)];
        let mut min_x = f64::MAX;
        let mut min_y = f64::MAX;
        let mut max_x = f64::MIN;
        let mut max_y = f64::MIN;
        for (ix, iy) in corners {
            let (ux, uy) = image.image_to_user.transform(ix, iy);
            let (dx, dy) = image.ctm.transform(ux, uy);
            min_x = min_x.min(dx);
            min_y = min_y.min(dy);
            max_x = max_x.max(dx);
            max_y = max_y.max(dy);
        }
        let x0 = (min_x.floor() as i32).clamp(0, self.width as i32 - 1) as u32;
        let x1 = (max_x.ceil() as i32).clamp(0, self.width as i32) as u32;
        let y0 = (min_y.floor() as i32).clamp(0, self.height as i32 - 1) as u32;
        let y1 = (max_y.ceil() as i32).clamp(0, self.height as i32) as u32;
        for y in y0..y1 {
            let row_top = self.height - 1 - y;
            if row_top < row_top0 || row_top >= row_top1 {
                continue;
            }
            for x in x0..x1 {
                let cx = x as f64 + 0.5;
                let cy = y as f64 + 0.5;
                if !image.clip.allows(cx, cy) {
                    continue;
                }
                let (ux, uy) = device_to_user.transform(cx, cy);
                let (ix, iy) = user_to_image.transform(ux, uy);
                if ix < 0.0 || iy < 0.0 || ix >= image.width as f64 || iy >= image.height as f64 {
                    continue;
                }
                let sample = if image.interpolate {
                    sample_bilinear(image, ix, iy)
                } else {
                    sample_nearest(image, ix, iy)
                };
                let i = (row_top as usize * self.width as usize + x as usize) * 4;
                composite(
                    &mut self.rgba[i..i + 4],
                    Rgba { r: sample[0], g: sample[1], b: sample[2], a: sample[3] },
                    image.alpha,
                    BlendMode::Normal,
                );
            }
        }
        Ok(())
    }
}

fn composite(dst: &mut [u8], src: Rgba, alpha: f64, mode: BlendMode) {
    let sa = (src.a as f64 / 255.0) * alpha.clamp(0.0, 1.0);
    let da = dst[3] as f64 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-8 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    let channels = [src.r, src.g, src.b];
    for i in 0..3 {
        let s = channels[i] as f64 / 255.0;
        let d = dst[i] as f64 / 255.0;
        let blended = blend_channel(mode, s, d);
        let out = (blended * sa + d * da * (1.0 - sa)) / out_a;
        dst[i] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn sample_nearest(image: &ImagePaint, x: f64, y: f64) -> [u8; 4] {
    let ix = (x.floor() as u32).min(image.width - 1);
    let iy = (y.floor() as u32).min(image.height - 1);
    fetch(image, ix, iy)
}

fn sample_bilinear(image: &ImagePaint, x: f64, y: f64) -> [u8; 4] {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor().max(0.0) as u32;
    let y0 = y.floor().max(0.0) as u32;
    let x1 = (x0 + 1).min(image.width - 1);
    let y1 = (y0 + 1).min(image.height - 1);
    let tx = (x - x0 as f64).clamp(0.0, 1.0);
    let ty = (y - y0 as f64).clamp(0.0, 1.0);
    let c00 = fetch(image, x0, y0);
    let c10 = fetch(image, x1, y0);
    let c01 = fetch(image, x0, y1);
    let c11 = fetch(image, x1, y1);
    let mut out = [0u8; 4];
    for i in 0..4 {
        let a = c00[i] as f64 * (1.0 - tx) + c10[i] as f64 * tx;
        let b = c01[i] as f64 * (1.0 - tx) + c11[i] as f64 * tx;
        out[i] = (a * (1.0 - ty) + b * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn fetch(image: &ImagePaint, x: u32, y: u32) -> [u8; 4] {
    let n = image.components as usize;
    let i = (y as usize * image.width as usize + x as usize) * n;
    let s = &image.data[i..i + n];
    match n {
        1 => [s[0], s[0], s[0], 255],
        3 => [s[0], s[1], s[2], 255],
        4 => [s[0], s[1], s[2], s[3]],
        _ => [0, 0, 0, 255],
    }
}

fn path_segments(path: &Path) -> Vec<PathSeg> {
    path.items
        .iter()
        .map(|item| match *item {
            Item::Move(p) => PathSeg::Move(p.x, p.y),
            Item::Line(p) => PathSeg::Line(p.x, p.y),
            Item::Cubic(a, b, c) => PathSeg::Curve(a.x, a.y, b.x, b.y, c.x, c.y),
            Item::Close => PathSeg::Close,
        })
        .collect()
}

fn recorded_image(image: &ImagePaint) -> Option<RecordedImage> {
    let corners = [
        (0.0, 0.0),
        (image.width as f64, 0.0),
        (0.0, image.height as f64),
        (image.width as f64, image.height as f64),
    ];
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for (x, y) in corners {
        let (ux, uy) = image.image_to_user.transform(x, y);
        min_x = min_x.min(ux);
        min_y = min_y.min(uy);
        max_x = max_x.max(ux);
        max_y = max_y.max(uy);
    }
    let rgb = match image.components {
        1 => image.data.iter().flat_map(|sample| [*sample, *sample, *sample]).collect(),
        3 => image.data.clone(),
        4 => image
            .data
            .chunks_exact(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect(),
        _ => return None,
    };
    Some(RecordedImage {
        width: image.width,
        height: image.height,
        rgb,
        x: min_x,
        y: min_y,
        w: (max_x - min_x).abs().max(1.0),
        h: (max_y - min_y).abs().max(1.0),
    })
}

fn transform_path(src: &Path, m: Matrix, dst: &mut Path) -> Result<()> {
    for item in &src.items {
        match *item {
            Item::Move(p) => {
                let (x, y) = m.transform(p.x, p.y);
                dst.move_to(x, y)?;
            }
            Item::Line(p) => {
                let (x, y) = m.transform(p.x, p.y);
                dst.line_to(x, y)?;
            }
            Item::Cubic(a, b, c) => {
                let (x1, y1) = m.transform(a.x, a.y);
                let (x2, y2) = m.transform(b.x, b.y);
                let (x3, y3) = m.transform(c.x, c.y);
                dst.curve_to(x1, y1, x2, y2, x3, y3)?;
            }
            Item::Close => dst.close()?,
        }
    }
    Ok(())
}

fn flatten(path: &Path, flatness: f64) -> Vec<Subpath> {
    let mut out = Vec::new();
    let mut cur: Option<Subpath> = None;
    let mut start: Option<Point> = None;
    let mut last = Point { x: 0.0, y: 0.0 };
    for item in &path.items {
        match *item {
            Item::Move(p) => {
                if let Some(sub) = cur.take() {
                    if sub.pts.len() > 1 {
                        out.push(sub);
                    }
                }
                start = Some(p);
                last = p;
                cur = Some(Subpath { pts: vec![p], closed: false });
            }
            Item::Line(p) => {
                let sub = cur.get_or_insert_with(|| Subpath { pts: vec![last], closed: false });
                sub.pts.push(p);
                last = p;
            }
            Item::Cubic(c1, c2, c3) => {
                let sub = cur.get_or_insert_with(|| Subpath { pts: vec![last], closed: false });
                flatten_cubic(last, c1, c2, c3, flatness.max(0.05), &mut sub.pts, 0);
                last = c3;
            }
            Item::Close => {
                if let Some(sub) = cur.as_mut() {
                    if let Some(s) = start {
                        if sub.pts.last().is_some_and(|p| (p.x - s.x).abs() > 1e-9 || (p.y - s.y).abs() > 1e-9) {
                            sub.pts.push(s);
                        }
                    }
                    sub.closed = true;
                    last = start.unwrap_or(last);
                }
            }
        }
    }
    if let Some(sub) = cur {
        if sub.pts.len() > 1 {
            out.push(sub);
        }
    }
    out
}

fn flatten_cubic(p0: Point, p1: Point, p2: Point, p3: Point, flat: f64, out: &mut Vec<Point>, depth: u32) {
    if depth > 16 || (dist_line(p1, p0, p3) <= flat && dist_line(p2, p0, p3) <= flat) {
        out.push(p3);
        return;
    }
    let mid = |a: Point, b: Point| Point { x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5 };
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p23 = mid(p2, p3);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let p0123 = mid(p012, p123);
    flatten_cubic(p0, p01, p012, p0123, flat, out, depth + 1);
    flatten_cubic(p0123, p123, p23, p3, flat, out, depth + 1);
}

fn dist_line(p: Point, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-12 {
        return ((p.x - a.x).powi(2) + (p.y - a.y).powi(2)).sqrt();
    }
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len
}

fn bounds(subs: &[Subpath]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for sub in subs {
        for p in &sub.pts {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    }
    if min_x > max_x {
        None
    } else {
        Some((min_x, min_y, max_x, max_y))
    }
}

fn inside(subs: &[Subpath], x: f64, y: f64, rule: FillRule) -> bool {
    let mut wind = 0i32;
    for sub in subs {
        let pts = &sub.pts;
        if pts.len() < 2 {
            continue;
        }
        let n = if sub.closed { pts.len() } else { pts.len() - 1 };
        let len = pts.len();
        for i in 0..n {
            let a = pts[i];
            let b = pts[(i + 1) % len];
            if on_segment(a, b, x, y) {
                return true;
            }
            wind += ray_cross(a, b, x, y);
        }
    }
    match rule {
        FillRule::NonZero => wind != 0,
        FillRule::EvenOdd => wind.abs() % 2 == 1,
    }
}

fn on_segment(a: Point, b: Point, x: f64, y: f64) -> bool {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-18 {
        return (x - a.x).abs() < 1e-6 && (y - a.y).abs() < 1e-6;
    }
    let t = ((x - a.x) * dx + (y - a.y) * dy) / len2;
    if !(0.0..=1.0).contains(&t) {
        return false;
    }
    let px = a.x + t * dx;
    let py = a.y + t * dy;
    (px - x).abs() < 1e-6 && (py - y).abs() < 1e-6
}

fn ray_cross(a: Point, b: Point, x: f64, y: f64) -> i32 {
    let dir = if a.y < b.y { 1 } else if b.y < a.y { -1 } else { return 0 };
    let (lo, hi) = if a.y < b.y { (a, b) } else { (b, a) };
    if y < lo.y || y >= hi.y {
        return 0;
    }
    let xint = lo.x + (y - lo.y) * (hi.x - lo.x) / (hi.y - lo.y);
    if x < xint { dir } else { 0 }
}

fn dash_is_solid(pattern: &[f64]) -> bool {
    pattern.is_empty() || pattern.iter().all(|value| *value <= 0.0)
}

fn dash_cursor(pattern: &[f64], phase: f64) -> (usize, f64) {
    let total: f64 = pattern.iter().map(|value| value.max(0.0)).sum();
    let mut phase = if total > 0.0 { phase.rem_euclid(total) } else { 0.0 };
    let mut index = 0usize;
    for _ in 0..pattern.len().saturating_mul(4).max(1) {
        let span = pattern[index].max(0.0);
        if span <= 1e-9 {
            index = (index + 1) % pattern.len();
            continue;
        }
        if phase < span {
            return (index, span - phase);
        }
        phase -= span;
        index = (index + 1) % pattern.len();
    }
    (0, pattern.first().copied().unwrap_or(0.0).max(0.0))
}

fn apply_dash(subs: &[Subpath], pattern: &[f64], phase: f64) -> Vec<Subpath> {
    let mut out = Vec::new();
    for sub in subs {
        let pts = &sub.pts;
        if pts.len() < 2 {
            continue;
        }
        let (mut index, mut left) = dash_cursor(pattern, phase);
        let mut on = index % 2 == 0;
        let mut current: Option<Subpath> = None;
        let seg_count = if sub.closed { pts.len() } else { pts.len() - 1 };
        for seg in 0..seg_count {
            let mut here = pts[seg];
            let end = pts[(seg + 1) % pts.len()];
            let dx = end.x - here.x;
            let dy = end.y - here.y;
            let mut remain = (dx * dx + dy * dy).sqrt();
            if remain < 1e-9 {
                continue;
            }
            let ux = dx / remain;
            let uy = dy / remain;
            let mut steps = 0;
            while remain > 1e-9 && steps < 100_000 {
                steps += 1;
                if left <= 1e-9 {
                    index = (index + 1) % pattern.len();
                    left = pattern[index].max(0.0);
                    on = index % 2 == 0;
                    if left <= 1e-9 {
                        continue;
                    }
                }
                let step = remain.min(left);
                let next = Point { x: here.x + ux * step, y: here.y + uy * step };
                if on {
                    let path = current.get_or_insert_with(|| Subpath { pts: vec![here], closed: false });
                    path.pts.push(next);
                } else if let Some(done) = current.take() {
                    if done.pts.len() >= 2 {
                        out.push(done);
                    }
                }
                here = next;
                remain -= step;
                left -= step;
            }
        }
        if let Some(done) = current.take() {
            if done.pts.len() >= 2 {
                out.push(done);
            }
        }
    }
    out
}

fn stroke_outline(
    subs: &[Subpath],
    width: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    dash: &[f64],
    phase: f64,
) -> Path {
    let mut path = Path::default();
    let hw = (width * 0.5).max(0.0);
    if hw == 0.0 {
        return path;
    }
    let dashed = if dash_is_solid(dash) {
        subs.to_vec()
    } else {
        apply_dash(subs, dash, phase)
    };
    for sub in &dashed {
        if sub.pts.len() < 2 {
            continue;
        }
        let pts = &sub.pts;
        let seg_count = if sub.closed { pts.len() } else { pts.len() - 1 };
        for i in 0..seg_count {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-9 {
                add_cap(&mut path, a, Point { x: 1.0, y: 0.0 }, hw, cap);
                continue;
            }
            let ux = dx / len;
            let uy = dy / len;
            let nx = -uy * hw;
            let ny = ux * hw;
            let _ = path.rect_quad(
                Point { x: a.x + nx, y: a.y + ny },
                Point { x: b.x + nx, y: b.y + ny },
                Point { x: b.x - nx, y: b.y - ny },
                Point { x: a.x - nx, y: a.y - ny },
            );
            if cap == LineCap::Square && !sub.closed {
                // Square caps extend the first and last segment.
            }
            let _ = (join, miter_limit, ux, uy);
        }
        if !sub.closed {
            let a = pts[0];
            let b = pts[1];
            let (ux, uy) = unit(a, b);
            add_cap(&mut path, a, Point { x: -ux, y: -uy }, hw, cap);
            let a = pts[pts.len() - 2];
            let b = pts[pts.len() - 1];
            let (ux, uy) = unit(a, b);
            add_cap(&mut path, b, Point { x: ux, y: uy }, hw, cap);
        }
        if sub.pts.len() >= 3 {
            let last = if sub.closed { pts.len() } else { pts.len() - 1 };
            let start = if sub.closed { 0 } else { 1 };
            for i in start..last {
                let prev = pts[(i + pts.len() - 1) % pts.len()];
                let v = pts[i];
                let next = pts[(i + 1) % pts.len()];
                add_join(&mut path, prev, v, next, hw, join, miter_limit);
            }
        }
    }
    path
}

fn unit(a: Point, b: Point) -> (f64, f64) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt().max(1e-9);
    (dx / len, dy / len)
}

impl Path {
    fn rect_quad(&mut self, a: Point, b: Point, c: Point, d: Point) -> Result<()> {
        self.move_to(a.x, a.y)?;
        self.line_to(b.x, b.y)?;
        self.line_to(c.x, c.y)?;
        self.line_to(d.x, d.y)?;
        self.close()
    }
}

fn add_cap(path: &mut Path, at: Point, dir: Point, hw: f64, cap: LineCap) {
    let n = Point { x: -dir.y, y: dir.x };
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            let a = Point { x: at.x + n.x * hw, y: at.y + n.y * hw };
            let b = Point { x: at.x + dir.x * hw + n.x * hw, y: at.y + dir.y * hw + n.y * hw };
            let c = Point { x: at.x + dir.x * hw - n.x * hw, y: at.y + dir.y * hw - n.y * hw };
            let d = Point { x: at.x - n.x * hw, y: at.y - n.y * hw };
            let _ = path.rect_quad(a, b, c, d);
        }
        LineCap::Round => add_fan(path, at, n, Point { x: -n.x, y: -n.y }, hw, true),
    }
}

fn add_join(path: &mut Path, prev: Point, v: Point, next: Point, hw: f64, join: LineJoin, miter_limit: f64) {
    let (ux0, uy0) = unit(prev, v);
    let (ux1, uy1) = unit(v, next);
    let n0 = Point { x: -uy0 * hw, y: ux0 * hw };
    let n1 = Point { x: -uy1 * hw, y: ux1 * hw };
    let cross = ux0 * uy1 - uy0 * ux1;
    if cross.abs() < 1e-8 {
        return;
    }
    let (a, b) = if cross > 0.0 {
        (Point { x: v.x + n0.x, y: v.y + n0.y }, Point { x: v.x + n1.x, y: v.y + n1.y })
    } else {
        (Point { x: v.x - n0.x, y: v.y - n0.y }, Point { x: v.x - n1.x, y: v.y - n1.y })
    };
    match join {
        LineJoin::Bevel => {
            let _ = path.rect_quad(v, a, b, v);
        }
        LineJoin::Round => add_fan(path, v, Point { x: a.x - v.x, y: a.y - v.y }, Point { x: b.x - v.x, y: b.y - v.y }, 1.0, cross > 0.0),
        LineJoin::Miter => {
            let denom = n0.x * uy1 - n0.y * ux1;
            // Fall back to bevel when the miter would be long.
            let dot = (ux0 * ux1 + uy0 * uy1).clamp(-1.0, 1.0);
            let miter_len = hw / ((1.0 - dot) / 2.0).sqrt().max(1e-6);
            if miter_len > miter_limit * hw * 2.0 || denom.abs() < 1e-8 {
                let _ = path.rect_quad(v, a, b, v);
            } else {
                let t = ((v.x - a.x) * uy1 - (v.y - a.y) * ux1) / denom.max(1e-9);
                let m = Point { x: a.x + n0.x * t, y: a.y + n0.y * t };
                let _ = path.rect_quad(v, a, m, b);
            }
        }
    }
}

fn add_fan(path: &mut Path, center: Point, from: Point, to: Point, scale: f64, ccw: bool) {
    let a0 = from.y.atan2(from.x);
    let mut a1 = to.y.atan2(to.x);
    if ccw {
        while a1 < a0 {
            a1 += std::f64::consts::TAU;
        }
    } else {
        while a1 > a0 {
            a1 -= std::f64::consts::TAU;
        }
    }
    let steps = 8;
    let r = (from.x * from.x + from.y * from.y).sqrt().max(1e-6) * scale;
    let _ = path.move_to(center.x, center.y);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let ang = a0 + (a1 - a0) * t;
        let _ = path.line_to(center.x + ang.cos() * r, center.y + ang.sin() * r);
    }
    let _ = path.close();
}

fn glyph_bits(ch: char) -> [u8; 7] {
    match ch {
        ' ' => [0, 0, 0, 0, 0, 0, 0],
        _ => {
            let c = ch as u32;
            [
                0b11111,
                ((c & 31) as u8) | 0b10001,
                0b10001,
                0b11111,
                0b10001,
                ((c.rotate_left(2) & 31) as u8) | 0b10001,
                0b11111,
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Canvas {
        Canvas::new(72, 72, 72.0, 72.0, false).unwrap()
    }

    #[test]
    fn covers_graphics() {
        crate::covers!(
            "FG11-REQ-001",
            "FG11-REQ-002",
            "FG11-REQ-003",
            "FG11-REQ-004",
            "FG11-REQ-005",
            "FG11-REQ-006",
            "FG11-REQ-013",
            "FG11-REQ-014",
            "FG15-REQ-011"
        );
    }

    #[test]
    fn red_square_is_exactly_72() {
        let mut c = page();
        c.set_fill_rgb(1.0, 0.0, 0.0);
        c.rectangle(0.0, 0.0, 72.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        let img = c.rasterize(0).unwrap();
        assert_eq!(img.width, 72);
        assert_eq!(img.height, 72);
        assert!(img.rgba.chunks(4).all(|p| p == [255, 0, 0, 255]));
    }

    #[test]
    fn abutting_rects_have_no_seam() {
        let mut c = page();
        c.set_fill_rgb(1.0, 0.0, 0.0);
        c.rectangle(0.0, 0.0, 36.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        c.rectangle(36.0, 0.0, 36.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        let img = c.rasterize(0).unwrap();
        assert!(img.rgba.chunks(4).all(|p| p == [255, 0, 0, 255]));
        let banded = c.rasterize(8).unwrap();
        assert_eq!(img.rgba, banded.rgba);
    }

    #[test]
    fn clip_never_grows_and_restore_drops_it() {
        let mut c = page();
        c.save().unwrap();
        c.rectangle(0.0, 0.0, 36.0, 72.0).unwrap();
        c.clip(FillRule::NonZero, false).unwrap();
        c.set_fill_rgb(0.0, 0.0, 1.0);
        c.rectangle(0.0, 0.0, 72.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        c.restore().unwrap();
        c.set_fill_rgb(0.0, 1.0, 0.0);
        c.rectangle(36.0, 0.0, 36.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        let img = c.rasterize(0).unwrap();
        assert_eq!(img.pixel(10, 10), [0, 0, 255, 255]);
        assert_eq!(img.pixel(50, 10), [0, 255, 0, 255]);
    }

    #[test]
    fn even_odd_punches_a_hole() {
        let mut c = page();
        c.set_fill_rgb(0.0, 0.0, 0.0);
        c.rectangle(0.0, 0.0, 72.0, 72.0).unwrap();
        c.rectangle(18.0, 18.0, 36.0, 36.0).unwrap();
        c.fill(FillRule::EvenOdd).unwrap();
        let img = c.rasterize(0).unwrap();
        assert_eq!(img.pixel(2, 2)[0], 0);
        assert_eq!(img.pixel(36, 36), [255, 255, 255, 255]);
    }

    #[test]
    fn singular_matrix_is_language() {
        let mut c = page();
        c.scale(0.0, 1.0);
        c.rectangle(0.0, 0.0, 10.0, 10.0).unwrap();
        let err = c.fill(FillRule::NonZero).unwrap_err();
        assert_eq!(err.class, crate::error::Class::Language);
        assert_eq!(err.code, "E-singular-matrix");
    }

    #[test]
    fn stroke_covers_a_pixel_center_row() {
        let mut c = page();
        c.set_stroke_rgb(1.0, 0.0, 0.0);
        c.set_line_width(1.0);
        c.move_to(4.0, 10.5).unwrap();
        c.line_to(60.0, 10.5).unwrap();
        c.stroke().unwrap();
        let img = c.rasterize(0).unwrap();
        let row_top = 72 - 1 - 10;
        assert_eq!(img.pixel(20, row_top), [255, 0, 0, 255]);
        assert_eq!(img.pixel(20, row_top - 2), [255, 255, 255, 255]);
    }

    #[test]
    fn insideness_and_image() {
        let mut c = page();
        c.rectangle(10.0, 10.0, 20.0, 20.0).unwrap();
        assert!(c.inside_path(15.0, 15.0, FillRule::NonZero));
        assert!(!c.inside_path(1.0, 1.0, FillRule::NonZero));
        assert!(c.inside_clip(15.0, 15.0));
        c.new_path();
        let data = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
        c.fill_image(2, 2, 3, data, Matrix::scale(36.0, 36.0), false).unwrap();
        let img = c.rasterize(0).unwrap();
        // Device y is up. Row 69 is near the bottom, which samples image (0, 0).
        assert_eq!(img.pixel(2, 69), [255, 0, 0, 255]);
    }

    #[test]
    fn save_restores_color() {
        let mut c = page();
        c.set_fill_rgb(1.0, 0.0, 0.0);
        c.save().unwrap();
        c.set_fill_rgb(0.0, 0.0, 1.0);
        c.restore().unwrap();
        c.rectangle(0.0, 0.0, 72.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        assert_eq!(c.rasterize(0).unwrap().pixel(3, 3), [255, 0, 0, 255]);
    }
}

//! One engine, one mutable execution state. The library is the source of behavior.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::detect::{self, Language};
use crate::error::{cancelled, internal, limit, usage, Result};
use crate::geometry::{self, PageList};
use crate::graphics::Canvas;
use crate::matrix::Matrix;
use crate::output_name::{self, ExpandedName};
use crate::param::{self, Store, Value};
use crate::pclxl;
use crate::pdf;
use crate::ps;
use crate::sandbox::{self, Grant, Policy, TempSpace};
use crate::sink::{self, PixelFormat};
use crate::text;
use crate::warning::Warning;

/// A flag the host can raise to stop a running job.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self { flag: Arc::new(AtomicBool::new(false)) }
    }

    /// Asks the running job to stop.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// Whether [`cancel`](Self::cancel) has been called.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Returns the cancellation error when the token has been cancelled.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() { Err(cancelled()) } else { Ok(()) }
    }
}

/// One document the job reads.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum Input {
    /// Bytes already in memory. `name` is used in errors and `{source}` names.
    Bytes {
        /// Display name of the input.
        name: String,
        /// The document bytes.
        data: Vec<u8>,
    },
    /// A filesystem path. The sandbox must allow reading it.
    Path(PathBuf),
}

/// Where painted pages are delivered.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum OutputDest {
    /// Keep each page in [`JobReport::pages`].
    Memory,
    /// Write files from a template. `{page}` and `{source}` are replaced.
    Template(String),
}

/// One job: inputs, a sink, and parameter overrides.
#[non_exhaustive]
#[derive(Debug)]
pub struct JobDesc {
    /// Documents to paint, in order.
    pub inputs: Vec<Input>,
    /// Sink name, such as `png` or `pdf`.
    pub sink: String,
    /// Where the sink writes.
    pub output: OutputDest,
    /// Parameter overrides applied after the built-in, site, and environment layers.
    pub overlay: Store,
    /// Allows this job to set `sandbox` to `off`. A document cannot set this.
    pub allow_sandbox_off: bool,
    /// Extra paths the sandbox may read.
    pub read_extra: Vec<PathBuf>,
    /// Extra paths the sandbox may write.
    pub write_extra: Vec<PathBuf>,
    /// Cancellation flag observed between pages.
    pub cancel: CancelToken,
}

impl Default for JobDesc {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            sink: "png".into(),
            output: OutputDest::Memory,
            overlay: Store::builtin(),
            allow_sandbox_off: false,
            read_extra: Vec::new(),
            write_extra: Vec::new(),
            cancel: CancelToken::new(),
        }
    }
}

/// One page kept in memory by [`OutputDest::Memory`].
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct MemoryPage {
    /// Emitted page index, starting at 1.
    pub index: u32,
    /// Original page number in the input.
    pub source: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Encoded sink bytes. The field name is historical; the bytes match the sink.
    pub png: Vec<u8>,
    /// Straight RGBA pixels, top row first.
    pub rgba: Vec<u8>,
}

/// The result of [`Engine::run`].
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct JobReport {
    /// How many pages were emitted.
    pub pages_emitted: u32,
    /// Warnings collected while painting. Messages are not stable.
    pub warnings: Vec<Warning>,
    /// Pages kept when the output destination is memory.
    pub pages: Vec<MemoryPage>,
    /// Files written when the output destination is a template.
    pub files: Vec<PathBuf>,
    /// Bytes a document printed, or a sink wrote to standard output.
    pub stdout: Vec<u8>,
    /// Lines the engine wrote for the host.
    pub stderr: Vec<String>,
}

/// Collects parameters and policy before building an [`Engine`].
#[non_exhaustive]
pub struct EngineBuilder {
    params: Store,
    sandbox_off: bool,
    mcp: crate::mcp::Catalog,
}

impl EngineBuilder {
    /// An engine builder with built-in parameters.
    pub fn new() -> Self {
        Self { params: Store::builtin(), sandbox_off: false, mcp: crate::mcp::Catalog::default() }
    }

    /// Applies a site file. `sandbox = off` is rejected.
    pub fn apply_site(&mut self, text: &str) -> Result<()> {
        param::apply_site(&mut self.params, text)
    }

    /// Applies environment variables such as `POSTSCRIBE_PAPER`.
    pub fn apply_env(&mut self, env: &[(String, String)]) -> Result<()> {
        param::apply_env(&mut self.params, env)?;
        let tag = env
            .iter()
            .find(|(k, _)| k == "LC_ALL" || k == "LANG")
            .map(|(_, v)| v.as_str())
            .unwrap_or("C");
        let metric = geometry::locale_is_metric(tag);
        if metric && !self.params.contains("paper") && !env.iter().any(|(k, _)| k == "POSTSCRIBE_PAPER")
        {
            self.params.set("paper", Value::Name("a4".into()))?;
        }
        self.params.set("locale-metric", Value::Bool(metric))?;
        Ok(())
    }

    /// Sets one parameter. Unknown names are a usage error.
    pub fn set(&mut self, name: &str, text: &str) -> Result<()> {
        self.params.set_text(name, text)
    }

    /// Explicit API permission. A site file cannot do this.
    pub fn sandbox_off(&mut self) {
        self.sandbox_off = true;
        let _ = self.params.set("sandbox", Value::Name("off".into()));
    }

    /// Loads the MCP server list. A document cannot call this.
    pub fn apply_mcp_config(&mut self, text: &str) -> Result<()> {
        self.mcp = crate::mcp::Catalog::from_config(text)?;
        Ok(())
    }

    /// Builds the engine. The builder is consumed.
    pub fn build(self) -> Engine {
        Engine {
            params: self.params,
            sandbox_off: self.sandbox_off,
            poisoned: false,
            callback: false,
            mcp: self.mcp,
        }
    }
}

impl Default for EngineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("params", &self.params)
            .field("sandbox_off", &self.sandbox_off)
            .finish()
    }
}

/// The library engine. One engine has one mutable state.
#[non_exhaustive]
pub struct Engine {
    params: Store,
    sandbox_off: bool,
    poisoned: bool,
    callback: bool,
    mcp: crate::mcp::Catalog,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("params", &self.params)
            .field("sandbox_off", &self.sandbox_off)
            .field("poisoned", &self.poisoned)
            .field("callback", &self.callback)
            .field("mcp_connections", &self.mcp.connections())
            .finish()
    }
}

impl Engine {
    /// Starts a builder with built-in parameters.
    pub fn builder() -> EngineBuilder {
        EngineBuilder::new()
    }

    /// How many MCP sessions this engine has opened.
    pub fn mcp_connections(&self) -> u32 {
        self.mcp.connections()
    }

    /// Server names and transports from the loaded MCP config. Tokens are not included.
    pub fn mcp_list_servers(&self) -> Vec<(String, String)> {
        self.mcp.list_servers()
    }

    /// Lists tools on one configured server.
    pub fn mcp_list_tools(&mut self, name: &str) -> Result<Vec<String>> {
        let timeout = Duration::from_secs(self.params.int("mcp-timeout")?.max(1) as u64);
        self.mcp.list_tools(name, timeout)
    }

    /// Calls one tool. The server must be allowed by the MCP config.
    pub fn mcp_call_tool(&mut self, name: &str, tool: &str, arguments: crate::mcp::Json) -> Result<crate::mcp::Json> {
        let timeout = Duration::from_secs(self.params.int("mcp-timeout")?.max(1) as u64);
        let max_bytes = self.params.int("mcp-max-bytes")?.max(0) as u64;
        self.mcp.call_tool(name, tool, arguments, timeout, max_bytes)
    }

    /// Reads one parameter, including built-in defaults.
    pub fn get(&self, name: &str) -> Result<crate::param::Value> {
        self.params.get(name)
    }

    /// The parameter names this build accepts.
    pub fn parameter_definitions(&self) -> &'static [crate::param::ParamDef] {
        crate::param::definitions()
    }

    /// Paints `job` and returns the report.
    ///
    /// # Errors
    ///
    /// Returns `E-poisoned` when a previous job on this engine returned an
    /// internal error, `E-reenter` when a callback calls back into the engine,
    /// `E-cancelled` when the token is already cancelled, `E-sandbox-config`
    /// when the job turns the sandbox off without permission, and `E-input`
    /// when the job has no inputs. Document and sink failures keep their own
    /// classes.
    ///
    /// Malformed input returns an error. It does not panic.
    pub fn run(&mut self, job: JobDesc) -> Result<JobReport> {
        if self.poisoned {
            return Err(internal("E-poisoned", "the engine is poisoned"));
        }
        if self.callback {
            return Err(usage("E-reenter", "re-entering an engine from a callback is a host error"));
        }
        job.cancel.check()?;
        let mut params = self.params.clone();
        params.overlay(&job.overlay);
        if params.name("sandbox")? == "off" && !job.allow_sandbox_off && !self.sandbox_off {
            return Err(usage(
                "E-sandbox-config",
                "sandbox = off requires an explicit command-line or API flag",
            ));
        }
        let mut policy = Policy::enforce();
        if params.name("sandbox")? == "off" {
            policy.mode = sandbox::Mode::Off;
        }
        for path in &job.read_extra {
            policy.read.push(Grant::parse(&path_text(path))?);
        }
        for path in &job.write_extra {
            policy.write.push(Grant::parse(&path_text(path))?);
        }
        let _temp = TempSpace::create()?;
        policy.read.push(_temp.grant());
        policy.write.push(_temp.grant());

        let mut report = JobReport::default();
        let secrets = params.secrets();
        let page_list = PageList::parse(&params.name("page-list").unwrap_or_else(|_| "all".into()))?;
        let copies = params.int("copies")?.max(1) as u32;
        if params.int("max-pages")? < 1 {
            return Err(limit("E-max-pages", "max-pages is exhausted"));
        }
        let mut loaded = Vec::new();
        for input in &job.inputs {
            loaded.push(load_input(input, &mut policy)?);
        }
        let mut host = JobHost {
            params: &params,
            policy: &policy,
            warnings: &mut report.warnings,
            stdout: &mut report.stdout,
            stderr: &mut report.stderr,
            pages: &mut report.pages,
            files: &mut report.files,
            cancel: &job.cancel,
            page_list: &page_list,
            copies,
            output: &job.output,
            sink: &job.sink,
            next_emit: 0,
            secrets: &secrets,
            tiff_pages: Vec::new(),
            pdf_pages: Vec::new(),
            pdf_vectors: Vec::new(),
            text_pages: Vec::new(),
            measure_pages: Vec::new(),
        };

        if loaded.is_empty() {
            return Err(usage("E-input", "at least one input is required"));
        }
        for (name, mut bytes) in loaded {
            host.cancel.check()?;
            let forced = match params.get_optional("language") {
                Some(v) => Some(detect::parse_language(v.as_name()?)?),
                None => None,
            };
            let mut lang = detect::detect(&bytes, forced, params.bool("text-input")?)?;
            if forced.is_none() {
                if let Some((pjl_lang, offset)) = detect::pjl_split(&bytes) {
                    lang = pjl_lang;
                    bytes = bytes[offset..].to_vec();
                }
            }
            dispatch(&name, &bytes, lang, &mut host).map_err(|err| {
                if err.class == crate::error::Class::Internal {
                    self.poisoned = true;
                }
                err
            })?;
        }
        host.flush_tiff()?;
        host.flush_pdf()?;
        host.flush_text()?;
        host.flush_measure()?;
        report.pages_emitted = host.next_emit;
        Ok(report)
    }
}

fn path_text(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    if path.is_dir() && !text.ends_with('/') && !text.ends_with('\\') {
        text.push('/');
    }
    text
}

fn load_input(input: &Input, policy: &mut Policy) -> Result<(String, Vec<u8>)> {
    match input {
        Input::Bytes { name, data } => Ok((name.clone(), data.clone())),
        Input::Path(path) => {
            policy.read.push(Grant::parse(&path.to_string_lossy())?);
            let canon = policy.check_read(path)?;
            let data = fs::read(&canon).map_err(|err| crate::error::io("E-io", err.to_string()))?;
            Ok((path.display().to_string(), data))
        }
    }
}

fn dispatch(name: &str, bytes: &[u8], lang: Language, host: &mut JobHost<'_>) -> Result<()> {
    let _ = name;
    match lang {
        Language::PostScript | Language::Eps => run_ps(bytes, lang == Language::Eps, host),
        Language::Pdf => pdf::run(bytes, host),
        Language::Text => text::run(bytes, host),
        Language::Png => run_png(bytes, host),
        Language::Pcl5 => run_pcl(bytes, host),
        Language::Jpeg => run_jpeg(bytes, host),
        Language::Tiff => run_tiff(bytes, host),
        Language::PclXl => run_pclxl(bytes, host),
        Language::Xps => run_xps(bytes, host),
    }
}

fn run_ps(bytes: &[u8], eps: bool, host: &mut JobHost<'_>) -> Result<()> {
    host.page_list.validate_streaming()?;
    let (mut w, mut h) = media_points(host)?;
    let mut shift = (0.0, 0.0);
    if eps {
        if let Some((llx, lly, urx, ury)) = detect::eps_bounding_box(bytes)? {
            if !host.fixed_media() && !host.fit_page().0 {
                w = (urx - llx).abs().max(1.0);
                h = (ury - lly).abs().max(1.0);
            }
            shift = (-llx, -lly);
        } else if host.params.bool("strict")? {
            return Err(crate::error::language("E-eps-box", "EPS bounding box is missing"));
        } else {
            host.warn(Warning::new("W-eps-box-trailer", "EPS bounding box was not in the header"));
        }
    }
    let mut canvas = open_canvas(w, h, host)?;
    if shift != (0.0, 0.0) {
        canvas.concat(Matrix::translate(shift.0, shift.1));
    }
    let empty = host.params.bool("eps-empty-page")?;
    ps::run(bytes, &mut canvas, host, eps, empty)
}

fn run_jpeg(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    let decoded = crate::jpeg::decode(bytes, host.memory_cap())?;
    if decoded.cmyk {
        host.warn(crate::warning::Warning::new(
            "W-jpeg-cmyk",
            "CMYK JPEG was painted as device CMYK",
        ));
    }
    let points_w = decoded.raster.width as f64 * 72.0 / decoded.dpi_x;
    let points_h = decoded.raster.height as f64 * 72.0 / decoded.dpi_y;
    let (dpi_x, dpi_y) = host.resolution()?;
    let wpx = crate::geometry::points_to_pixels(points_w, dpi_x)?;
    let hpx = crate::geometry::points_to_pixels(points_h, dpi_y)?;
    crate::limits::check_raster_bytes(wpx, hpx, 4, host.memory_cap())?;
    let mut canvas = Canvas::new(wpx, hpx, dpi_x, dpi_y, host.transparent()?)?;
    let sx = points_w / decoded.raster.width as f64;
    let sy = points_h / decoded.raster.height as f64;
    // File row 0 is the top. Image space y points up, so flip it.
    let flip = Matrix {
        a: sx,
        b: 0.0,
        c: 0.0,
        d: -sy,
        e: 0.0,
        f: points_h,
    };
    canvas.fill_image(
        decoded.raster.width,
        decoded.raster.height,
        4,
        decoded.raster.rgba,
        flip,
        false,
    )?;
    host.emit_raster(canvas.rasterize(0)?, 1)
}

fn run_tiff(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    let pages = crate::tiff::decode_pages(bytes)?;
    let selected = host.page_list.random_access(pages.len() as u32)?;
    for source in selected {
        let page = &pages[source as usize - 1];
        let points_w = page.width as f64;
        let points_h = page.height as f64;
        let (dpi_x, dpi_y) = host.resolution()?;
        let wpx = crate::geometry::points_to_pixels(points_w, dpi_x)?;
        let hpx = crate::geometry::points_to_pixels(points_h, dpi_y)?;
        let mut canvas = Canvas::new(wpx, hpx, dpi_x, dpi_y, host.transparent()?)?;
        let flip = Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            e: 0.0,
            f: points_h,
        };
        canvas.fill_image(page.width, page.height, 4, page.rgba.clone(), flip, false)?;
        host.emit_raster(canvas.rasterize(0)?, source)?;
    }
    Ok(())
}

fn run_xps(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    let pages = crate::xps::load(bytes)?;
    let selected = host.page_list.random_access(pages.len() as u32)?;
    for source in selected {
        let page = &pages[source as usize - 1];
        let points_w = page.width_dip * 72.0 / 96.0;
        let points_h = page.height_dip * 72.0 / 96.0;
        let (dpi_x, dpi_y) = host.resolution()?;
        let wpx = crate::geometry::points_to_pixels(points_w, dpi_x)?;
        let hpx = crate::geometry::points_to_pixels(points_h, dpi_y)?;
        let mut canvas = Canvas::new(wpx, hpx, dpi_x, dpi_y, host.transparent()?)?;
        crate::xps::paint(page, &mut canvas)?;
        host.emit_raster(canvas.rasterize(0)?, source)?;
    }
    Ok(())
}

fn run_pclxl(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    host.page_list.validate_streaming()?;
    pclxl::run(bytes, host)
}

fn run_png(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    let image = sink::decode_png(bytes)?;
    let mut canvas = Canvas::new(image.width, image.height, 72.0, 72.0, host.transparent()?)?;
    canvas.fill_image(
        image.width,
        image.height,
        4,
        image.rgba,
        Matrix::identity(),
        false,
    )?;
    host.emit_raster(canvas.rasterize(0)?, 1)
}

fn run_pcl(bytes: &[u8], host: &mut JobHost<'_>) -> Result<()> {
    host.page_list.validate_streaming()?;
    let (w, h) = media_points(host)?;
    let mut canvas = open_canvas(w, h, host)?;
    canvas.set_fill_gray(0.0);
    canvas.set_font_size(12.0);
    let mut text = String::new();
    let mut i = 0;
    let mut page = 1u32;
    let flush = |text: &mut String, canvas: &mut Canvas, y: &mut f64| -> Result<()> {
        if !text.is_empty() {
            canvas.move_to(36.0, *y)?;
            canvas.show_text(text)?;
            text.clear();
            *y -= 14.0;
        }
        Ok(())
    };
    let mut y = h - 48.0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x0c {
            flush(&mut text, &mut canvas, &mut y)?;
            if host.page_list.selects_streaming(page) {
                host.emit_raster(canvas.rasterize(0)?, page)?;
            }
            canvas.erase_page();
            page += 1;
            y = h - 48.0;
            i += 1;
            continue;
        }
        if b == 0x1b {
            i += 1;
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'\n' || b == b'\r' {
            flush(&mut text, &mut canvas, &mut y)?;
        } else if (32..127).contains(&b) {
            text.push(b as char);
        }
        i += 1;
    }
    flush(&mut text, &mut canvas, &mut y)?;
    if canvas.marked && host.page_list.selects_streaming(page) {
        host.emit_raster(canvas.rasterize(0)?, page)?;
    }
    Ok(())
}

fn media_points(host: &JobHost<'_>) -> Result<(f64, f64)> {
    if let Some(Value::List(items)) = host.params.get_optional("media-size") {
        if host.params.contains("media-size") && items.len() == 2 {
            return Ok((items[0].as_real()?, items[1].as_real()?));
        }
    }
    let name = host.params.name("paper")?;
    let size = geometry::orient(geometry::paper_size(&name)?, &host.params.name("orientation")?)?;
    Ok((size.width, size.height))
}

fn open_canvas(w: f64, h: f64, host: &JobHost<'_>) -> Result<Canvas> {
    let (dpi_x, dpi_y) = host.resolution()?;
    let px = geometry::points_to_pixels(w, dpi_x)?;
    let py = geometry::points_to_pixels(h, dpi_y)?;
    crate::limits::check_raster_bytes(px, py, 4, host.memory_cap())?;
    Canvas::new(px, py, dpi_x, dpi_y, host.transparent()?)
}

struct JobHost<'a> {
    params: &'a Store,
    policy: &'a Policy,
    warnings: &'a mut Vec<Warning>,
    stdout: &'a mut Vec<u8>,
    stderr: &'a mut Vec<String>,
    pages: &'a mut Vec<MemoryPage>,
    files: &'a mut Vec<PathBuf>,
    cancel: &'a CancelToken,
    page_list: &'a PageList,
    copies: u32,
    output: &'a OutputDest,
    sink: &'a str,
    next_emit: u32,
    secrets: &'a [Vec<u8>],
    tiff_pages: Vec<crate::graphics::Raster>,
    pdf_pages: Vec<crate::graphics::Raster>,
    pdf_vectors: Vec<Option<crate::graphics::PageRecording>>,
    text_pages: Vec<String>,
    measure_pages: Vec<String>,
}

impl JobHost<'_> {
    fn resolution(&self) -> Result<(f64, f64)> {
        self.params.resolution()
    }

    fn transparent(&self) -> Result<bool> {
        self.params.bool("transparent-page")
    }

    fn memory_cap(&self) -> u64 {
        self.params.int("max-memory").unwrap_or(crate::limits::DEFAULT_MAX_MEMORY as i64).max(0) as u64
    }

    fn fixed_media(&self) -> bool {
        self.params.bool("fixed-media").unwrap_or(false)
    }

    fn fit_page(&self) -> (bool, bool) {
        (
            self.params.bool("fit-page").unwrap_or(false),
            self.params.bool("fit-page-upscale").unwrap_or(false),
        )
    }

    fn warn(&mut self, warning: Warning) {
        let clean = scrub(&warning.message, self.secrets);
        self.stderr.push(format!("{}: {clean}", warning.code));
        let mut warning = warning;
        warning.message = clean;
        self.warnings.push(warning);
    }

    fn emit_raster(&mut self, raster: crate::graphics::Raster, source: u32) -> Result<()> {
        self.emit_painted(raster, &[], source, None)
    }

    fn emit_painted(
        &mut self,
        raster: crate::graphics::Raster,
        runs: &[crate::graphics::TextRun],
        source: u32,
        vectors: Option<crate::graphics::PageRecording>,
    ) -> Result<()> {
        self.cancel.check()?;
        if self.next_emit >= self.params.int("max-pages")? as u32 {
            return Err(limit("E-max-pages", "max-pages was hit"));
        }
        if self.sink == "bbox" || self.sink == "ink" {
            let (dpi_x, dpi_y) = self.resolution()?;
            for _ in 0..self.copies {
                self.next_emit += 1;
                let line = if self.sink == "bbox" {
                    bbox_line(self.next_emit, source, &raster, dpi_x, dpi_y)
                } else {
                    ink_line(self.next_emit, source, &raster)
                };
                self.measure_pages.push(line);
            }
            return Ok(());
        }
        if self.sink == "text" {
            let raw = self.params.name("text-layout")? == "raw";
            let page = crate::graphics::layout_text(runs, raw);
            for _ in 0..self.copies {
                self.next_emit += 1;
                self.text_pages.push(page.clone());
            }
            return Ok(());
        }
        let format = PixelFormat::parse(&self.params.name("pixel-format")?)?;
        let level = self.params.int("png-level")?.clamp(0, 9) as u32;
        let ascii = self.params.bool("pnm-ascii")?;
        if self.sink == "pdf" {
            for _ in 0..self.copies {
                self.next_emit += 1;
                self.pdf_pages.push(raster.clone());
                self.pdf_vectors.push(vectors.clone());
            }
            return Ok(());
        }
        if self.sink == "tiff" && self.params.bool("multi-page")? {
            for _ in 0..self.copies {
                self.next_emit += 1;
                self.tiff_pages.push(raster.clone());
            }
            return Ok(());
        }
        for _ in 0..self.copies {
            self.next_emit += 1;
            let quality = self.params.int("jpeg-quality")?.clamp(1, 100) as u8;
            let progressive = self.params.bool("jpeg-progressive")?;
            let bytes = sink::encode(self.sink, &raster, format, level, ascii, quality, progressive)?;
            match self.output {
                OutputDest::Memory => {
                    self.pages.push(MemoryPage {
                        index: self.next_emit,
                        source,
                        width: raster.width,
                        height: raster.height,
                        png: bytes,
                        rgba: raster.rgba.clone(),
                    });
                }
                OutputDest::Template(template) => {
                    if self.sink == "display" {
                        self.stderr.push(format!(
                            "page {} source {} {}x{}",
                            self.next_emit, source, raster.width, raster.height
                        ));
                        continue;
                    }
                    if self.next_emit > 1 && !output_name::has_page_field(template) {
                        return Err(usage(
                            "E-output-name",
                            "the output template has no {page} field and the sink writes one file per page",
                        ));
                    }
                    let ExpandedName { stdout, path } = output_name::expand(template, self.next_emit, Some(source))?;
                    if stdout {
                        self.stdout.extend_from_slice(&bytes);
                    } else {
                        let path = PathBuf::from(path);
                        self.policy.check_write(&path)?;
                        if let Some(parent) = path.parent() {
                            if !parent.as_os_str().is_empty() {
                                let _ = fs::create_dir_all(parent);
                            }
                        }
                        fs::write(&path, &bytes).map_err(|err| crate::error::io("E-io", err.to_string()))?;
                        self.files.push(path);
                    }
                }
            }
        }
        Ok(())
    }

    fn flush_measure(&mut self) -> Result<()> {
        if self.measure_pages.is_empty() {
            return Ok(());
        }
        let bytes = self.measure_pages.join("").into_bytes();
        self.write_document(bytes, 0, 0, Vec::new(), "W-measure-page-field")
    }

    fn flush_text(&mut self) -> Result<()> {
        if self.text_pages.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::new();
        if self.params.bool("text-bom")? {
            bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        for (index, page) in self.text_pages.iter().enumerate() {
            if index > 0 {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(page.as_bytes());
        }
        self.write_document(bytes, 0, 0, Vec::new(), "W-text-page-field")
    }

    fn flush_pdf(&mut self) -> Result<()> {
        if self.pdf_pages.is_empty() {
            return Ok(());
        }
        let (dpi_x, dpi_y) = self.resolution()?;
        let mixed: Vec<crate::pdf_out::PdfPaint> = self
            .pdf_pages
            .iter()
            .zip(self.pdf_vectors.iter())
            .map(|(raster, vectors)| crate::pdf_out::PdfPaint {
                raster,
                vectors: vectors.as_ref(),
            })
            .collect();
        let (bytes, flattened) = crate::pdf_out::encode_mixed(&mixed, dpi_x, dpi_y)?;
        if flattened {
            self.warn(crate::warning::Warning::new(
                "W-vector-fallback",
                "other: the pdf sink flattened the page to an image",
            ));
        }
        self.write_document(bytes, self.pdf_pages[0].width, self.pdf_pages[0].height, self.pdf_pages[0].rgba.clone(), "W-pdf-page-field")
    }

    fn write_document(&mut self, bytes: Vec<u8>, width: u32, height: u32, rgba: Vec<u8>, page_warning: &'static str) -> Result<()> {
        match self.output {
            OutputDest::Memory => {
                self.pages.push(MemoryPage {
                    index: 1,
                    source: 1,
                    width,
                    height,
                    png: bytes,
                    rgba,
                });
            }
            OutputDest::Template(template) => {
                if output_name::has_page_field(template) && template != "-" && !template.starts_with('%') {
                    self.warn(crate::warning::Warning::new(
                        page_warning,
                        "this document sink ignores {page} in the output template",
                    ));
                }
                let ExpandedName { stdout, path } = output_name::expand(template, 1, Some(1))?;
                if stdout {
                    self.stdout.extend_from_slice(&bytes);
                } else {
                    let path = PathBuf::from(path);
                    self.policy.check_write(&path)?;
                    if let Some(parent) = path.parent() {
                        if !parent.as_os_str().is_empty() {
                            let _ = fs::create_dir_all(parent);
                        }
                    }
                    fs::write(&path, &bytes).map_err(|err| crate::error::io("E-io", err.to_string()))?;
                    self.files.push(path);
                }
            }
        }
        Ok(())
    }

    fn flush_tiff(&mut self) -> Result<()> {
        if self.tiff_pages.is_empty() {
            return Ok(());
        }
        let deflate = self.params.name("tiff-compression")? != "none";
        let gray = self.params.name("pixel-format")? == "gray";
        let bytes = crate::tiff::encode_pages(&self.tiff_pages, deflate, gray)?;
        let width = self.tiff_pages[0].width;
        let height = self.tiff_pages[0].height;
        let rgba = self.tiff_pages[0].rgba.clone();
        match self.output {
            OutputDest::Memory => {
                self.pages.push(MemoryPage {
                    index: 1,
                    source: 1,
                    width,
                    height,
                    png: bytes,
                    rgba,
                });
            }
            OutputDest::Template(template) => {
                if output_name::has_page_field(template) && template != "-" && !template.starts_with('%') {
                    self.warn(crate::warning::Warning::new(
                        "W-tiff-page-field",
                        "multi-page tiff ignores {page} in the output template",
                    ));
                }
                let ExpandedName { stdout, path } = output_name::expand(template, 1, Some(1))?;
                if stdout {
                    self.stdout.extend_from_slice(&bytes);
                } else {
                    let path = PathBuf::from(path);
                    self.policy.check_write(&path)?;
                    if let Some(parent) = path.parent() {
                        if !parent.as_os_str().is_empty() {
                            let _ = fs::create_dir_all(parent);
                        }
                    }
                    fs::write(&path, &bytes).map_err(|err| crate::error::io("E-io", err.to_string()))?;
                    self.files.push(path);
                }
            }
        }
        Ok(())
    }
}

impl pclxl::Host for JobHost<'_> {
    fn emit(&mut self, canvas: &Canvas, source_page: u32) -> Result<()> {
        let runs = canvas.text_runs().to_vec();
        let vectors = canvas.recording();
        self.emit_painted(canvas.rasterize(0)?, &runs, source_page, Some(vectors))
    }
    fn should_paint(&self, source_page: u32) -> bool {
        self.page_list.selects_streaming(source_page)
    }
    fn warn(&mut self, warning: Warning) {
        JobHost::warn(self, warning);
    }
    fn strict(&self) -> bool {
        self.params.bool("strict").unwrap_or(false)
    }
    fn resolution(&self) -> (f64, f64) {
        JobHost::resolution(self).unwrap_or((72.0, 72.0))
    }
    fn transparent(&self) -> bool {
        JobHost::transparent(self).unwrap_or(false)
    }
}

impl ps::Host for JobHost<'_> {
    fn emit(&mut self, canvas: &Canvas, source_page: u32) -> Result<()> {
        let band = self.params.int("band-height")?.max(0) as u32;
        let runs = canvas.text_runs().to_vec();
        let vectors = canvas.recording();
        self.emit_painted(canvas.rasterize(band)?, &runs, source_page, Some(vectors))
    }
    fn should_paint(&self, source_page: u32) -> bool {
        self.page_list.selects_streaming(source_page)
    }
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let canon = self.policy.check_read(Path::new(path))?;
        fs::read(canon).map_err(|err| crate::error::io("E-io", err.to_string()))
    }
    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        let canon = self.policy.check_write(Path::new(path))?;
        fs::write(canon, bytes).map_err(|err| crate::error::io("E-io", err.to_string()))
    }
    fn stdout(&mut self, bytes: &[u8]) -> Result<()> {
        self.stdout.extend_from_slice(bytes);
        Ok(())
    }
    fn warn(&mut self, warning: Warning) {
        JobHost::warn(self, warning);
    }
    fn cancelled(&self) -> Result<()> {
        self.cancel.check()
    }
}

impl pdf::Host for JobHost<'_> {
    fn resolution(&self) -> (f64, f64) {
        JobHost::resolution(self).unwrap_or((72.0, 72.0))
    }
    fn job_media(&self) -> Option<(f64, f64)> {
        media_points(self).ok()
    }
    fn fixed_media(&self) -> bool {
        JobHost::fixed_media(self)
    }
    fn fit_page(&self) -> (bool, bool) {
        JobHost::fit_page(self)
    }
    fn transparent(&self) -> bool {
        JobHost::transparent(self).unwrap_or(false)
    }
    fn repair(&self) -> bool {
        self.params.bool("repair").unwrap_or(true)
    }
    fn memory_cap(&self) -> u64 {
        JobHost::memory_cap(self)
    }
    fn selected(&self, count: u32) -> Result<Vec<u32>> {
        self.page_list.random_access(count)
    }
    fn emit(&mut self, canvas: Canvas, source: u32) -> Result<()> {
        let runs = canvas.text_runs().to_vec();
        let vectors = canvas.recording();
        self.emit_painted(canvas.rasterize(0)?, &runs, source, Some(vectors))
    }
    fn warn(&mut self, warning: Warning) {
        JobHost::warn(self, warning);
    }
    fn password(&self) -> Option<&[u8]> {
        self.secrets.first().map(|s| s.as_slice())
    }
}

impl text::Host for JobHost<'_> {
    fn media(&self) -> (f64, f64) {
        media_points(self).unwrap_or((612.0, 792.0))
    }
    fn resolution(&self) -> (f64, f64) {
        JobHost::resolution(self).unwrap_or((72.0, 72.0))
    }
    fn margin(&self) -> f64 {
        self.params.real("text-margin").unwrap_or(36.0)
    }
    fn size(&self) -> f64 {
        self.params.real("text-size").unwrap_or(10.0)
    }
    fn wrap(&self) -> bool {
        self.params.bool("text-wrap").unwrap_or(true)
    }
    fn transparent(&self) -> bool {
        JobHost::transparent(self).unwrap_or(false)
    }
    fn memory_cap(&self) -> u64 {
        JobHost::memory_cap(self)
    }
    fn should_paint(&self, source_page: u32) -> bool {
        self.page_list.selects_streaming(source_page)
    }
    fn emit(&mut self, canvas: Canvas, source: u32) -> Result<()> {
        let runs = canvas.text_runs().to_vec();
        let vectors = canvas.recording();
        self.emit_painted(canvas.rasterize(0)?, &runs, source, Some(vectors))
    }
    fn warn(&mut self, warning: Warning) {
        JobHost::warn(self, warning);
    }
}

fn bbox_line(page: u32, source: u32, raster: &crate::graphics::Raster, dpi_x: f64, dpi_y: f64) -> String {
    let scale_x = 72.0 / dpi_x;
    let scale_y = 72.0 / dpi_y;
    let mut min_x = raster.width;
    let mut min_y = raster.height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;
    for y_top in 0..raster.height {
        for x in 0..raster.width {
            let px = raster.pixel(x, y_top);
            if px[3] == 0 || px == [255, 255, 255, 255] {
                continue;
            }
            any = true;
            let y_bottom = raster.height - 1 - y_top;
            min_x = min_x.min(x);
            max_x = max_x.max(x + 1);
            min_y = min_y.min(y_bottom);
            max_y = max_y.max(y_bottom + 1);
        }
    }
    if !any {
        return format!("{page} {source} 0 0 0 0 empty=true\n");
    }
    format!(
        "{page} {source} {:.3} {:.3} {:.3} {:.3}\n",
        min_x as f64 * scale_x,
        min_y as f64 * scale_y,
        max_x as f64 * scale_x,
        max_y as f64 * scale_y
    )
}

fn ink_line(page: u32, source: u32, raster: &crate::graphics::Raster) -> String {
    let pixels = (raster.width as f64) * (raster.height as f64);
    let mut sum = [0.0; 4];
    let mut cover = [0.0; 4];
    for y in 0..raster.height {
        for x in 0..raster.width {
            let px = raster.pixel(x, y);
            let r = px[0] as f64 / 255.0;
            let g = px[1] as f64 / 255.0;
            let b = px[2] as f64 / 255.0;
            let mut c = 1.0 - r;
            let mut m = 1.0 - g;
            let mut yv = 1.0 - b;
            let k = c.min(m).min(yv);
            c -= k;
            m -= k;
            yv -= k;
            for (index, channel) in [c, m, yv, k].into_iter().enumerate() {
                sum[index] += channel;
                if channel > 0.01 {
                    cover[index] += 1.0;
                }
            }
        }
    }
    let mut out = format!("page {page} {source}\n");
    for (index, name) in ["C", "M", "Y", "K"].into_iter().enumerate() {
        let coverage = if pixels == 0.0 { 0.0 } else { cover[index] / pixels };
        let tint = if cover[index] == 0.0 { 0.0 } else { sum[index] / cover[index] };
        out.push_str(&format!("{name} {coverage:.4} {tint:.4}\n"));
    }
    out
}

pub(crate) fn scrub(message: &str, secrets: &[Vec<u8>]) -> String {
    let mut out = message.to_string();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(secret) {
            if !text.is_empty() {
                out = out.replace(text, "[redacted]");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Class;

    #[test]
    fn debug_hides_password_and_mcp_token() {
        let mut job = JobDesc::default();
        job.overlay
            .set("password", crate::param::Value::Bytes(b"secret-token".to_vec()))
            .unwrap();
        let rendered = format!("{job:?}");
        assert!(!rendered.contains("secret-token"));
        assert!(rendered.contains("redacted"));

        let mut builder = Engine::builder();
        builder
            .apply_mcp_config(
                "[server demo]\ntransport = stdio\ncommand = /bin/echo\ntoken = super-secret-token\n",
            )
            .unwrap();
        let rendered = format!("{builder:?}");
        assert!(!rendered.contains("super-secret-token"));
        let engine = builder.build();
        let rendered = format!("{engine:?}");
        assert!(!rendered.contains("super-secret-token"));
    }

    fn square_job(source: &str) -> JobDesc {
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "mem".into(), data: source.as_bytes().to_vec() });
        job.overlay.set_text("media-size", "72,72").unwrap();
        job.overlay.set_text("resolution", "72").unwrap();
        job
    }

    #[test]
    fn covers_engine() {
        crate::covers!(
            "FG02-REQ-001",
            "FG02-REQ-002",
            "FG02-REQ-006",
            "FG02-REQ-007",
            "FG02-REQ-009",
            "FG04-REQ-001",
            "FG06-REQ-001",
            "FG10-REQ-009",
            "FG19-REQ-001",
            "FG19-REQ-004",
            "FG19-REQ-006",
            "SHR-004",
            "SHR-008",
            "SHR-010"
        );
    }

    #[test]
    fn postscript_red_square_is_byte_stable() {
        let mut engine = Engine::builder().build();
        let report = engine
            .run(square_job("%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(report.pages.len(), 1);
        assert_eq!(report.pages[0].width, 72);
        assert!(report.pages[0].rgba.chunks(4).all(|p| p == [255, 0, 0, 255]));
        let again = engine
            .run(square_job("%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n"))
            .unwrap();
        assert_eq!(report.pages[0].png, again.pages[0].png);
    }

    #[test]
    fn pdf_red_square() {
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "a.pdf".into(), data: pdf::sample_square() });
        job.overlay.set_text("resolution", "72").unwrap();
        let report = engine.run(job).unwrap();
        assert_eq!(report.pages[0].width, 72);
        assert_eq!(report.pages[0].rgba[0], 255);
        assert_eq!(report.pages[0].rgba[1], 0);
    }

    #[test]
    fn jpeg_input_paints_a_page() {
        let raster = crate::graphics::Raster {
            width: 8,
            height: 8,
            rgba: vec![255, 0, 0, 255].repeat(64),
        };
        let bytes = crate::jpeg::encode(&raster, 90, false, false).unwrap();
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "a.jpg".into(), data: bytes.clone() });
        job.sink = "jpeg".into();
        let report = engine.run(job).unwrap();
        assert_eq!(report.pages.len(), 1);
        assert_eq!(report.pages[0].width, 8);
        assert!(report.pages[0].rgba[0] > 200);
        let again = engine.run({
            let mut job = JobDesc::default();
            job.inputs.push(Input::Bytes { name: "a.jpg".into(), data: bytes });
            job.sink = "jpeg".into();
            job
        }).unwrap();
        assert_eq!(report.pages[0].png, again.pages[0].png);
    }

    #[test]
    fn tiff_page_list_selects_the_second_page() {
        let red = crate::graphics::Raster {
            width: 4,
            height: 4,
            rgba: vec![255, 0, 0, 255].repeat(16),
        };
        let blue = crate::graphics::Raster {
            width: 4,
            height: 4,
            rgba: vec![0, 0, 255, 255].repeat(16),
        };
        let bytes = crate::tiff::encode_pages(&[red, blue], false, false).unwrap();
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "a.tif".into(), data: bytes });
        job.overlay.set_text("page-list", "2").unwrap();
        job.overlay.set_text("resolution", "72").unwrap();
        let report = engine.run(job).unwrap();
        assert_eq!(report.pages.len(), 1);
        assert_eq!(report.pages[0].source, 2);
        assert_eq!(report.pages[0].rgba[2], 255);
        assert_eq!(report.pages[0].rgba[0], 0);
    }

    #[test]
    fn bbox_and_ink_measure_a_cyan_square() {
        crate::covers!("FG28-REQ-001", "FG28-REQ-002");
        let program = "%!PS\n0 1 1 setrgbcolor 0 0 72 72 rectfill showpage\n";
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "box.ps".into(), data: program.as_bytes().to_vec() });
        job.overlay.set_text("resolution", "72").unwrap();
        job.sink = "bbox".into();
        let report = engine.run(job).unwrap();
        let text = String::from_utf8(report.pages[0].png.clone()).unwrap();
        assert!(text.starts_with("1 1 0.000 0.000 72.000 72.000"), "{text}");
        let mut ink_job = JobDesc::default();
        ink_job.inputs.push(Input::Bytes { name: "box.ps".into(), data: program.as_bytes().to_vec() });
        ink_job.overlay.set_text("resolution", "72").unwrap();
        ink_job.sink = "ink".into();
        let ink = engine.run(ink_job).unwrap();
        let body = String::from_utf8(ink.pages[0].png.clone()).unwrap();
        let cyan = body.lines().find(|line| line.starts_with("C ")).unwrap();
        let coverage: f64 = cyan.split_whitespace().nth(1).unwrap().parse().unwrap();
        let tint: f64 = cyan.split_whitespace().nth(2).unwrap().parse().unwrap();
        let expected = (72.0 * 72.0) / (612.0 * 792.0);
        assert!((coverage - expected).abs() < 0.01, "{coverage} vs {expected}");
        assert!((tint - 1.0).abs() < 0.01, "{tint}");
        let empty = "%!PS\nshowpage\n";
        let mut empty_job = JobDesc::default();
        empty_job.inputs.push(Input::Bytes { name: "empty.ps".into(), data: empty.as_bytes().to_vec() });
        empty_job.overlay.set_text("resolution", "72").unwrap();
        empty_job.sink = "bbox".into();
        let empty_report = engine.run(empty_job).unwrap();
        let empty_text = String::from_utf8(empty_report.pages[0].png.clone()).unwrap();
        assert!(empty_text.contains("empty=true"), "{empty_text}");
    }

    #[test]
    fn text_sink_reads_top_to_bottom() {
        crate::covers!("FG16-REQ-013", "FG14-REQ-010");
        let mut engine = Engine::builder().build();
        let program = "%!PS\n/Courier findfont 12 scalefont setfont 10 20 moveto (Low) show 10 50 moveto (High) show showpage\n";
        let mut job = square_job(program);
        job.sink = "text".into();
        let report = engine.run(job).unwrap();
        let text = String::from_utf8(report.pages[0].png.clone()).unwrap();
        assert_eq!(text, "High\nLow");
        let mut raw = square_job(program);
        raw.sink = "text".into();
        raw.overlay.set_text("text-layout", "raw").unwrap();
        let report = engine.run(raw).unwrap();
        assert_eq!(String::from_utf8(report.pages[0].png.clone()).unwrap(), "LowHigh");
    }

    #[test]
    fn pdf_sink_embeds_the_painted_page() {
        let mut engine = Engine::builder().build();
        let mut job = square_job("%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n");
        job.sink = "pdf".into();
        let report = engine.run(job).unwrap();
        assert!(report.pages[0].png.starts_with(b"%PDF-1.7"));
        assert!(report.warnings.iter().all(|warning| warning.code != "W-vector-fallback"));
        let text = String::from_utf8_lossy(&report.pages[0].png);
        assert!(text.contains("rg"), "{text}");
        assert!(text.contains(" f\n") || text.contains("\nf\n"), "{text}");
    }

    #[test]
    fn text_puts_ink_on_the_page() {
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "a.txt".into(), data: b"Hello\n".to_vec() });
        job.overlay.set_text("media-size", "200,200").unwrap();
        job.overlay.set_text("resolution", "72").unwrap();
        let report = engine.run(job).unwrap();
        assert_eq!(report.pages.len(), 1);
        assert!(report.pages[0].rgba.chunks(4).any(|p| p[..3] != [255, 255, 255]));
    }

    #[test]
    fn document_cannot_read_a_sentinel() {
        let dir = std::env::temp_dir().join(format!("postscribe-sentinel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("secret");
        fs::write(&sentinel, b"top").unwrap();
        let mut engine = Engine::builder().build();
        let program = format!("%!PS\n({sentinel}) (r) file\n", sentinel = sentinel.display());
        let err = engine.run(square_job(&program)).unwrap_err();
        assert_eq!(err.class, Class::Security, "{err}");
        assert_eq!(fs::read(&sentinel).unwrap(), b"top");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logs_do_not_echo_a_password() {
        let message = scrub("rejected password s3cret-token", &[b"s3cret-token".to_vec()]);
        assert!(!message.contains("s3cret-token"));
        assert!(message.contains("[redacted]"));
    }

    #[test]
    fn huge_image_fails_before_allocation() {
        let err = crate::limits::check_raster_bytes(1_000_000, 1_000_000, 3, crate::limits::DEFAULT_MAX_MEMORY).unwrap_err();
        assert_eq!(err.class, Class::Limit);
    }

    #[test]
    fn two_engines_do_not_share_results() {
        let mut a = Engine::builder().build();
        let mut b = Engine::builder().build();
        let red = a.run(square_job("%!PS\n1 0 0 setrgbcolor 0 0 72 72 rectfill showpage\n")).unwrap();
        let blue = b.run(square_job("%!PS\n0 0 1 setrgbcolor 0 0 72 72 rectfill showpage\n")).unwrap();
        assert_eq!(red.pages[0].rgba[2], 0);
        assert_eq!(blue.pages[0].rgba[2], 255);
    }

    #[test]
    fn a_document_cannot_open_an_mcp_session() {
        let mut builder = Engine::builder();
        builder
            .apply_mcp_config("[server demo]\ntransport = stdio\ncommand = /bin/echo\ntoken = super-secret-token\n")
            .unwrap();
        let mut engine = builder.build();
        let report = engine
            .run(square_job("%!PS\n(demo super-secret-token) print\nshowpage\n"))
            .unwrap();
        assert_eq!(engine.mcp_connections(), 0);
        assert!(report.stdout.windows(4).any(|w| w == b"demo"));
        let listed = format!("{:?}", engine.mcp_list_servers());
        assert!(!listed.contains("super-secret-token"));
    }

    #[test]
    fn forced_postscript_does_not_switch_to_pdf() {
        let mut engine = Engine::builder().build();
        let mut job = JobDesc::default();
        job.inputs.push(Input::Bytes { name: "a.pdf".into(), data: pdf::sample_square() });
        job.overlay.set_text("language", "postscript").unwrap();
        let err = engine.run(job).unwrap_err();
        assert_eq!(err.class, Class::Language);
    }
}

//! SHR-013 floors. A build may allow more. Hitting a floor returns `limit`.

/// Operand or data stack depth.
pub const STACK_DEPTH: usize = 100_000;
/// Dictionary nesting.
pub const DICT_NESTING: usize = 500;
/// Graphics save depth.
pub const GSAVE_DEPTH: usize = 500;
/// Clip paths recorded before intersection is simplified. Further clips still apply.
pub const CLIP_RECORDED: usize = 256;
/// Elements in one path.
pub const PATH_ELEMENTS: usize = 5_000_000;
/// Stated page edge, in inches, before any UserUnit.
pub const MAX_PAGE_EDGE_INCHES: f64 = 200.0;
/// Content-stream or exec recursion.
pub const EXEC_DEPTH: usize = 5_000;
/// Name length in bytes.
pub const NAME_LENGTH: usize = 65_535;
/// Default job memory cap. The floor in the specification is 256 MiB.
pub const DEFAULT_MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Default runaway page cap.
pub const DEFAULT_MAX_PAGES: u32 = 100_000;
/// PDF page-tree node visit cap.
pub const PDF_NODE_VISIT_CAP: usize = 1_000_000;

pub fn page_edge_points() -> f64 {
    MAX_PAGE_EDGE_INCHES * 72.0
}

/// Refuse an image or page buffer before allocating it.
pub fn check_raster_bytes(width: u32, height: u32, channels: u32, cap: u64) -> crate::error::Result<()> {
    let bytes = (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(channels as u64))
        .ok_or_else(|| crate::error::limit("E-image-size", "pixel count overflow"))?;
    if bytes > cap {
        Err(crate::error::limit(
            "E-image-size",
            format!("image {width} by {height} exceeds the memory cap"),
        ))
    } else {
        Ok(())
    }
}

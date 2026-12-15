//! Postscribe reads page-description languages and paints them through one graphics model.
//!
//! The library is the source of behavior. Front ends paint into that model, and
//! sinks consume it. A document cannot choose the sandbox or open an MCP session.
//!
//! # Example
//!
//! ```
//! use postscribe::{Engine, Input, JobDesc};
//!
//! let mut job = JobDesc::default();
//! job.inputs.push(Input::Bytes {
//!     name: "page.ps".into(),
//!     data: b"%!PS\nshowpage\n".to_vec(),
//! });
//! let report = Engine::builder().build().run(job).expect("empty page");
//! assert_eq!(report.pages.len(), 1);
//! ```

#![forbid(unsafe_code)]

#[macro_export]
macro_rules! covers {
    ($($id:literal),+ $(,)?) => {{
        let _ids: &[&str] = &[$($id),+];
        let _ = _ids;
    }};
}

pub mod cli;
pub mod color;
pub mod detect;
pub mod engine;
pub mod error;
pub mod fonts;
pub mod geometry;
pub mod graphics;
pub mod jpeg;
pub mod limits;
pub mod matrix;
pub mod mcp;
pub mod output_name;
pub mod param;
pub mod pclxl;
pub mod pdf;
pub mod pdf_out;
pub mod ps;
pub mod sandbox;
pub mod sink;
pub mod text;
pub mod tiff;
pub mod trace;
pub mod warning;
pub mod xps;

pub use engine::{CancelToken, Engine, EngineBuilder, Input, JobDesc, JobReport, OutputDest};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SPEC_REVISION: &str = "postscribe-srs-1";

/// Feature groups compiled into this build. The catalog's review groups stay
/// until a later commit removes them.
pub const FEATURE_GROUPS: &[&str] = &[
    "FG-01", "FG-02", "FG-03", "FG-04", "FG-05", "FG-06", "FG-07", "FG-08", "FG-09", "FG-10",
    "FG-11", "FG-12", "FG-13", "FG-14", "FG-15", "FG-16", "FG-17", "FG-18", "FG-19", "FG-20",
    "FG-21", "FG-22", "FG-23", "FG-24", "FG-25", "FG-26", "FG-27", "FG-28", "FG-29", "FG-30",
];

/// Sinks this build can select. `display` is the default when no output path is set.
pub const SINKS: &[&str] = &[
    "png", "jpeg", "tiff", "tiff-fax", "bmp", "pnm", "raw", "display", "pdf", "ps", "text", "bbox", "ink",
];

pub const DEFAULT_SINK_WITH_OUTPUT: &str = "png";
pub const DEFAULT_SINK_WITHOUT_OUTPUT: &str = "display";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_file_matches_package() {
        let file = include_str!("../../../VERSION");
        assert_eq!(file.trim(), VERSION);
    }
}

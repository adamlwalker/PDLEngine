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
#![deny(missing_docs)]

/// Records requirement ids exercised by the enclosing test.
#[macro_export]
macro_rules! covers {
    ($($id:literal),+ $(,)?) => {{
        let _ids: &[&str] = &[$($id),+];
        let _ = _ids;
    }};
}

pub mod cli;
pub mod engine;
pub mod error;
pub mod fonts;

pub(crate) mod graphics;
pub(crate) mod sandbox;

pub(crate) mod color;
pub(crate) mod detect;
pub(crate) mod geometry;
pub(crate) mod jpeg;
pub(crate) mod limits;
pub(crate) mod matrix;
pub(crate) mod mcp;
pub(crate) mod output_name;
pub(crate) mod param;
pub(crate) mod pclxl;
pub(crate) mod pdf;
pub(crate) mod pdf_out;
pub(crate) mod ps;
pub(crate) mod sink;
pub(crate) mod text;
pub(crate) mod tiff;
pub(crate) mod trace;
pub(crate) mod warning;
pub(crate) mod xps;

pub use engine::{CancelToken, Engine, EngineBuilder, Input, JobDesc, JobReport, OutputDest};
pub use mcp::Json;
pub use param::{Kind, ParamDef, Scope, Store, Value};
pub use warning::Warning;

/// The package version, the same string as `VERSION` and `postscribe --version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The specification revision this build was written against.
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

/// Sink selected when the job sets an output path and no sink.
pub const DEFAULT_SINK_WITH_OUTPUT: &str = "png";
/// Sink selected when the job has no output path.
pub const DEFAULT_SINK_WITHOUT_OUTPUT: &str = "display";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_file_matches_package() {
        let file = include_str!("../../../VERSION");
        assert_eq!(file.trim(), VERSION);
    }

    #[test]
    fn public_types_implement_debug_and_error() {
        fn assert_debug<T: std::fmt::Debug>() {}
        fn assert_error<T: std::error::Error>() {}
        assert_debug::<CancelToken>();
        assert_debug::<Engine>();
        assert_debug::<EngineBuilder>();
        assert_debug::<Input>();
        assert_debug::<OutputDest>();
        assert_debug::<JobDesc>();
        assert_debug::<JobReport>();
        assert_debug::<engine::MemoryPage>();
        assert_debug::<error::Class>();
        assert_debug::<error::SourceLocation>();
        assert_debug::<error::Error>();
        assert_debug::<Warning>();
        assert_debug::<Store>();
        assert_debug::<Value>();
        assert_debug::<ParamDef>();
        assert_debug::<Kind>();
        assert_debug::<Scope>();
        assert_debug::<Json>();
        assert_error::<error::Error>();
    }
}

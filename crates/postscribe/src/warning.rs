//! SHR-005. Codes are part of the contract. Messages are not.

/// A warning from a job. Codes are stable. Messages are not.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// Stable code, such as `W-font-substituted`.
    pub code: &'static str,
    /// Human-readable detail. Do not match on this string.
    pub message: String,
    /// Input name, when the host supplied one.
    pub input: Option<String>,
    /// Byte offset in that input.
    pub offset: Option<u64>,
    /// Page number, when the warning belongs to one page.
    pub page: Option<u32>,
}

impl Warning {
    /// A warning with no location.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            input: None,
            offset: None,
            page: None,
        }
    }

    /// Attaches a page number.
    pub fn on_page(mut self, page: u32) -> Self {
        self.page = Some(page);
        self
    }
}

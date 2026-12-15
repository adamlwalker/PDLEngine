//! Failure classes from the shared model. The class is stable. The message is not.

use std::fmt;

/// SHR-004. Exit codes are the default process status for each class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// The invocation was rejected. Exit status 2.
    Usage,
    /// A requested feature is not in this build. Exit status 3.
    Unsupported,
    /// The sandbox refused the operation. Exit status 4.
    Security,
    /// A password is required or was rejected. Exit status 5.
    Password,
    /// The document is malformed or used a language error. Exit status 6.
    Language,
    /// A required resource is missing. Exit status 7.
    Resource,
    /// Reading or writing failed. Exit status 8.
    Io,
    /// A resource limit was hit. Exit status 9.
    Limit,
    /// The host cancelled the job. Exit status 10.
    Cancelled,
    /// The engine reached a state it does not recover from. Exit status 11.
    Internal,
}

impl Class {
    /// The process exit status for this class.
    pub fn exit_code(self) -> i32 {
        match self {
            Class::Usage => 2,
            Class::Unsupported => 3,
            Class::Security => 4,
            Class::Password => 5,
            Class::Language => 6,
            Class::Resource => 7,
            Class::Io => 8,
            Class::Limit => 9,
            Class::Cancelled => 10,
            Class::Internal => 11,
        }
    }

    /// The stable class name.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Usage => "usage",
            Class::Unsupported => "unsupported",
            Class::Security => "security",
            Class::Password => "password",
            Class::Language => "language",
            Class::Resource => "resource",
            Class::Io => "io",
            Class::Limit => "limit",
            Class::Cancelled => "cancelled",
            Class::Internal => "internal",
        }
    }
}

/// Where in an input a failure was noticed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// Input name, when the host supplied one.
    pub input: Option<String>,
    /// Byte offset in that input.
    pub offset: Option<u64>,
    /// Page number, when the failure belongs to one page.
    pub page: Option<u32>,
}

/// A failure from the engine. Codes are stable. Messages are not.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// The class that selects the process exit status.
    pub class: Class,
    /// Stable machine-readable code, such as `E-pdf-encrypt`.
    pub code: &'static str,
    /// Human-readable detail. Do not match on this string.
    pub message: String,
    /// Where the failure was noticed, when that is known.
    pub location: Option<SourceLocation>,
}

impl Error {
    /// Builds an error with no source location.
    pub fn new(class: Class, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            class,
            code,
            message: message.into(),
            location: None,
        }
    }

    /// Attaches a source location.
    pub fn at(mut self, location: SourceLocation) -> Self {
        self.location = Some(location);
        self
    }

    /// The process exit status for this error's class.
    pub fn exit_code(&self) -> i32 {
        self.class.exit_code()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

/// A [`Result`](std::result::Result) whose error is [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Builds a usage error.
pub fn usage(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Usage, code, message)
}

/// Builds an unsupported-feature error.
pub fn unsupported(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Unsupported, code, message)
}

/// Builds a sandbox error.
pub fn security(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Security, code, message)
}

/// Builds a password error.
pub fn password(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Password, code, message)
}

/// Builds a document-language error.
pub fn language(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Language, code, message)
}

/// Builds a missing-resource error.
pub fn resource(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Resource, code, message)
}

/// Builds an I/O error.
pub fn io(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Io, code, message)
}

/// Builds a limit error.
pub fn limit(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Limit, code, message)
}

/// Builds the cancellation error.
pub fn cancelled() -> Error {
    Error::new(Class::Cancelled, "E-cancelled", "job cancelled")
}

/// Builds an internal error.
pub fn internal(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Internal, code, message)
}

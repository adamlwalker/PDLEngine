//! Failure classes from the shared model. The class is stable. The message is not.

use std::fmt;

/// SHR-004. Exit codes are the default process status for each class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Usage,
    Unsupported,
    Security,
    Password,
    Language,
    Resource,
    Io,
    Limit,
    Cancelled,
    Internal,
}

impl Class {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    pub input: Option<String>,
    pub offset: Option<u64>,
    pub page: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub class: Class,
    pub code: &'static str,
    pub message: String,
    pub location: Option<SourceLocation>,
}

impl Error {
    pub fn new(class: Class, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            class,
            code,
            message: message.into(),
            location: None,
        }
    }

    pub fn at(mut self, location: SourceLocation) -> Self {
        self.location = Some(location);
        self
    }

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

pub type Result<T> = std::result::Result<T, Error>;

pub fn usage(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Usage, code, message)
}

pub fn unsupported(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Unsupported, code, message)
}

pub fn security(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Security, code, message)
}

pub fn password(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Password, code, message)
}

pub fn language(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Language, code, message)
}

pub fn resource(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Resource, code, message)
}

pub fn io(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Io, code, message)
}

pub fn limit(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Limit, code, message)
}

pub fn cancelled() -> Error {
    Error::new(Class::Cancelled, "E-cancelled", "job cancelled")
}

pub fn internal(code: &'static str, message: impl Into<String>) -> Error {
    Error::new(Class::Internal, code, message)
}

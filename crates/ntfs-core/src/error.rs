use serde::Serialize;

pub type Result<T> = std::result::Result<T, Error>;

/// `code` is what the interface switches on; `detail` is technical.
#[derive(Debug, Clone, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub detail: String,
}

impl Error {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self { code, detail: detail.into() }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        let code = match e.kind() {
            K::NotFound => "not_found",
            K::AlreadyExists => "exists",
            K::PermissionDenied => "denied",
            K::StorageFull => "no_space",
            K::DirectoryNotEmpty => "not_empty",
            K::ReadOnlyFilesystem => "read_only",
            K::ResourceBusy => "busy",
            K::InvalidFilename => "bad_name",
            K::NotADirectory | K::IsADirectory => "wrong_kind",
            _ => match e.raw_os_error() {
                // device gone: ENXIO, ENODEV on Unix
                #[cfg(unix)]
                Some(libc::ENXIO | libc::ENODEV) => "disconnected",
                #[cfg(windows)]
                Some(21 | 55 | 433 | 1167) => "disconnected",
                #[cfg(windows)]
                Some(19) => "read_only",
                _ => "io",
            },
        };
        Self::new(code, e.to_string())
    }
}

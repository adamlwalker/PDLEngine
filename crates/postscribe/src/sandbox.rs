//! FG-19. Default deny for files, processes, and the network.
//! Grants are checked on the canonical path. A file grant is that file only.
//! A directory grant is only a path that ends with a separator.

use std::fs;
use std::hash::{BuildHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{io, security, usage, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Enforce,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    File(PathBuf),
    Directory(PathBuf),
}

impl Grant {
    pub fn parse(text: &str) -> Result<Self> {
        if text.is_empty() {
            return Err(usage("E-grant", "empty path grant"));
        }
        let directory = text.ends_with('/') || text.ends_with('\\');
        let path = canonicalize_checked(Path::new(text))?;
        if directory {
            Ok(Grant::Directory(path))
        } else if path.is_dir() {
            // The policy model uses a trailing separator. An existing directory
            // without one is still that directory's own path, not its children.
            Ok(Grant::File(path))
        } else {
            Ok(Grant::File(path))
        }
    }

    pub fn allows(&self, candidate: &Path) -> bool {
        match self {
            Grant::File(path) => candidate == path,
            Grant::Directory(dir) => candidate.starts_with(dir),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub mode: Mode,
    pub read: Vec<Grant>,
    pub write: Vec<Grant>,
    /// Executables the host, not a document, may spawn.
    pub process: Vec<PathBuf>,
    pub env_allow: Vec<String>,
    pub extract_embedded: bool,
    pub network: bool,
}

impl Policy {
    pub fn enforce() -> Self {
        Self {
            mode: Mode::Enforce,
            read: Vec::new(),
            write: Vec::new(),
            process: Vec::new(),
            env_allow: Vec::new(),
            extract_embedded: false,
            network: false,
        }
    }

    pub fn check_read(&self, path: &Path) -> Result<PathBuf> {
        let canon = canonicalize_checked(path)?;
        if self.mode == Mode::Off || self.read.iter().any(|g| g.allows(&canon)) {
            Ok(canon)
        } else {
            Err(security(
                "E-sandbox-read",
                "read is outside the granted set",
            ))
        }
    }

    pub fn check_write(&self, path: &Path) -> Result<PathBuf> {
        let canon = canonicalize_checked(path)?;
        if self.mode == Mode::Off || self.write.iter().any(|g| g.allows(&canon)) {
            Ok(canon)
        } else {
            Err(security(
                "E-sandbox-write",
                "write is outside the granted set",
            ))
        }
    }

    pub fn check_delete(&self, path: &Path) -> Result<()> {
        // Documents may not delete or rename, even inside a write grant.
        let _ = canonicalize_checked(path)?;
        if self.mode == Mode::Off {
            Ok(())
        } else {
            Err(security("E-sandbox-delete", "delete and rename are denied"))
        }
    }

    pub fn check_process(&self, path: &Path) -> Result<PathBuf> {
        let canon = canonicalize_checked(path)?;
        if self.process.iter().any(|p| p == &canon) {
            Ok(canon)
        } else {
            Err(security(
                "E-sandbox-process",
                "process spawn is denied",
            ))
        }
    }

    pub fn check_network(&self) -> Result<()> {
        if self.network && self.mode == Mode::Off {
            Ok(())
        } else if self.network {
            Ok(())
        } else {
            Err(security("E-sandbox-network", "network is denied"))
        }
    }

    pub fn check_env(&self, name: &str) -> Result<()> {
        if self.mode == Mode::Off || self.env_allow.iter().any(|n| n == name) {
            Ok(())
        } else {
            Err(security(
                "E-sandbox-env",
                "environment reads are denied",
            ))
        }
    }

    /// Document attempts to change policy or start MCP stop the job.
    pub fn reject_document_control(&self, what: &str) -> Error {
        let _ = self;
        security(
            "E-sandbox-control",
            format!("a document cannot change {what}"),
        )
    }
}

/// Reject encoded separators, nulls, device prefixes, pipes, trailing dots,
/// and Windows alternate data streams before the filesystem is consulted.
pub fn canonicalize_checked(path: &Path) -> Result<PathBuf> {
    let raw = path.to_string_lossy();
    if raw.contains('\0') || raw.to_ascii_lowercase().contains("%00") {
        return Err(security("E-sandbox-path", "path contains a null"));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("%pipe%") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(security(
            "E-sandbox-path",
            "encoded separator or device prefix",
        ));
    }
    if raw.starts_with(r"\\.\") || raw.starts_with(r"\\?\") || raw.starts_with("//./") {
        return Err(security("E-sandbox-path", "device prefix is denied"));
    }
    for component in path.components() {
        if let Component::Normal(os) = component {
            let text = os.to_string_lossy();
            if text.ends_with('.') || text.ends_with(' ') {
                return Err(security(
                    "E-sandbox-path",
                    "trailing dot or space in a path component",
                ));
            }
            if text.contains(':') {
                return Err(security(
                    "E-sandbox-path",
                    "alternate data stream or drive suffix",
                ));
            }
        }
    }
    if let Ok(canon) = path.canonicalize() {
        return Ok(canon);
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or_else(|| {
        security("E-sandbox-path", "path has no final component")
    })?;
    let parent = parent.canonicalize().map_err(|err| {
        io(
            "E-sandbox-path",
            format!("cannot resolve {}: {err}", path.display()),
        )
    })?;
    Ok(parent.join(name))
}

/// A private directory for spools. Removed on drop, including after an error.
pub struct TempSpace {
    path: PathBuf,
}

impl TempSpace {
    pub fn create() -> Result<Self> {
        for _ in 0..8 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let mut salt = [0u8; 16];
            fill_unpredictable(&mut salt, seq);
            let name = format!(
                "postscribe-{nanos:x}-{seq:x}-{}",
                salt.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            let path = std::env::temp_dir().join(name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
                    }
                    return Ok(Self { path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(io("E-temp", format!("cannot create temp dir: {err}")));
                }
            }
        }
        Err(io("E-temp", "cannot create temp dir: name collided"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn grant(&self) -> Grant {
        Grant::Directory(self.path.clone())
    }
}

impl Drop for TempSpace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn fill_unpredictable(buf: &mut [u8], seq: u64) {
    // Engine bookkeeping, not a value a document can observe.
    // RandomState is seeded from the operating system. The counter keeps
    // parallel jobs in one process from sharing a name.
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    seq.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    let mut state = hasher.finish();
    for (i, byte) in buf.iter_mut().enumerate() {
        state = state
            .wrapping_mul(0xBF58_476D_1CE4_E5B9)
            .wrapping_add(i as u64 + 1);
        *byte = (state >> 33) as u8;
    }
}

/// Embedded-file names collapse to one safe path component.
pub fn sanitize_embedded_name(name: &str, index: u32) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .replace(['/', '\\', '\0'], "_");
    let base = base.trim_matches('.').trim();
    if base.is_empty() || base == ".." {
        format!("embedded-{index}")
    } else {
        base.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn covers_sandbox() {
        crate::covers!(
            "FG19-REQ-001",
            "FG19-REQ-002",
            "FG19-REQ-003",
            "FG19-REQ-006",
            "FG19-REQ-007",
            "FG19-REQ-008",
            "SHR-014"
        );
    }

    #[test]
    fn parallel_temp_dirs_have_distinct_names() {
        let mut threads = Vec::new();
        for _ in 0..8 {
            threads.push(std::thread::spawn(|| {
                let first = TempSpace::create().unwrap();
                let second = TempSpace::create().unwrap();
                assert_ne!(first.path(), second.path());
                assert!(first.path().is_dir());
                (first.path().to_path_buf(), second.path().to_path_buf())
            }));
        }
        let mut paths = Vec::new();
        for thread in threads {
            let (a, b) = thread.join().unwrap();
            paths.push(a);
            paths.push(b);
        }
        paths.sort();
        let count = paths.len();
        paths.dedup();
        assert_eq!(paths.len(), count);
    }

    #[test]
    fn file_grant_is_not_a_prefix() {
        let dir = std::env::temp_dir().join(format!("postscribe-grant-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let allowed = dir.join("in");
        let secret = dir.join("in-secret");
        File::create(&allowed).unwrap().write_all(b"a").unwrap();
        File::create(&secret).unwrap().write_all(b"b").unwrap();
        let mut policy = Policy::enforce();
        policy.read.push(Grant::parse(&allowed.to_string_lossy()).unwrap());
        assert!(policy.check_read(&allowed).is_ok());
        assert_eq!(policy.check_read(&secret).unwrap_err().code, "E-sandbox-read");
        let parent = Grant::parse(&format!("{}/", dir.to_string_lossy())).unwrap();
        policy.read.push(parent);
        assert!(policy.check_read(&secret).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dangerous_paths_are_rejected() {
        assert!(canonicalize_checked(Path::new("%pipe%cat")).is_err());
        assert!(canonicalize_checked(Path::new("a\0b")).is_err());
        assert!(canonicalize_checked(Path::new("foo%2Fbar")).is_err());
        assert!(canonicalize_checked(Path::new(r"\\.\C:")).is_err());
        assert!(canonicalize_checked(Path::new("trailing.")).is_err());
        assert!(canonicalize_checked(Path::new("stream:secret")).is_err());
    }

    #[test]
    fn symlink_is_checked_after_resolution() {
        let dir = std::env::temp_dir().join(format!("postscribe-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ok")).unwrap();
        let secret = dir.join("secret");
        File::create(&secret).unwrap().write_all(b"no").unwrap();
        let link = dir.join("ok").join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        #[cfg(not(unix))]
        {
            let _ = (secret, link);
            return;
        }
        let mut policy = Policy::enforce();
        let grant = format!("{}/", dir.join("ok").to_string_lossy());
        policy.read.push(Grant::parse(&grant).unwrap());
        assert!(policy.check_read(&link).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_dir_is_private_and_removed() {
        let path;
        {
            let tmp = TempSpace::create().unwrap();
            path = tmp.path().to_path_buf();
            assert!(path.is_dir());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0);
            }
        }
        assert!(!path.exists());
    }

    #[test]
    fn embedded_names_stay_in_one_component() {
        assert_eq!(sanitize_embedded_name("../x", 1), "x");
        assert_eq!(sanitize_embedded_name("..", 2), "embedded-2");
        assert_eq!(sanitize_embedded_name("/etc/passwd", 3), "passwd");
    }

    #[test]
    fn document_cannot_open_network_or_change_policy() {
        let policy = Policy::enforce();
        assert_eq!(policy.check_network().unwrap_err().class, crate::error::Class::Security);
        assert_eq!(
            policy.reject_document_control("the sandbox").class,
            crate::error::Class::Security
        );
        assert!(policy.check_process(Path::new("/bin/sh")).is_err());
        assert!(policy.check_env("HOME").is_err());
    }
}

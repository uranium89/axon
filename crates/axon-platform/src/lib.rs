//! Portable platform port contracts and UTF-8/EOL inspection for Axon.
//!
//! Native filesystem, recovery journal, and clock adapters are compiled behind
//! `#[cfg(not(target_arch = "wasm32"))]`. Core traits and in-memory fakes
//! compile on both native and `wasm32-unknown-unknown`.

pub mod memory;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
mod sha256;

pub use sha256::ContentHash;

/// UTF-8 byte order mark prefix.
pub const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// Line-ending style detected in a UTF-8 buffer without altering bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    None,
    Lf,
    Crlf,
    Mixed,
}

/// Validated UTF-8 text alongside detected encoding metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    /// Original UTF-8 content preserved verbatim (including BOM and line endings).
    pub text: String,
    pub has_bom: bool,
    pub line_ending: LineEnding,
}

/// Version metadata recorded when loading or saving a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileVersion {
    pub len: u64,
    pub hash: ContentHash,
    pub readonly: bool,
    pub modified_ns: Option<u128>,
}

/// Result of loading a valid UTF-8 text file through a [`FileSystem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedFile {
    pub path: String,
    pub decoded: DecodedText,
    pub version: FileVersion,
}

/// Precondition checked before replacing a file on disk or in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedState {
    /// Require that no file exists at the path yet.
    Missing,
    /// Require that the existing file still matches both hash and byte length.
    Unchanged { hash: ContentHash, len: u64 },
    /// Explicitly bypass conflict checks (never use as a silent default).
    OverwriteAny,
}

/// Explicit policy for symlink targets during save operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SymlinkPolicy {
    /// Reject symlink targets rather than silently following them.
    #[default]
    Reject,
    /// Resolve the symlink target and apply atomic replacement to the target.
    Follow,
}

/// Explicit durability mode for native writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// Flush userspace buffers only.
    FlushOnly,
    /// Flush and `sync_all` the temporary file before rename.
    #[default]
    SyncFile,
    /// Sync both temporary file and parent directory after rename where supported.
    SyncFileAndDir,
}

/// Revision-safe save request passed to a [`FileSystem`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveRequest {
    pub path: String,
    pub bytes: Vec<u8>,
    pub expected: ExpectedState,
    pub symlink_policy: SymlinkPolicy,
    pub durability: Durability,
}

/// Result returned after a save completes without losing data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOutcome {
    pub version: FileVersion,
    pub bytes_written: u64,
}

/// Metadata/stat failure reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    InvalidPath(String),
    PermissionDenied(String),
    Io(String),
}

/// Document load errors; invalid UTF-8 and binary files are never silently rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    InvalidPath(String),
    NotFound,
    IsDirectory,
    PermissionDenied(String),
    TooLarge { len: u64, limit: u64 },
    Binary,
    InvalidUtf8 { valid_up_to: usize },
    Io(String),
}

/// Conflict details returned when a save precondition no longer matches storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveConflict {
    pub expected: ExpectedState,
    pub actual: Option<FileVersion>,
}

/// Save errors; the original file is preserved on every error path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    InvalidPath(String),
    ParentNotFound,
    IsDirectory,
    SymlinkRejected,
    PermissionDenied(String),
    Conflict(Box<SaveConflict>),
    TempWriteFailed(String),
    RenameFailed(String),
    Io(String),
}

/// Snapshot persisted in an opt-in workspace recovery journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub doc_key: String,
    pub target_path: String,
    pub base_hash: Option<ContentHash>,
    /// Original on-disk base file length in bytes when known (`None` for new
    /// files or legacy v1 recovery records).
    pub base_len: Option<u64>,
    pub bytes: Vec<u8>,
    pub created_at_ms: u64,
}

/// Recovery journal errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryError {
    InvalidKey(String),
    PermissionDenied(String),
    Corrupt(String),
    /// V1/V2 records protect payload, not metadata. Explicit inspection only.
    LegacyUnverified,
    /// The rename/removal occurred, but directory durability or identity could not be verified.
    MutationUnverified,
    Io(String),
}

/// Platform port for loading and conflict-checked saving of documents.
pub trait FileSystem {
    fn stat(&self, path: &str) -> Result<Option<FileVersion>, FsError>;
    fn load(&self, path: &str, max_bytes: Option<u64>) -> Result<LoadedFile, LoadError>;
    /// Scoped picker load. Unknown backends fail closed instead of silently
    /// substituting an unscoped path load.
    fn load_in_workspace(
        &self,
        _root: &std::path::Path,
        _path: &str,
        _max_bytes: u64,
    ) -> Result<LoadedFile, LoadError> {
        Err(LoadError::Io(
            "workspace-scoped load unsupported by this filesystem".into(),
        ))
    }
    fn save(&mut self, request: &SaveRequest) -> Result<SaveOutcome, SaveError>;
}

/// Platform port for opt-in local crash-recovery checkpoints.
pub trait RecoveryJournal {
    fn checkpoint(&mut self, entry: &RecoveryEntry) -> Result<ContentHash, RecoveryError>;
    fn load(&self, doc_key: &str) -> Result<Option<RecoveryEntry>, RecoveryError>;
    fn clear(&mut self, doc_key: &str) -> Result<(), RecoveryError>;
    fn list_keys(&self) -> Result<Vec<String>, RecoveryError>;
}

/// Platform port for timestamps used by recovery checkpoints and tests.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

/// Deterministic in-memory clock for portable tests.
#[derive(Debug, Clone, Default)]
pub struct FakeClock {
    now_ms: u64,
}

impl FakeClock {
    pub const fn new(initial_ms: u64) -> Self {
        Self { now_ms: initial_ms }
    }

    pub fn advance(&mut self, delta_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms
    }
}

/// Validate UTF-8 and detect binary content, BOM, and line-ending policy without loss.
pub fn inspect_utf8(bytes: &[u8]) -> Result<DecodedText, LoadError> {
    if bytes.contains(&0) {
        return Err(LoadError::Binary);
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(err) => {
            return Err(LoadError::InvalidUtf8 {
                valid_up_to: err.valid_up_to(),
            });
        }
    };
    let has_bom = bytes.starts_with(UTF8_BOM);
    let line_ending = detect_line_ending(&text);
    Ok(DecodedText {
        text,
        has_bom,
        line_ending,
    })
}

/// Detect whether text uses LF, CRLF, mixed, or no line breaks.
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut has_lf = false;
    let mut has_crlf = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if i + 1 < bytes.len() && bytes[i + 1] == b'\n' => {
                has_crlf = true;
                i += 2;
            }
            b'\n' => {
                has_lf = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
        if has_lf && has_crlf {
            return LineEnding::Mixed;
        }
    }
    match (has_lf, has_crlf) {
        (false, false) => LineEnding::None,
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
    }
}

/// Validate a recovery journal document key to prevent path escape inside the state directory.
pub fn validate_recovery_key(doc_key: &str) -> Result<(), RecoveryError> {
    if doc_key.is_empty() {
        return Err(RecoveryError::InvalidKey("key must not be empty".into()));
    }
    if doc_key.len() > 128 {
        return Err(RecoveryError::InvalidKey("key exceeds 128 bytes".into()));
    }
    if !doc_key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || doc_key == "."
        || doc_key == ".."
        || doc_key.contains("..")
    {
        return Err(RecoveryError::InvalidKey(
            "key must contain only ASCII [A-Za-z0-9._-] without '..'".into(),
        ));
    }
    // Windows reserves these basenames even with extensions. Reject
    // consistently on all platforms so a journal key stays portable.
    let stem = doc_key
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err(RecoveryError::InvalidKey("reserved device basename".into()));
    }
    Ok(())
}

/// Validate path strings passed to platform adapters (non-empty, no interior NUL).
pub(crate) fn validate_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("path must not be empty".into());
    }
    if path.contains('\0') {
        return Err("path must not contain NUL bytes".into());
    }
    Ok(())
}

/// Check whether `actual` satisfies `expected`.
pub(crate) fn check_expected(
    expected: ExpectedState,
    actual: Option<FileVersion>,
) -> Result<(), SaveError> {
    let matches = match (expected, actual) {
        (ExpectedState::OverwriteAny, _) => true,
        (ExpectedState::Missing, None) => true,
        (ExpectedState::Missing, Some(_)) => false,
        (ExpectedState::Unchanged { hash, len }, Some(v)) => v.hash == hash && v.len == len,
        (ExpectedState::Unchanged { .. }, None) => false,
    };
    if matches {
        Ok(())
    } else {
        Err(SaveError::Conflict(Box::new(SaveConflict {
            expected,
            actual,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_utf8_preserves_bom_and_detects_eol() {
        let bom_crlf = b"\xef\xbb\xbfline1\r\nline2\r\n";
        let decoded = inspect_utf8(bom_crlf).unwrap();
        assert!(decoded.has_bom);
        assert_eq!(decoded.line_ending, LineEnding::Crlf);
        assert_eq!(decoded.text.as_bytes(), bom_crlf);

        let lf = inspect_utf8(b"a\nb\n").unwrap();
        assert!(!lf.has_bom);
        assert_eq!(lf.line_ending, LineEnding::Lf);

        let mixed = inspect_utf8(b"a\r\nb\nc").unwrap();
        assert_eq!(mixed.line_ending, LineEnding::Mixed);

        let none = inspect_utf8(b"").unwrap();
        assert_eq!(none.line_ending, LineEnding::None);
    }

    #[test]
    fn inspect_utf8_rejects_binary_and_invalid_utf8() {
        assert_eq!(inspect_utf8(b"abc\0def"), Err(LoadError::Binary));
        assert_eq!(
            inspect_utf8(&[b'a', 0xff, b'b']),
            Err(LoadError::InvalidUtf8 { valid_up_to: 1 })
        );
    }

    #[test]
    fn validate_recovery_key_blocks_traversal() {
        assert!(validate_recovery_key("doc-01.rs_bak").is_ok());
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/b",
            "a\\b",
            "a\0b",
            "a..b",
            "NUL",
            "con.txt",
            "Com1",
            "Lpt9.backup",
        ] {
            assert!(
                validate_recovery_key(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn fake_clock_is_monotonic() {
        let mut clock = FakeClock::new(100);
        assert_eq!(clock.now_ms(), 100);
        clock.advance(50);
        assert_eq!(clock.now_ms(), 150);
    }
}

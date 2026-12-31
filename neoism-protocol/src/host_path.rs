//! Lexical host paths carried over the wire. Never interpret these with the
//! guest's `Path::components`, `join`, `strip_prefix`, canonicalize or stat.
//!
//! An absolute daemon-produced root determines syntax, NOT the guest OS or the
//! host shell. Unix roots retain literal backslashes. Windows drive/UNC roots
//! retain their spelling/case (including verbatim prefixes); we do not guess
//! filesystem case sensitivity or fold aliases. The
//! workspace daemon canonicalizes declared roots on the HOST before publishing
//! them (`workspace::declare_workspace_dir`), so live Windows roots use native
//! drive/UNC syntax, not ambiguous Unix-looking `//` roots. New listings carry
//! host paths directly. This helper also supports older name-only listings.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPath(String);

impl HostPath {
    pub fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Windows roots are unambiguous drive-absolute or backslash UNC paths.
    /// A leading `/` is Unix, even when a filename contains `\` or `C:`.
    pub fn is_windows(&self) -> bool {
        let bytes = self.0.as_bytes();
        self.0.starts_with("\\\\")
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
    }

    /// Join a host-relative path. The relative wire representation may use `/`
    /// for segment separators; backslashes are separators ONLY on Windows.
    /// No case folding, dot-segment collapse, or guest filesystem I/O occurs.
    pub fn join(&self, relative: &str) -> Self {
        if relative.is_empty() {
            return self.clone();
        }
        let windows = self.is_windows();
        let separator = if windows { '\\' } else { '/' };
        let relative = if windows {
            relative.replace(['/', '\\'], &separator.to_string())
        } else {
            relative.to_owned()
        };
        let mut result = self.0.clone();
        if !result.ends_with('/') && !(windows && result.ends_with('\\')) {
            result.push(separator);
        }
        result.push_str(&relative);
        Self(result)
    }

    /// Return a slash-separated relative wire path, respecting HOST syntax.
    /// Exact spelling is intentional: a daemon-produced identity is opaque;
    /// silently folding Windows case could merge case-sensitive directories.
    pub fn relative(&self, path: &str) -> Option<String> {
        let windows = self.is_windows();
        let normalize = |s: &str| {
            if windows {
                s.replace('\\', "/")
            } else {
                s.to_owned()
            }
        };
        let root = normalize(&self.0);
        let path = normalize(path);
        let root = root.trim_end_matches('/');
        if path == root || path == format!("{root}/") {
            return Some(String::new());
        }
        path.strip_prefix(&format!("{root}/")).map(str::to_owned)
    }

    /// Neoism document IDs are opaque strings, not percent-encoded file URIs.
    pub fn buffer_id(&self) -> String {
        format!("file://{}", self.0)
    }
}

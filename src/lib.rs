//! SigmaOS-apt-mark — package mark-state database.
//!
//! SigmaOS-native component`apt-mark`: tracks per-package install marks
//! (`auto`, `manual`, `hold`) so the package manager can distinguish
//! user-requested packages from automatically-pulled dependencies, and can
//! hold packages against upgrade/removal.
//!
//! The database is a plain-text file (one `state<TAB>package` per line) so it
//! is human-readable, diff-friendly, and trivially portable — the same
//! philosophy as `/var/lib/apt/extended_states`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Errors raised by this component.
#[derive(Debug, thiserror::Error)]
pub enum ComponentError {
    /// The requested operation is not supported by this component yet.
    #[error("unsupported operation: {0}")]
    Unsupported(&'static str),
    /// Underlying I/O failure while reading or writing the mark database.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// A line in the database file could not be parsed.
    #[error("malformed database line: {0}")]
    Malformed(String),
}

/// Result alias for component operations.
pub type ComponentResult<T> = Result<T, ComponentError>;

/// Install mark applied to a package — mutually exclusive, like apt's
/// `Auto-Installed` extended_states flag (absent = manual).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    /// Installed automatically as a dependency of another package.
    Auto,
    /// Explicitly requested by the user.
    Manual,
}

impl Mark {
    fn as_str(self) -> &'static str {
        match self {
            Mark::Auto => "auto",
            Mark::Manual => "manual",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Mark::Auto),
            "manual" => Some(Mark::Manual),
            _ => None,
        }
    }
}

impl fmt::Display for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Per-package mark state. `install` and `hold` are independent —
/// Debian tracks them in separate places (extended_states vs dpkg
/// status), so a package may be both manually installed and held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackageState {
    /// Auto/manual install mark, if any.
    pub install: Option<Mark>,
    /// Held against upgrade/removal.
    pub hold: bool,
}

/// In-memory + on-disk package mark database.
#[derive(Debug, Default)]
pub struct Marks {
    inner: BTreeMap<String, PackageState>,
    path: Option<PathBuf>,
}

impl Marks {
    /// Create an in-memory database not backed by a file.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open (or create) a database persisted at `path`.
    pub fn open(path: impl AsRef<Path>) -> ComponentResult<Self> {
        let path = path.as_ref().to_path_buf();
        let mut db = Self {
            inner: BTreeMap::new(),
            path: Some(path.clone()),
        };
        if path.exists() {
            db.load()?;
        }
        Ok(db)
    }

    /// Apply install `mark` to `package`, preserving its hold flag,
    /// then persist if file-backed.
    pub fn set(&mut self, package: &str, mark: Mark) -> ComponentResult<()> {
        self.inner.entry(package.to_string()).or_default().install = Some(mark);
        self.save()
    }

    /// Convenience: mark a package `manual` (user-requested).
    pub fn mark_manual(&mut self, package: &str) -> ComponentResult<()> {
        self.set(package, Mark::Manual)
    }

    /// Convenience: mark a package `auto` (dependency).
    pub fn mark_auto(&mut self, package: &str) -> ComponentResult<()> {
        self.set(package, Mark::Auto)
    }

    /// Hold `package` against upgrade/removal, preserving its install
    /// mark (hold is orthogonal to auto/manual, as in Debian).
    pub fn mark_hold(&mut self, package: &str) -> ComponentResult<()> {
        self.inner.entry(package.to_string()).or_default().hold = true;
        self.save()
    }

    /// Release `package`'s hold, preserving its install mark.
    pub fn unhold(&mut self, package: &str) -> ComponentResult<()> {
        if let Some(st) = self.inner.get_mut(package) {
            st.hold = false;
            if st.install.is_none() {
                self.inner.remove(package);
            }
        }
        self.save()
    }

    /// Remove all marks for `package` (install mark and hold).
    pub fn clear(&mut self, package: &str) -> ComponentResult<()> {
        self.inner.remove(package);
        self.save()
    }

    /// The install mark for `package`, or `None` if unmarked.
    pub fn get(&self, package: &str) -> Option<Mark> {
        self.inner.get(package)?.install
    }

    /// The full mark state for `package`.
    pub fn state(&self, package: &str) -> PackageState {
        self.inner.get(package).copied().unwrap_or_default()
    }

    /// Whether `package` is held.
    pub fn is_held(&self, package: &str) -> bool {
        self.inner.get(package).is_some_and(|s| s.hold)
    }

    /// Packages carrying install `mark`, sorted by name.
    pub fn list(&self, mark: Mark) -> Vec<String> {
        self.inner
            .iter()
            .filter(|(_, s)| s.install == Some(mark))
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// Held packages, sorted by name.
    pub fn list_held(&self) -> Vec<String> {
        self.inner
            .iter()
            .filter(|(_, s)| s.hold)
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// All marked packages as `(name, state)` pairs.
    pub fn all(&self) -> Vec<(String, PackageState)> {
        self.inner.iter().map(|(p, s)| (p.clone(), *s)).collect()
    }

    fn load(&mut self) -> ComponentResult<()> {
        let text = fs::read_to_string(self.path.as_ref().unwrap())?;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.splitn(2, '\t');
            let state = parts.next().unwrap_or("");
            let pkg = parts.next().ok_or_else(|| {
                ComponentError::Malformed(format!("line {}: missing package", n + 1))
            })?;
            let entry = self.inner.entry(pkg.to_string()).or_default();
            if state == "hold" {
                entry.hold = true;
            } else {
                let mark = Mark::parse(state).ok_or_else(|| {
                    ComponentError::Malformed(format!("line {}: bad state {:?}", n + 1, state))
                })?;
                entry.install = Some(mark);
            }
        }
        Ok(())
    }

    fn save(&self) -> ComponentResult<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut out = String::new();
        for (pkg, st) in &self.inner {
            if let Some(mark) = st.install {
                out.push_str(mark.as_str());
                out.push('\t');
                out.push_str(pkg);
                out.push('\n');
            }
            if st.hold {
                out.push_str("hold\t");
                out.push_str(pkg);
                out.push('\n');
            }
        }
        fs::write(path, out)?;
        Ok(())
    }
}

/// A handle to an initialised component instance.
#[derive(Debug, Default)]
pub struct Component {
    marks: Option<Marks>,
}

impl Component {
    /// Create a new, uninitialised component handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Initialise with an in-memory mark database.
    pub fn init(&mut self) -> ComponentResult<()> {
        self.marks = Some(Marks::new());
        Ok(())
    }

    /// Initialise backed by `path`.
    pub fn init_at(&mut self, path: impl AsRef<Path>) -> ComponentResult<()> {
        self.marks = Some(Marks::open(path)?);
        Ok(())
    }

    /// Returns `true` once initialised.
    pub fn is_ready(&self) -> bool {
        self.marks.is_some()
    }

    /// Access the underlying mark database, if initialised.
    pub fn marks(&self) -> Option<&Marks> {
        self.marks.as_ref()
    }

    /// Mutable access to the underlying mark database, if initialised.
    pub fn marks_mut(&mut self) -> Option<&mut Marks> {
        self.marks.as_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_get_marks() {
        let mut db = Marks::new();
        db.mark_manual("bash").unwrap();
        db.mark_auto("libc6").unwrap();
        db.mark_hold("linux-image").unwrap();
        assert_eq!(db.get("bash"), Some(Mark::Manual));
        assert_eq!(db.get("libc6"), Some(Mark::Auto));
        assert!(db.is_held("linux-image"));
        assert_eq!(db.get("nonexistent"), None);
    }

    #[test]
    fn hold_is_orthogonal_to_install_mark() {
        let mut db = Marks::new();
        // Debian: a package can be manually installed AND held
        db.mark_manual("kernel").unwrap();
        db.mark_hold("kernel").unwrap();
        assert_eq!(db.get("kernel"), Some(Mark::Manual));
        assert!(db.is_held("kernel"));
        // marking auto must not clear the hold either
        db.mark_auto("kernel").unwrap();
        assert!(db.is_held("kernel"));
        // unhold preserves the install mark
        db.unhold("kernel").unwrap();
        assert_eq!(db.get("kernel"), Some(Mark::Auto));
        assert!(!db.is_held("kernel"));
    }

    #[test]
    fn list_filters_by_mark() {
        let mut db = Marks::new();
        db.mark_auto("a").unwrap();
        db.mark_auto("b").unwrap();
        db.mark_manual("c").unwrap();
        assert_eq!(db.list(Mark::Auto), vec!["a", "b"]);
        assert_eq!(db.list(Mark::Manual), vec!["c"]);
        assert!(db.list_held().is_empty());
        db.mark_hold("a").unwrap();
        assert_eq!(db.list_held(), vec!["a"]);
        // held package still appears under its install mark
        assert_eq!(db.list(Mark::Auto), vec!["a", "b"]);
    }

    #[test]
    fn persistence_roundtrip() {
        let dir = std::env::temp_dir().join(format!("aptmark-{}", std::process::id()));
        let path = dir.join("extended_states");
        {
            let mut db = Marks::open(&path).unwrap();
            db.mark_manual("vim").unwrap();
            db.mark_hold("kernel").unwrap();
            db.mark_manual("kernel").unwrap(); // manual + hold coexist
        }
        let db = Marks::open(&path).unwrap();
        assert_eq!(db.get("vim"), Some(Mark::Manual));
        assert_eq!(db.state("kernel").install, Some(Mark::Manual));
        assert!(db.is_held("kernel"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_line_errors() {
        let dir = std::env::temp_dir().join(format!("aptmark-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db");
        fs::write(&path, "bogus-state\tpkg\n").unwrap();
        assert!(Marks::open(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_removes_all_marks() {
        let mut db = Marks::new();
        db.mark_manual("x").unwrap();
        db.mark_hold("x").unwrap();
        assert!(db.is_held("x"));
        db.clear("x").unwrap();
        assert_eq!(db.get("x"), None);
        assert!(!db.is_held("x"));
    }
}

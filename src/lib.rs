// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! SigmaOS-apt-mark — faithful port of apt 2.8.x `apt-mark(8)`
//! (`cmdline/apt-mark.cc` plus the `apt-pkg` machinery it drives:
//! `pkgCacheFile`, `pkgDepCache`, `APT::PackageList`/`PackageSet`/
//! `VersionVector::FromCommandLine`, `CacheSetHelper`,
//! `pkgDepCache::writeStateFile` and `APT::StateChanges::Save`).
//!
//! The package universe is decoded from `Dir::Cache::pkgcache`
//! (`pkgcache.bin`, cache format v16) — the same binary layout the
//! reference `pkgCache` mmaps — so package/version ordering,
//! dependency targets, selection states and provides match exactly.
//! `Auto-Installed` flags are read from and written back to
//! `Dir::State::extended_states`.
//!
//! When `pkgcache.bin` is absent or invalid the reference regenerates
//! it from the dpkg status file and the apt lists; this port builds an
//! equivalent in-memory cache from the same text sources instead
//! (documented approximation: package creation order may differ,
//! which only affects `minimize-manual` listing order).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use crate::config::Config;

/// APT version this port targets (apt-mark prints the apt version).
const APT_VERSION: &str = "2.8.4";

pub mod config;
pub mod defaults;

// ---------------------------------------------------------------------------
// Diagnostics (GlobalError port)
// ---------------------------------------------------------------------------

/// Diagnostic severity, mirroring `GlobalError::MsgType` ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// `D:` debug message.
    Debug = 0,
    /// `N:` notice.
    Notice = 10,
    /// `W:` warning.
    Warning = 20,
    /// `E:` error — sets the pending-error flag (exit 100).
    Error = 30,
    /// `F:` fatal error.
    Fatal = 40,
}

impl Level {
    fn tag(self) -> char {
        match self {
            Level::Debug => 'D',
            Level::Notice => 'N',
            Level::Warning => 'W',
            Level::Error | Level::Fatal => 'E',
        }
    }
}

/// Ordered diagnostic sink; `dump` renders like `DumpErrors`.
#[derive(Debug, Default)]
pub struct Diags {
    msgs: RefCell<Vec<(Level, String)>>,
    pending_error: RefCell<bool>,
}

impl Diags {
    /// Create an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, level: Level, msg: String) {
        if level >= Level::Error {
            *self.pending_error.borrow_mut() = true;
        }
        self.msgs.borrow_mut().push((level, msg));
    }

    /// `E:` diagnostic (also marks pending error).
    pub fn error(&self, msg: impl Into<String>) {
        self.push(Level::Error, msg.into());
    }
    /// `W:` warning.
    pub fn warning(&self, msg: impl Into<String>) {
        self.push(Level::Warning, msg.into());
    }
    /// `N:` notice.
    pub fn notice(&self, msg: impl Into<String>) {
        self.push(Level::Notice, msg.into());
    }
    /// `D:` debug message.
    pub fn debug(&self, msg: impl Into<String>) {
        self.push(Level::Debug, msg.into());
    }

    /// `_error->PendingError()`.
    pub fn has_error(&self) -> bool {
        *self.pending_error.borrow()
    }

    /// Render messages at or above `threshold`.
    pub fn dump(&self, out: &mut dyn std::io::Write, threshold: Level) {
        for (lvl, text) in self.msgs.borrow().iter() {
            if *lvl < threshold {
                continue;
            }
            let _ = writeln!(out, "{}: {}", lvl.tag(), indent_continuation(text));
        }
    }
}

fn indent_continuation(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            out.push_str("   ");
        }
        out.push_str(line);
    }
    out
}

// ---------------------------------------------------------------------------
// Debian version comparison (debVersioningSystem::CmpVersion port)
// ---------------------------------------------------------------------------

fn order(c: u8) -> i64 {
    match c {
        b'~' => -1,
        b'\0' => 0,
        _ => c as i64,
    }
}

fn order_cmp(a: u8, b: u8) -> i64 {
    let (oa, ob) = (order(a), order(b));
    if oa < ob {
        -1
    } else if oa > ob {
        1
    } else {
        0
    }
}

fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

/// ` verrevcmp` — compare two version fragments.
fn cmp_fragment(a: &[u8], b: &[u8]) -> i64 {
    let (mut i, mut j) = (0usize, 0usize);
    loop {
        // Skip leading non-alphanumerics.
        while i < a.len() && !a[i].is_ascii_alphanumeric() {
            i += 1;
        }
        while j < b.len() && !b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        // Compare digit runs numerically.
        if i < a.len() && is_digit(a[i]) && j < b.len() && is_digit(b[j]) {
            let (mut si, mut sj) = (i, j);
            while si < a.len() && is_digit(a[si]) {
                si += 1;
            }
            while sj < b.len() && is_digit(b[sj]) {
                sj += 1;
            }
            let (mut ai, mut bi) = (i, j);
            while ai < si && a[ai] == b'0' {
                ai += 1;
            }
            while bi < sj && b[bi] == b'0' {
                bi += 1;
            }
            let la = si - ai;
            let lb = sj - bi;
            if la != lb {
                return if la < lb { -1 } else { 1 };
            }
            let mut k = 0usize;
            while k < la {
                let c = order_cmp(a[ai + k], b[bi + k]);
                if c != 0 {
                    return c;
                }
                k += 1;
            }
            i = si;
            j = sj;
            continue;
        }
        // Compare single chars.
        if i < a.len() && j < b.len() {
            let c = order_cmp(a[i].to_ascii_lowercase(), b[j].to_ascii_lowercase());
            if c != 0 {
                return c;
            }
            i += 1;
            j += 1;
            continue;
        }
        break;
    }
    match (i < a.len(), j < b.len()) {
        (false, false) => 0,
        (false, true) => -1,
        (true, false) => 1,
        _ => unreachable!(),
    }
}

/// `debVersioningSystem::CmpVersion` — full Debian version compare.
/// Returns negative/0/positive.
pub fn cmp_version(a: &str, b: &str) -> i64 {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    // epoch split at first ':'
    let ac = ab.iter().position(|&c| c == b':');
    let bc = bb.iter().position(|&c| c == b':');
    let (ae, be) = (ac.unwrap_or(ab.len()), bc.unwrap_or(bb.len()));
    // epoch fragment bounds; a zero epoch is the same as no epoch, so
    // strip leading zeros and collapse an all-zero epoch to empty.
    let (mut as_, mut ae2) = (0usize, ae);
    if ac.is_some() {
        while as_ < ae2 && ab[as_] == b'0' {
            as_ += 1;
        }
        if as_ == ae2 {
            as_ = ae + 1;
            ae2 = ae + 1;
        }
    } else {
        ae2 = 0;
    }
    let (mut bs_, mut be2) = (0usize, be);
    if bc.is_some() {
        while bs_ < be2 && bb[bs_] == b'0' {
            bs_ += 1;
        }
        if bs_ == be2 {
            bs_ = be + 1;
            be2 = be + 1;
        }
    } else {
        be2 = 0;
    }
    let res = cmp_fragment(&ab[as_..ae2], &bb[bs_..be2]);
    if res != 0 {
        return res;
    }
    // main version starts just past the ':' when an epoch was present
    let (lhs, rhs) = (
        if ac.is_some() { ae + 1 } else { 0 },
        if bc.is_some() { be + 1 } else { 0 },
    );
    let lhs_end = ab.len();
    let rhs_end = bb.len();
    let dlhs = ab[lhs..lhs_end]
        .iter()
        .rposition(|&c| c == b'-')
        .map(|i| lhs + i);
    let drhs = bb[rhs..rhs_end]
        .iter()
        .rposition(|&c| c == b'-')
        .map(|i| rhs + i);
    let (dl, dr) = (dlhs.unwrap_or(lhs_end), drhs.unwrap_or(rhs_end));
    let res = cmp_fragment(&ab[lhs..dl], &bb[rhs..dr]);
    if res != 0 {
        return res;
    }
    let lhas_rev = dlhs.is_some();
    let rhas_rev = drhs.is_some();
    let (dl2, dr2) = (
        if lhas_rev { dl + 1 } else { dl },
        if rhas_rev { dr + 1 } else { dr },
    );
    match (lhas_rev, rhas_rev) {
        (true, true) => cmp_fragment(&ab[dl2..lhs_end], &bb[dr2..rhs_end]),
        (true, false) => cmp_fragment(&ab[dl2..lhs_end], b"0"),
        (false, true) => cmp_fragment(b"0", &bb[dr2..rhs_end]),
        (false, false) => 0,
    }
}

/// `debVersioningSystem::CheckDep` — `Op` carries flag bits; only the
/// low nibble selects the comparison.
pub fn check_dep(pkg_ver: Option<&str>, op: u8, dep_ver: Option<&str>) -> bool {
    let dep = dep_ver.unwrap_or("");
    if dep.is_empty() {
        return true;
    }
    let pkg = pkg_ver.unwrap_or("");
    if pkg.is_empty() {
        return false;
    }
    let res = cmp_version(pkg, dep);
    match op & 0x0f {
        0x1 => res <= 0, // LessEq
        0x2 => res >= 0, // GreaterEq
        0x3 => res < 0,  // Less
        0x4 => res > 0,  // Greater
        0x5 => res == 0, // Equals
        0x6 => res != 0, // NotEquals
        _ => false,      // NoOp
    }
}

// ---------------------------------------------------------------------------
// fnmatch (FNM_CASEFOLD) — `*` `?` `[...]` `[!...]` `\` escapes
// ---------------------------------------------------------------------------

fn fnmatch_here(pat: &[u8], txt: &[u8]) -> bool {
    // Iterative with backtracking on '*'.
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (usize::MAX, 0usize);
    while t < txt.len() {
        if p < pat.len() {
            let pc = pat[p].to_ascii_lowercase();
            if pc == b'*' {
                star_p = p;
                star_t = t;
                p += 1;
                continue;
            }
            if pc == b'?' || class_match(pat, p, txt[t]) {
                if pc != b'?' {
                    // class_match consumed variable length; recompute advance
                }
                // advance past class if it was one
                let adv = if pc == b'[' { class_len(pat, p) } else { 1 };
                p += adv;
                t += 1;
                continue;
            }
            if pc == b'\\' && p + 1 < pat.len() && pat[p + 1].eq_ignore_ascii_case(&txt[t]) {
                p += 2;
                t += 1;
                continue;
            }
            if pc == txt[t].to_ascii_lowercase() {
                p += 1;
                t += 1;
                continue;
            }
        }
        if star_p != usize::MAX {
            p = star_p + 1;
            star_t += 1;
            t = star_t;
            continue;
        }
        return false;
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

/// Length in bytes of a `[...]` class starting at `pat[i]=='['`, or 1.
fn class_len(pat: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    if j < pat.len() && (pat[j] == b'!' || pat[j] == b'^') {
        j += 1;
    }
    if j < pat.len() && pat[j] == b']' {
        j += 1;
    }
    while j < pat.len() && pat[j] != b']' {
        j += 1;
    }
    if j < pat.len() {
        j + 1
    } else {
        1
    }
}

/// Does `txt` char match a class/`?`/literal starting at `pat[i]`?
/// Returns true for `?`; caller handles `*`,`\`,literal separately.
fn class_match(pat: &[u8], i: usize, ch: u8) -> bool {
    if pat[i] != b'[' {
        return false;
    }
    let mut j = i + 1;
    let mut neg = false;
    if j < pat.len() && pat[j] == b'!' {
        neg = true;
        j += 1;
    }
    let mut matched = false;
    let mut first = true;
    while j < pat.len() && (pat[j] != b']' || first) {
        first = false;
        let lo = if pat[j] == b'\\' && j + 1 < pat.len() {
            j += 1;
            pat[j]
        } else {
            pat[j]
        };
        // range?
        if j + 2 < pat.len() && pat[j + 1] == b'-' && pat[j + 2] != b']' {
            let hi = if pat[j + 2] == b'\\' && j + 3 < pat.len() {
                pat[j + 3]
            } else {
                pat[j + 2]
            };
            let step = if pat[j + 2] == b'\\' { 4 } else { 3 };
            if ch >= lo && ch <= hi {
                matched = true;
            }
            j += step;
        } else {
            if ch == lo {
                matched = true;
            }
            j += 1;
        }
    }
    matched != neg
}

/// `fnmatch(pattern, name, FNM_CASEFOLD)`.
pub fn fnmatch(pattern: &str, name: &str) -> bool {
    fnmatch_here(pattern.as_bytes(), name.as_bytes())
}

// ---------------------------------------------------------------------------
// pkgcache.bin decoder (cache format v16, apt 2.8.x)
// ---------------------------------------------------------------------------

const PKG_SIG: u32 = 0x98FE_76DC;
const HASH_TABLES_OFF: usize = 680;

const SZ_GROUP: usize = 28;
const SZ_PACKAGE: usize = 44;
const SZ_RELEASE_FILE: usize = 64;
const SZ_PACKAGE_FILE: usize = 56;
const SZ_VERSION: usize = 88;
const SZ_DEPENDENCY: usize = 20;
const SZ_DEPENDENCY_DATA: usize = 16;
const SZ_PROVIDES: usize = 24;
const SZ_VER_FILE: usize = 24;

// dep types (pkgCache::Dep::DepType)
const DEP_DEPENDS: u8 = 1;
const DEP_PREDEPENDS: u8 = 2;
const DEP_SUGGESTS: u8 = 3;
const DEP_RECOMMENDS: u8 = 4;
const DEP_CONFLICTS: u8 = 5;
const DEP_REPLACES: u8 = 6;
const DEP_OBSOLETES: u8 = 7;
const DEP_DPKG_BREAKS: u8 = 8;
const DEP_ENHANCES: u8 = 9;

// compare-op flag bits
const OP_OR: u8 = 0x10;
const OP_MULTIARCH_IMPLICIT: u8 = 0x20;

// version MultiArch flags
const VER_MULTIARCH_ALL: u8 = 1;
const VER_MULTIARCH_FOREIGN: u8 = 2;
const VER_MULTIARCH_SAME: u8 = 4;
const VER_MULTIARCH_ALLOWED: u8 = 8;

// selected states (pkgCache::State::PkgSelectedState)
pub const SEL_UNKNOWN: u8 = 0;
pub const SEL_INSTALL: u8 = 1;
pub const SEL_HOLD: u8 = 2;
pub const SEL_DEINSTALL: u8 = 3;
pub const SEL_PURGE: u8 = 4;

// current states
const CUR_NOT_INSTALLED: u8 = 0;
const CUR_CONFIG_FILES: u8 = 5;
const CUR_INSTALLED: u8 = 6;

// pkg flags

#[derive(Debug, Clone)]
pub struct Dep {
    /// Index into `Cache::pkgs` of the resolved target package.
    pub target: usize,
    /// DependencyData.Version — required version string ("" = any).
    pub version: String,
    /// CompareOp byte (flags included).
    pub compare_op: u8,
    /// DepType.
    pub dep_type: u8,
}

impl Dep {
    fn is_negative(&self) -> bool {
        matches!(
            self.dep_type,
            DEP_DPKG_BREAKS | DEP_CONFLICTS | DEP_OBSOLETES
        )
    }
    fn is_critical(&self) -> bool {
        self.is_negative() || self.dep_type == DEP_DEPENDS || self.dep_type == DEP_PREDEPENDS
    }
}

#[derive(Debug)]
pub struct Provide {
    /// Package that owns the providing version.
    pub pkg: usize,
    /// Version index (into `Cache::versions`) that carries the provide.
    pub ver: usize,
    /// ProvideVersion string ("" when unversioned).
    pub version: String,
    pub flags: u8,
}

#[derive(Debug)]
pub struct Ver {
    /// Owning package index.
    pub pkg: usize,
    /// Version string.
    pub verstr: String,
    /// Section string ("" when absent).
    pub section: String,
    /// Version::MultiArch flags.
    pub multiarch: u8,
    /// Parsed priority.
    pub priority: u8,
    /// Flattened dependency alternatives (DependencyData chain).
    pub deps: Vec<Dep>,
    /// Provides owned by this version (indices into `provides`).
    pub provides: Vec<usize>,
    /// (PackageFile index, offset, size) records for record access.
    pub files: Vec<(usize, u64, u64)>,
    /// Release-file indices reachable via PackageFile.Release.
    pub releases: Vec<usize>,
}

impl Ver {
    /// `VerIterator::Arch()`.
    pub fn arch<'a>(&self, cache: &'a Cache) -> &'a str {
        if self.multiarch & VER_MULTIARCH_ALL != 0 {
            "all"
        } else {
            &cache.pkgs[self.pkg].arch
        }
    }
}

#[derive(Debug)]
pub struct Pkg {
    /// Group (name) index.
    pub group: usize,
    /// Architecture string (native arch for arch:all packages).
    pub arch: String,
    /// Version indices, VersionList order (highest first).
    pub versions: Vec<usize>,
    /// Index into `versions` of the installed version.
    pub current: Option<usize>,
    /// SelectedState.
    pub selected: u8,
    /// InstState (ok/reinstreq/hold...).
    pub instate: u8,
    /// CurrentState.
    pub curstate: u8,
    /// pkgCache::Flag bits cached in the package record.
    pub flags: u16,
    /// `pkgDepCache::StateCache::Flags & Flag::Auto` — set by
    /// `readStateFile` (extended_states) and `MarkAuto`.
    pub auto: bool,
    /// Raw map_pointer value — pool byte order == creation order.
    pub ord: u32,
    /// Provides indices owned by this package (any version).
    pub provides: Vec<usize>,
}

impl Pkg {
    /// `CurrentVer != 0` — installed (not config-files/not-installed).
    pub fn installed(&self) -> bool {
        self.current.is_some()
    }
    /// `PkgIterator::FullName(Pretty)`.
    pub fn full_name(&self, cache: &Cache, pretty: bool) -> String {
        let name = &cache.groups[self.group].name;
        if !pretty || (self.arch != "all" && self.arch != "any" && self.arch != cache.native_arch) {
            format!("{name}:{}", self.arch)
        } else {
            name.clone()
        }
    }
}

#[derive(Debug)]
pub struct Group {
    pub name: String,
    /// Package indices in group-chain order.
    pub pkgs: Vec<usize>,
}

#[derive(Debug)]
pub struct PkgFile {
    pub name: String,
    pub release: Option<usize>,
    pub index_type: String,
}

#[derive(Debug)]
pub struct RelFile {
    pub archive: String,
    pub codename: String,
    pub version: String,
    pub origin: String,
    pub label: String,
}

/// The decoded package cache.
pub struct Cache {
    pub native_arch: String,
    pub architectures: Vec<String>,
    pub groups: Vec<Group>,
    /// group name → group index
    pub group_by_name: HashMap<String, usize>,
    pub pkgs: Vec<Pkg>,
    pub versions: Vec<Ver>,
    pub provides: Vec<Provide>,
    pub pkgfiles: Vec<PkgFile>,
    pub relfiles: Vec<RelFile>,
    /// pkg hash iteration order (bucket, chain) — indices into `pkgs`.
    pkg_hash_order: Vec<usize>,
    /// group hash iteration order — indices into `groups`.
    grp_hash_order: Vec<usize>,
    /// creation order rank per pkg (byte-offset order).
    pub creation_rank: Vec<usize>,
    /// pkgcache.bin path used (for diagnostics/fallback decisions).
    pub source: CacheSource,
}

/// Where the cache data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheSource {
    /// Decoded from pkgcache.bin.
    Binary,
    /// Built from dpkg status + apt lists text files.
    Text,
}

// -- little-endian readers ---------------------------------------------------

fn ru32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}
fn ru64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

fn cstr_at(d: &[u8], off: usize) -> String {
    if off == 0 || off >= d.len() {
        return String::new();
    }
    let o = off;
    let end = d[o..]
        .iter()
        .position(|&c| c == 0)
        .map(|p| o + p)
        .unwrap_or(d.len());
    String::from_utf8_lossy(&d[o..end]).into_owned()
}

impl Cache {
    // -- iteration orders -----------------------------------------------------

    /// `GrpIterator` order: hash buckets ascending, chains sorted by
    /// `StringViewCompareFast` on the group name.
    pub fn group_order(&self) -> &[usize] {
        &self.grp_hash_order
    }

    /// `PkgIterator` order.
    pub fn pkg_order(&self) -> &[usize] {
        &self.pkg_hash_order
    }

    // -- lookups -------------------------------------------------------------

    /// `pkgCache::FindGrp`.
    pub fn find_group(&self, name: &str) -> Option<usize> {
        self.group_by_name.get(name).copied()
    }

    /// `GrpIterator::FindPkg`.
    pub fn group_find_pkg(&self, group: usize, arch: &str) -> Option<usize> {
        let g = &self.groups[group];
        if g.pkgs.is_empty() {
            return None;
        }
        // "any" returns the first package in the group.
        if arch == "any" {
            return g.pkgs.first().copied();
        }
        // "native" and "all" both resolve to the native architecture.
        let arch = if arch == "native" || arch == "all" {
            self.native_arch.as_str()
        } else {
            arch
        };
        g.pkgs.iter().copied().find(|&p| self.pkgs[p].arch == arch)
    }

    /// `pkgCache::FindPkg`.
    pub fn find_pkg(&self, name: &str, arch: &str) -> Option<usize> {
        let g = self.find_group(name)?;
        self.group_find_pkg(g, arch)
    }

    /// `GrpIterator::FindPreferredPkg`. `APT::BarbarianArchitectures`
    /// is unset by default and treated as empty here.
    pub fn find_preferred_pkg(&self, group: usize, prefer_non_virtual: bool) -> Option<usize> {
        let acceptable = |p: Option<usize>| -> Option<usize> {
            p.filter(|&p| !prefer_non_virtual || !self.pkgs[p].versions.is_empty())
        };
        if let Some(p) = acceptable(self.group_find_pkg(group, "native")) {
            return Some(p);
        }
        for a in &self.architectures {
            if let Some(p) = acceptable(self.group_find_pkg(group, a)) {
                return Some(p);
            }
        }
        if let Some(p) = acceptable(self.group_find_pkg(group, "none")) {
            return Some(p);
        }
        for &p in &self.groups[group].pkgs {
            if acceptable(Some(p)).is_some() {
                return Some(p);
            }
        }
        if prefer_non_virtual {
            return self.find_preferred_pkg(group, false);
        }
        None
    }

    /// `(*DepCache)[Pkg].CandidateVerIter` approximation: policy
    /// candidate = first version in VersionList (highest version).
    /// Versions are stored highest-first by the generator.
    pub fn candidate_ver(&self, pkg: usize) -> Option<usize> {
        self.pkgs[pkg].versions.first().copied()
    }

    /// `getInstalledVer` — CurrentVer.
    pub fn installed_ver(&self, pkg: usize) -> Option<usize> {
        self.pkgs[pkg].current
    }

    /// `DepCache->IsImportantDep(Dep)`.
    pub fn is_important_dep(&self, cfg: &Config, dep: &Dep, parent_ver: usize) -> bool {
        if dep.is_critical() {
            return true;
        }
        if dep.dep_type == DEP_RECOMMENDS {
            if config_bool(cfg, "APT::Install-Recommends", true) {
                return true;
            }
            let sec = &self.versions[parent_ver].section;
            if !sec.is_empty() && section_in_subtree(cfg, "APT::Install-Recommends-Sections", sec) {
                return true;
            }
        } else if dep.dep_type == DEP_SUGGESTS {
            return config_bool(cfg, "APT::Install-Suggests", false);
        }
        false
    }

    /// `DepIterator::IsSatisfied(VerIterator)`.
    fn dep_satisfied_ver(&self, dep: &Dep, ver: usize) -> bool {
        check_dep(
            Some(&self.versions[ver].verstr),
            dep.compare_op,
            if dep.version.is_empty() {
                None
            } else {
                Some(&dep.version)
            },
        )
    }

    /// `DepIterator::IsSatisfied(PrvIterator)`.
    fn dep_satisfied_prv(&self, dep: &Dep, prv: &Provide) -> bool {
        check_dep(
            if prv.version.is_empty() {
                None
            } else {
                Some(&prv.version)
            },
            dep.compare_op,
            if dep.version.is_empty() {
                None
            } else {
                Some(&dep.version)
            },
        )
    }

    /// `DepIterator::IsIgnorable(PkgIterator)` — negative deps on the
    /// dep-owner's own package/group are ignored (self-conflicts and
    /// implicit M-A group conflicts).
    fn dep_ignorable_pkg(
        &self,
        dep: &Dep,
        parent_pkg: usize,
        parent_ver: usize,
        target_pkg: usize,
    ) -> bool {
        if !dep.is_negative() {
            return false;
        }
        if self.pkgs[parent_pkg].group != self.pkgs[target_pkg].group {
            return false;
        }
        if parent_pkg == target_pkg {
            return true;
        }
        if self.versions[parent_ver].multiarch & VER_MULTIARCH_SAME == VER_MULTIARCH_SAME {
            return dep.compare_op & OP_MULTIARCH_IMPLICIT == 0;
        }
        false
    }

    /// `DepIterator::IsIgnorable(PrvIterator)`.
    fn dep_ignorable_prv(&self, dep: &Dep, parent_pkg: usize, prv: &Provide) -> bool {
        if !dep.is_negative() {
            return false;
        }
        if self.pkgs[prv.pkg].group == self.pkgs[parent_pkg].group {
            return true;
        }
        if dep.compare_op & OP_MULTIARCH_IMPLICIT != 0
            && self.pkgs[prv.pkg].group != self.pkgs[parent_pkg].group
        {
            return true;
        }
        false
    }

    /// `DepIterator::AllTargets` — every `(pkg, ver)` satisfying the
    /// dependency, in iteration order (target versions then provides).
    /// `parent_pkg`/`parent_ver` are the dependency owner's package and
    /// version (used by `IsIgnorable`).
    pub fn dep_targets(
        &self,
        dep: &Dep,
        parent_pkg: usize,
        parent_ver: usize,
    ) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        let target = dep.target;
        if target != usize::MAX && !self.dep_ignorable_pkg(dep, parent_pkg, parent_ver, target) {
            for &v in &self.pkgs[target].versions {
                if self.dep_satisfied_ver(dep, v) {
                    out.push((target, v));
                }
            }
        }
        if target != usize::MAX {
            for &pi in &self.pkgs[target].provides {
                let prv = &self.provides[pi];
                if prv.pkg == usize::MAX || prv.ver == usize::MAX {
                    continue;
                }
                if self.dep_ignorable_prv(dep, parent_pkg, prv) {
                    continue;
                }
                if self.dep_satisfied_prv(dep, prv) {
                    out.push((prv.pkg, prv.ver));
                }
            }
        }
        out
    }

    /// `DepIterator::AllTargets` restricted to installed current
    /// versions — the `workset2` set used by `DoMinimize`.
    pub fn dep_installed_targets(
        &self,
        dep: &Dep,
        parent_pkg: usize,
        parent_ver: usize,
    ) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for (pkg, ver) in self.dep_targets(dep, parent_pkg, parent_ver) {
            if self.pkgs[pkg].current == Some(ver) {
                out.push(pkg);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Small config helpers
// ---------------------------------------------------------------------------

fn config_bool(cfg: &Config, name: &str, default: bool) -> bool {
    cfg.find_b(name, default)
}

/// `ConfigValueInSubTree` + `SectionInSubTree` (apt-mark.cc verbatim).
fn config_value_in_subtree(cfg: &Config, subtree: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    cfg.subtree_values(subtree).iter().any(|v| v == needle)
}

fn section_in_subtree(cfg: &Config, subtree: &str, needle: &str) -> bool {
    if config_value_in_subtree(cfg, subtree, needle) {
        return true;
    }
    match needle.rfind('/') {
        None => config_value_in_subtree(cfg, subtree, &format!("/{needle}")),
        Some(sub) => config_value_in_subtree(cfg, subtree, &needle[sub + 1..]),
    }
}

// ---------------------------------------------------------------------------
// pkgcache.bin decoder (cache format v16)
// ---------------------------------------------------------------------------

struct BinCache<'a> {
    data: &'a [u8],
    // header fields
    hash_table_size: u32,
    group_sz: usize,
    package_sz: usize,
    version_sz: usize,
    dependency_sz: usize,
    dependency_data_sz: usize,
    provides_sz: usize,
    ver_file_sz: usize,
    package_file_sz: usize,
    release_file_sz: usize,
}

impl<'a> BinCache<'a> {
    fn string(&self, off: u32) -> String {
        cstr_at(self.data, off as usize)
    }
    fn grp_ptr(&self, val: u32) -> usize {
        val as usize * self.group_sz
    }
    fn pkg_ptr(&self, val: u32) -> usize {
        val as usize * self.package_sz
    }
    fn ver_ptr(&self, val: u32) -> usize {
        val as usize * self.version_sz
    }
    fn dep_ptr(&self, val: u32) -> usize {
        val as usize * self.dependency_sz
    }
    fn depdata_ptr(&self, val: u32) -> usize {
        val as usize * self.dependency_data_sz
    }
    fn prv_ptr(&self, val: u32) -> usize {
        val as usize * self.provides_sz
    }
    fn verfile_ptr(&self, val: u32) -> usize {
        val as usize * self.ver_file_sz
    }
    fn pkgfile_ptr(&self, val: u32) -> usize {
        val as usize * self.package_file_sz
    }
    fn relfile_ptr(&self, val: u32) -> usize {
        val as usize * self.release_file_sz
    }
}

/// Decode `pkgcache.bin` into a `Cache`. Returns `Err` when the file is
/// missing, truncated, or has an unexpected layout — the caller then
/// falls back to building the cache from text sources.
pub fn decode_pkgcache(path: &Path, native_arch: &str) -> Result<Cache, String> {
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if data.len() < 680 {
        return Err("cache file too small".into());
    }
    if ru32(&data, 0) != PKG_SIG {
        return Err("bad signature".into());
    }
    // Header layout (LP64):
    //   0 u32 Signature | 4 u8 Major,Minor,Dirty | 8 u16 HeaderSz
    //  10 u8 sizes[11]: Group,Package,ReleaseFile,PackageFile,Version,
    //     Description,Dependency,DependencyData,Provides,VerFile,DescFile
    //  24 u32 GroupCount..DependsDataCount (6) | 48 u16 file counts (4)
    //  56 u32 ProvidesCount | 60 u32 FileList | 64 u32 RlsFileList
    //  68 u32 VerSysName | 72 u32 Architecture | 76 u32 Architectures
    //  80 u64 MaxVerFileSize | 88 u64 MaxDescFileSize
    //  96 Pools[24] x24B | 672 u32 HashTableSize | 676 u32 CacheFileSize
    let bc = BinCache {
        data: &data,
        hash_table_size: ru32(&data, 672),
        group_sz: data[10] as usize,
        package_sz: data[11] as usize,
        release_file_sz: data[12] as usize,
        package_file_sz: data[13] as usize,
        version_sz: data[14] as usize,
        dependency_sz: data[16] as usize,
        dependency_data_sz: data[17] as usize,
        provides_sz: data[18] as usize,
        ver_file_sz: data[19] as usize,
    };
    for (got, want) in [
        (bc.group_sz, SZ_GROUP),
        (bc.package_sz, SZ_PACKAGE),
        (bc.release_file_sz, SZ_RELEASE_FILE),
        (bc.package_file_sz, SZ_PACKAGE_FILE),
        (bc.version_sz, SZ_VERSION),
        (bc.dependency_sz, SZ_DEPENDENCY),
        (bc.dependency_data_sz, SZ_DEPENDENCY_DATA),
        (bc.provides_sz, SZ_PROVIDES),
        (bc.ver_file_sz, SZ_VER_FILE),
    ] {
        if got != want {
            return Err(format!("unexpected struct size {got} != {want}"));
        }
    }
    if bc.hash_table_size == 0 || bc.hash_table_size > (1 << 24) {
        return Err("implausible hash table size".into());
    }
    let n = bc.hash_table_size as usize;
    let grp_table = HASH_TABLES_OFF;
    let pkg_table = HASH_TABLES_OFF + 4 * n;
    if pkg_table + 4 * n > data.len() {
        return Err("hash tables out of bounds".into());
    }
    let in_bounds = |off: usize, sz: usize| off.checked_add(sz).is_some_and(|e| e <= data.len());

    let arch_str = bc.string(ru32(&data, 72));
    let native = if arch_str.is_empty() {
        native_arch.to_string()
    } else {
        arch_str
    };

    // ---- release files -----------------------------------------------------
    let mut relfiles: Vec<RelFile> = Vec::new();
    let mut rel_by_off: HashMap<usize, usize> = HashMap::new();
    let mut rp = ru32(&data, 64); // RlsFileList
    while rp != 0 {
        let roff = bc.relfile_ptr(rp);
        if !in_bounds(roff, SZ_RELEASE_FILE) {
            return Err("release file record out of bounds".into());
        }
        rel_by_off.insert(roff, relfiles.len());
        relfiles.push(RelFile {
            archive: bc.string(ru32(&data, roff + 4)),
            codename: bc.string(ru32(&data, roff + 8)),
            version: bc.string(ru32(&data, roff + 12)),
            origin: bc.string(ru32(&data, roff + 16)),
            label: bc.string(ru32(&data, roff + 20)),
        });
        rp = ru32(&data, roff + 52); // NextFile
    }

    // ---- package files -----------------------------------------------------
    let mut pkgfiles: Vec<PkgFile> = Vec::new();
    let mut pkgfile_by_off: HashMap<usize, usize> = HashMap::new();
    let mut fp = ru32(&data, 60); // FileList
    while fp != 0 {
        let foff = bc.pkgfile_ptr(fp);
        if !in_bounds(foff, SZ_PACKAGE_FILE) {
            return Err("package file record out of bounds".into());
        }
        let rel_ptr = ru32(&data, foff + 4);
        pkgfile_by_off.insert(foff, pkgfiles.len());
        pkgfiles.push(PkgFile {
            name: bc.string(ru32(&data, foff)),
            release: rel_by_off.get(&bc.relfile_ptr(rel_ptr)).copied(),
            index_type: bc.string(ru32(&data, foff + 16)),
        });
        fp = ru32(&data, foff + 44); // NextFile
    }

    // ---- packages (pkg hash order == iteration order) ----------------------
    let mut pkgs: Vec<Pkg> = Vec::new();
    let mut pkg_by_off: HashMap<usize, usize> = HashMap::new();
    for b in 0..n {
        let mut ptr = ru32(&data, pkg_table + 4 * b);
        while ptr != 0 {
            let off = bc.pkg_ptr(ptr);
            if !in_bounds(off, SZ_PACKAGE) {
                return Err("package record out of bounds".into());
            }
            if let std::collections::hash_map::Entry::Vacant(e) = pkg_by_off.entry(off) {
                e.insert(pkgs.len());
                pkgs.push(Pkg {
                    group: usize::MAX,
                    arch: bc.string(ru32(&data, off)),
                    versions: Vec::new(),
                    current: None,
                    selected: data[off + 28],
                    instate: data[off + 29],
                    curstate: data[off + 30],
                    flags: data[off + 36] as u16,
                    auto: false,
                    ord: ptr,
                    provides: Vec::new(),
                });
            }
            ptr = ru32(&data, off + 16); // NextPackage
        }
    }
    // PkgBegin order == pkg hash walk order == pkgs Vec order.
    let pkg_hash_order: Vec<usize> = (0..pkgs.len()).collect();

    // ---- groups ------------------------------------------------------------
    let mut groups: Vec<Group> = Vec::new();
    let mut group_by_name: HashMap<String, usize> = HashMap::new();
    let mut grp_order: Vec<usize> = Vec::new();
    let mut seen_grp: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for b in 0..n {
        let mut ptr = ru32(&data, grp_table + 4 * b);
        while ptr != 0 {
            let off = bc.grp_ptr(ptr);
            if !in_bounds(off, SZ_GROUP) {
                return Err("group record out of bounds".into());
            }
            if !seen_grp.insert(off) {
                break;
            }
            let name = bc.string(ru32(&data, off));
            let gi = groups.len();
            groups.push(Group {
                name: name.clone(),
                pkgs: Vec::new(),
            });
            group_by_name.insert(name, gi);
            grp_order.push(gi);
            let first = ru32(&data, off + 4);
            let last = ru32(&data, off + 8);
            let mut pp = first;
            loop {
                if pp == 0 {
                    break;
                }
                let poff = bc.pkg_ptr(pp);
                if !in_bounds(poff, SZ_PACKAGE) {
                    return Err("package chain out of bounds".into());
                }
                if let Some(&pi) = pkg_by_off.get(&poff) {
                    groups[gi].pkgs.push(pi);
                    if pkgs[pi].group == usize::MAX {
                        pkgs[pi].group = gi;
                    }
                }
                if pp == last {
                    break;
                }
                pp = ru32(&data, poff + 16); // NextPackage
            }
            ptr = ru32(&data, off + 12); // Group.Next
        }
    }

    // ---- versions ----------------------------------------------------------
    let mut versions: Vec<Ver> = Vec::new();
    let mut ver_by_off: HashMap<usize, usize> = HashMap::new();
    let mut ver_offs: Vec<usize> = Vec::new(); // vidx -> raw byte offset
    for (pidx, pkg) in pkgs.iter_mut().enumerate() {
        let poff = bc.pkg_ptr(pkg.ord);
        let mut vp = ru32(&data, poff + 4); // VersionList
        let cur_ptr = ru32(&data, poff + 8); // CurrentVer
        while vp != 0 {
            let voff = bc.ver_ptr(vp);
            if !in_bounds(voff, SZ_VERSION) {
                return Err("version record out of bounds".into());
            }
            let vidx = match ver_by_off.get(&voff) {
                Some(&i) => i,
                None => {
                    let i = versions.len();
                    ver_by_off.insert(voff, i);
                    versions.push(Ver {
                        pkg: pidx,
                        verstr: bc.string(ru32(&data, voff)),
                        section: bc.string(ru32(&data, voff + 4)),
                        multiarch: data[voff + 16],
                        priority: data[voff + 72],
                        deps: Vec::new(),
                        provides: Vec::new(),
                        files: Vec::new(),
                        releases: Vec::new(),
                    });
                    ver_offs.push(voff);
                    // VerFile chain -> (pkgfile, offset, size)
                    let mut vf = ru32(&data, voff + 20); // FileList
                    while vf != 0 {
                        let vfoff = bc.verfile_ptr(vf);
                        if !in_bounds(vfoff, SZ_VER_FILE) {
                            return Err("verfile record out of bounds".into());
                        }
                        let foff = bc.pkgfile_ptr(ru32(&data, vfoff));
                        if let Some(&fi) = pkgfile_by_off.get(&foff) {
                            versions[i].files.push((
                                fi,
                                ru64(&data, vfoff + 8),
                                ru64(&data, vfoff + 16),
                            ));
                        }
                        vf = ru32(&data, vfoff + 4); // NextFile
                    }
                    i
                }
            };
            pkg.versions.push(vidx);
            if vp == cur_ptr {
                pkg.current = Some(vidx);
            }
            vp = ru32(&data, voff + 24); // NextVer
        }
    }

    // ---- provides ----------------------------------------------------------
    let mut provides: Vec<Provide> = Vec::new();
    let mut prv_by_off: HashMap<usize, usize> = HashMap::new();
    let decode_prv = |proff: usize,
                      provides: &mut Vec<Provide>,
                      prv_by_off: &mut HashMap<usize, usize>,
                      bc: &BinCache,
                      data: &[u8],
                      vers: &[Ver],
                      ver_by_off: &HashMap<usize, usize>|
     -> Option<usize> {
        if !in_bounds(proff, SZ_PROVIDES) {
            return None;
        }
        if let Some(&i) = prv_by_off.get(&proff) {
            return Some(i);
        }
        let _parent = ru32(data, proff);
        let ver = ru32(data, proff + 4);
        let i = provides.len();
        prv_by_off.insert(proff, i);
        // Provides.ParentPkg is the *provided name* package; the provider
        // is reached via Version -> its ParentPkg.
        let ver_i = ver_by_off
            .get(&bc.ver_ptr(ver))
            .copied()
            .unwrap_or(usize::MAX);
        provides.push(Provide {
            pkg: if ver_i != usize::MAX {
                vers[ver_i].pkg
            } else {
                usize::MAX
            },
            ver: ver_i,
            version: bc.string(ru32(data, proff + 8)),
            flags: data[proff + 12],
        });
        Some(i)
    };
    // pkg-level provides (Package.ProvidesList via NextProvides)
    for pkg in pkgs.iter_mut() {
        let poff = bc.pkg_ptr(pkg.ord);
        let mut pr = ru32(&data, poff + 24);
        while pr != 0 {
            let proff = bc.prv_ptr(pr);
            match decode_prv(
                proff,
                &mut provides,
                &mut prv_by_off,
                &bc,
                &data,
                &versions,
                &ver_by_off,
            ) {
                Some(i) => pkg.provides.push(i),
                None => return Err("provides record out of bounds".into()),
            }
            pr = ru32(&data, proff + 16); // NextProvides
        }
    }
    // version-level provides (Version.ProvidesList via NextPkgProv)
    for pkg in pkgs.iter() {
        let vers = pkg.versions.clone();
        for vidx in vers {
            let voff = ver_offs[vidx];
            let mut pr = ru32(&data, voff + 40);
            while pr != 0 {
                let proff = bc.prv_ptr(pr);
                match decode_prv(
                    proff,
                    &mut provides,
                    &mut prv_by_off,
                    &bc,
                    &data,
                    &versions,
                    &ver_by_off,
                ) {
                    Some(i) => versions[vidx].provides.push(i),
                    None => return Err("provides record out of bounds".into()),
                }
                pr = ru32(&data, proff + 20); // NextPkgProv
            }
        }
    }

    // ---- dependencies ------------------------------------------------------
    for vidx in 0..versions.len() {
        let voff = ver_offs[vidx];
        let mut dp = ru32(&data, voff + 32); // DependsList
        while dp != 0 {
            let doff = bc.dep_ptr(dp);
            if !in_bounds(doff, SZ_DEPENDENCY) {
                return Err("dependency record out of bounds".into());
            }
            // Each Dependency record references exactly one DependencyData
            // (the dep spec). DependencyData.NextData chains the dedup'd
            // spec list of the *target* package's RevDepends — not
            // alternatives — so it must not be walked here. OR'd
            // alternatives are separate Dependency records.
            let dd = ru32(&data, doff); // DependencyData
            let ddoff = bc.depdata_ptr(dd);
            if dd != 0 {
                if !in_bounds(ddoff, SZ_DEPENDENCY_DATA) {
                    return Err("dependency data out of bounds".into());
                }
                let target = ru32(&data, ddoff + 4);
                versions[vidx].deps.push(Dep {
                    target: pkg_by_off
                        .get(&bc.pkg_ptr(target))
                        .copied()
                        .unwrap_or(usize::MAX),
                    version: bc.string(ru32(&data, ddoff)),
                    compare_op: data[ddoff + 9],
                    dep_type: data[ddoff + 8],
                });
            }
            dp = ru32(&data, doff + 12); // NextDepends
        }
    }

    // creation order rank: pool offsets are monotonic per type
    let mut creation_rank = vec![0usize; pkgs.len()];
    let mut order: Vec<usize> = (0..pkgs.len()).collect();
    order.sort_by_key(|&i| pkgs[i].ord);
    for (rank, &i) in order.iter().enumerate() {
        creation_rank[i] = rank;
    }

    Ok(Cache {
        native_arch: native,
        architectures: Vec::new(), // filled by caller from config
        groups,
        group_by_name,
        pkgs,
        versions,
        provides,
        pkgfiles,
        relfiles,
        pkg_hash_order,
        grp_hash_order: grp_order,
        creation_rank,
        source: CacheSource::Binary,
    })
}

// ---------------------------------------------------------------------------
// Text-source cache fallback (pkgCacheGenerator approximation)
// ---------------------------------------------------------------------------

/// One parsed deb822 stanza field set (Package/Version records).
struct Stanza {
    fields: Vec<(String, String)>,
}

impl Stanza {
    fn get(&self, key: &str) -> Option<&str> {
        // last occurrence wins for single-valued fields in apt's parser?
        // pkgTagSection::Find returns the FIRST occurrence.
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    fn get_all(&self, key: &str) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

/// Parse a deb822-style document into stanzas (blank-line separated,
/// `Key: value` with space/tab continuation lines).
fn parse_deb822(text: &str) -> Vec<Stanza> {
    let mut stanzas = Vec::new();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut cur_key: Option<String> = None;
    let mut cur_val = String::new();
    let flush_field =
        |fields: &mut Vec<(String, String)>, key: &mut Option<String>, val: &mut String| {
            if let Some(k) = key.take() {
                fields.push((k, std::mem::take(val)));
            }
        };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush_field(&mut fields, &mut cur_key, &mut cur_val);
            if !fields.is_empty() {
                stanzas.push(Stanza {
                    fields: std::mem::take(&mut fields),
                });
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(k) = cur_key.as_mut() {
                if !cur_val.is_empty() {
                    cur_val.push('\n');
                }
                cur_val.push_str(line.trim_start());
                let _ = k;
            }
            continue;
        }
        flush_field(&mut fields, &mut cur_key, &mut cur_val);
        if let Some((k, v)) = line.split_once(':') {
            cur_key = Some(k.trim().to_string());
            cur_val = v.trim().to_string();
        }
    }
    flush_field(&mut fields, &mut cur_key, &mut cur_val);
    if !fields.is_empty() {
        stanzas.push(Stanza { fields });
    }
    stanzas
}

/// Parse a dependency relation list: `a (>= 1) | b, c (<< 2)`.
/// Returns flattened `(name, version, op)` triples; `|` alternatives
/// carry the Or flag in `op`.
fn parse_depends(text: &str) -> Vec<(String, String, u8)> {
    let mut out = Vec::new();
    for group in text.split(',') {
        let mut first = true;
        for alt in group.split('|') {
            let alt = alt.trim();
            if alt.is_empty() {
                continue;
            }
            let (namepart, verpart) = match alt.find('(') {
                Some(i) => {
                    let close = alt.rfind(')').unwrap_or(alt.len());
                    (&alt[..i], Some(&alt[i + 1..close]))
                }
                None => (alt, None),
            };
            // strip arch qualifier / profile restrictions
            let mut name = namepart.trim().to_string();
            if let Some(colon) = name.rfind(':') {
                let suffix = &name[colon + 1..];
                if !suffix.is_empty()
                    && suffix
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '*' || c == '?')
                    && !suffix.contains(' ')
                {
                    name.truncate(colon);
                }
            }
            if let Some(p) = name.find(' ') {
                name.truncate(p);
            }
            let (ver, op) = match verpart {
                None => (String::new(), 0u8),
                Some(v) => {
                    let v = v.trim();
                    let (o, rest) = if let Some(r) = v.strip_prefix("<<") {
                        (DEP_OP_LESS, r)
                    } else if let Some(r) = v.strip_prefix("<=") {
                        (DEP_OP_LESSEQ, r)
                    } else if let Some(r) = v.strip_prefix(">>") {
                        (DEP_OP_GREATER, r)
                    } else if let Some(r) = v.strip_prefix(">=") {
                        (DEP_OP_GREATEREQ, r)
                    } else if let Some(r) = v.strip_prefix("!=") {
                        (DEP_OP_NOTEQ, r)
                    } else if let Some(r) = v.strip_prefix('=') {
                        (DEP_OP_EQUALS, r)
                    } else {
                        (DEP_OP_EQUALS, v)
                    };
                    (rest.trim().to_string(), o)
                }
            };
            let mut opbits = op;
            if !first {
                opbits |= OP_OR;
            }
            out.push((name, ver, opbits));
            first = false;
        }
    }
    out
}

const DEP_OP_LESSEQ: u8 = 0x1;
const DEP_OP_GREATEREQ: u8 = 0x2;
const DEP_OP_LESS: u8 = 0x3;
const DEP_OP_GREATER: u8 = 0x4;
const DEP_OP_EQUALS: u8 = 0x5;
const DEP_OP_NOTEQ: u8 = 0x6;

/// Parse `Provides:`-style `name (= ver), name2` list.
fn parse_provides(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (name, ver) = match item.find('(') {
            Some(i) => {
                let close = item.rfind(')').unwrap_or(item.len());
                let v = item[i + 1..close].trim();
                let v = v.strip_prefix('=').map(str::trim).unwrap_or(v);
                (item[..i].trim().to_string(), v.to_string())
            }
            None => (item.to_string(), String::new()),
        };
        out.push((name, ver));
    }
    out
}

fn selected_from_status(status: &str) -> u8 {
    let want = status.split_whitespace().next().unwrap_or("");
    match want {
        "install" => SEL_INSTALL,
        "hold" => SEL_HOLD,
        "deinstall" => SEL_DEINSTALL,
        "purge" => SEL_PURGE,
        _ => SEL_UNKNOWN,
    }
}

fn instate_from_status(status: &str) -> u8 {
    let flag = status.split_whitespace().nth(1).unwrap_or("");
    match flag {
        "ok" => 0,
        "reinstreq" => 1,
        "hold" => 2,
        "hold-reinstreq" => 3,
        _ => 0,
    }
}

fn curstate_from_status(status: &str) -> u8 {
    let st = status.split_whitespace().nth(2).unwrap_or("");
    // status words may contain '-'; take everything after 2nd space
    let parts: Vec<&str> = status.splitn(3, ' ').collect();
    let third = if parts.len() == 3 {
        parts[2]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(|c: char| !c.is_ascii_alphabetic() && c != '-')
    } else {
        st
    };
    match third {
        "not-installed" => CUR_NOT_INSTALLED,
        "config-files" => CUR_CONFIG_FILES,
        "unpacked" => 1,
        "half-configured" => 2,
        "half-installed" => 4,
        "installed" => CUR_INSTALLED,
        "triggers-awaited" => 7,
        "triggers-pending" => 8,
        _ => CUR_NOT_INSTALLED,
    }
}

/// Build the in-memory cache from dpkg status + apt lists (text).
/// Approximation of `pkgCacheGenerator::MakeStatusCache`: packages are
/// created in first-seen order across index files then the status file
/// (the real order interleaves differently; only `minimize-manual`
/// listing order is affected).
fn build_text_cache(cfg: &Config, native_arch: &str) -> Result<Cache, String> {
    let mut cache = Cache {
        native_arch: native_arch.to_string(),
        architectures: cfg
            .find_vector("APT::Architectures", "", false)
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect(),
        groups: Vec::new(),
        group_by_name: HashMap::new(),
        pkgs: Vec::new(),
        versions: Vec::new(),
        provides: Vec::new(),
        pkgfiles: Vec::new(),
        relfiles: Vec::new(),
        pkg_hash_order: Vec::new(),
        grp_hash_order: Vec::new(),
        creation_rank: Vec::new(),
        source: CacheSource::Text,
    };
    if cache.architectures.is_empty() {
        cache.architectures.push(native_arch.to_string());
    }

    // pkg lookup helpers operating on (group,arch)
    let mut next_ord = 1u32;
    let find_or_create_group = |cache: &mut Cache, name: &str| -> usize {
        if let Some(&g) = cache.group_by_name.get(name) {
            return g;
        }
        let g = cache.groups.len();
        cache.groups.push(Group {
            name: name.to_string(),
            pkgs: Vec::new(),
        });
        cache.group_by_name.insert(name.to_string(), g);
        g
    };
    // returns pkg index for (name, arch-as-written); arch "all"->native
    let find_or_create_pkg =
        |cache: &mut Cache, next_ord: &mut u32, name: &str, arch: &str| -> usize {
            let g = find_or_create_group(cache, name);
            let want = if arch == "all" || arch.is_empty() {
                cache.native_arch.clone()
            } else {
                arch.to_string()
            };
            for &p in &cache.groups[g].pkgs {
                if cache.pkgs[p].arch == want {
                    return p;
                }
            }
            let p = cache.pkgs.len();
            cache.pkgs.push(Pkg {
                group: g,
                arch: want,
                versions: Vec::new(),
                current: None,
                selected: SEL_UNKNOWN,
                instate: 0,
                curstate: CUR_NOT_INSTALLED,
                flags: 0,
                auto: false,
                ord: {
                    let o = *next_ord;
                    *next_ord += 1;
                    o
                },
                provides: Vec::new(),
            });
            cache.groups[g].pkgs.push(p);
            p
        };

    // -- index files (Package lists) -----------------------------------------
    let lists_dir = cfg.find_dir("Dir::State::lists", "/var/lib/apt/lists");
    let mut index_files: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(&lists_dir) {
        for e in rd.flatten() {
            let p = e.path();
            let fname = p.file_name().unwrap_or_default().to_string_lossy();
            if fname.ends_with("_Packages")
                || fname.ends_with("_Packages.gz")
                || fname.ends_with("_Packages.xz")
                || fname.ends_with("_Packages.zst")
                || fname.ends_with("_Packages.bz2")
                || fname.ends_with("_Packages.lz4")
            {
                index_files.push(p);
            }
        }
    }
    index_files.sort();

    // collect (pkg, stanza) pairs; deps resolved after all pkgs exist
    struct PendingVer {
        pkg: usize,
        stanza: Stanza,
        is_current: bool,
        ver: usize,
    }
    let mut pending: Vec<PendingVer> = Vec::new();

    let ingest_stanza = |cache: &mut Cache,
                         next_ord: &mut u32,
                         stanza: &Stanza,
                         is_status: bool,
                         pending: &mut Vec<PendingVer>| {
        let Some(name) = stanza.get("Package") else {
            return;
        };
        let arch = stanza.get("Architecture").unwrap_or("");
        let p = find_or_create_pkg(cache, next_ord, name, arch);
        if is_status {
            if let Some(st) = stanza.get("Status") {
                cache.pkgs[p].selected = selected_from_status(st);
                cache.pkgs[p].instate = instate_from_status(st);
                cache.pkgs[p].curstate = curstate_from_status(st);
            }
            if stanza.get("Essential").is_some() {
                cache.pkgs[p].flags |= 1 << 3; // Flag::Essential
            }
        }
        pending.push(PendingVer {
            pkg: p,
            stanza: Stanza {
                fields: stanza.fields.clone(),
            },
            is_current: is_status,
            ver: usize::MAX,
        });
    };

    for path in &index_files {
        let Ok(raw) = fs::read(path) else {
            continue;
        };
        let text =
            decompress_bytes(&raw).unwrap_or_else(|| String::from_utf8_lossy(&raw).into_owned());
        for st in parse_deb822(&text) {
            ingest_stanza(&mut cache, &mut next_ord, &st, false, &mut pending);
        }
    }

    // -- dpkg status ----------------------------------------------------------
    let status_path = cfg.find_file("Dir::State::status", "/var/lib/dpkg/status");
    if let Ok(raw) = fs::read(&status_path) {
        let text = String::from_utf8_lossy(&raw);
        for st in parse_deb822(&text) {
            ingest_stanza(&mut cache, &mut next_ord, &st, true, &mut pending);
        }
    }

    // -- materialize versions ---------------------------------------------------
    for pv in pending.iter_mut() {
        let stanza = &pv.stanza;
        let Some(verstr) = stanza.get("Version") else {
            continue;
        };
        // merge with an existing version record of the same version
        // string (status + list entries for the same version unify)
        if let Some(&existing) = cache.pkgs[pv.pkg]
            .versions
            .iter()
            .find(|&&v| cache.versions[v].verstr == verstr)
        {
            pv.ver = existing;
            if pv.is_current {
                cache.pkgs[pv.pkg].current = Some(existing);
            }
            continue;
        }
        let multiarch = match stanza.get("Multi-Arch") {
            Some("all") | Some("foreign") => VER_MULTIARCH_ALL | VER_MULTIARCH_FOREIGN,
            Some("same") => VER_MULTIARCH_SAME,
            Some("allowed") => VER_MULTIARCH_ALLOWED,
            _ => {
                if stanza.get("Architecture") == Some("all") {
                    VER_MULTIARCH_ALL
                } else {
                    0
                }
            }
        };
        let vidx = cache.versions.len();
        cache.versions.push(Ver {
            pkg: pv.pkg,
            verstr: verstr.to_string(),
            section: stanza.get("Section").unwrap_or("").to_string(),
            multiarch,
            priority: 0,
            deps: Vec::new(),
            provides: Vec::new(),
            files: Vec::new(),
            releases: Vec::new(),
        });
        cache.pkgs[pv.pkg].versions.push(vidx);
        pv.ver = vidx;
        if pv.is_current {
            cache.pkgs[pv.pkg].current = Some(vidx);
        }
    }

    // sort each pkg's versions highest-first (generator order)
    for p in &mut cache.pkgs {
        let versions = &cache.versions;
        p.versions.sort_by(|&a, &b| {
            // descending by Debian version compare
            cmp_version(&versions[b].verstr, &versions[a].verstr).cmp(&0)
        });
        // fix current index after resort
        if let Some(cur_ver_str) = p.current.map(|v| cache.versions[v].verstr.clone()) {
            p.current = p
                .versions
                .iter()
                .position(|&v| cache.versions[v].verstr == cur_ver_str);
        }
    }

    // -- deps + provides --------------------------------------------------------
    let dep_fields: [(&str, u8); 9] = [
        ("Depends", DEP_DEPENDS),
        ("Pre-Depends", DEP_PREDEPENDS),
        ("Suggests", DEP_SUGGESTS),
        ("Recommends", DEP_RECOMMENDS),
        ("Conflicts", DEP_CONFLICTS),
        ("Replaces", DEP_REPLACES),
        ("Obsoletes", DEP_OBSOLETES),
        ("Breaks", DEP_DPKG_BREAKS),
        ("Enhances", DEP_ENHANCES),
    ];
    for pv in &pending {
        let vidx = pv.ver;
        if vidx == usize::MAX {
            continue;
        }
        for (field, dtype) in dep_fields {
            for val in pv.stanza.get_all(field) {
                for (name, ver, opbits) in parse_depends(val) {
                    if name.is_empty() {
                        continue;
                    }
                    // resolve target pkg: prefer native arch then any
                    let target = resolve_dep_target(&mut cache, &mut next_ord, &name);
                    cache.versions[vidx].deps.push(Dep {
                        target,
                        version: ver,
                        compare_op: opbits,
                        dep_type: dtype,
                    });
                }
            }
        }
        for val in pv.stanza.get_all("Provides") {
            for (name, ver) in parse_provides(val) {
                if name.is_empty() {
                    continue;
                }
                let target = resolve_dep_target(&mut cache, &mut next_ord, &name);
                let pidx = cache.provides.len();
                cache.provides.push(Provide {
                    pkg: pv.pkg,
                    ver: vidx,
                    version: ver,
                    flags: 0,
                });
                // pkg-level provides are indexed by the *provided name*
                // package (Provides.ParentPkg), version-level by provider.
                cache.pkgs[target].provides.push(pidx);
                cache.versions[vidx].provides.push(pidx);
            }
        }
    }

    // provides create implicit reverse deps? No — provides only.
    // NOTE: `resolve_dep_target` may create blank pkgs (like the real
    // generator) — they have no versions.

    // pkg hash order for text cache: creation order is our best
    // approximation of the real hash order; use creation order for both.
    let mut order: Vec<usize> = (0..cache.pkgs.len()).collect();
    order.sort_by_key(|&i| cache.pkgs[i].ord);
    cache.pkg_hash_order = order.clone();
    cache.grp_hash_order = (0..cache.groups.len()).collect();
    cache.creation_rank = vec![0; cache.pkgs.len()];
    for (rank, &i) in order.iter().enumerate() {
        cache.creation_rank[i] = rank;
    }
    Ok(cache)
}

/// Resolve a dependency target name to a pkg index, creating a blank
/// package (no versions) when unknown — mirroring `NewPackage` for dep
/// targets. Prefers the native-arch sibling.
fn resolve_dep_target(cache: &mut Cache, next_ord: &mut u32, name: &str) -> usize {
    // strip any :arch qualifier already handled by caller? parse_depends
    // stripped it. Handle "name:arch" just in case.
    let (base, arch) = match name.rfind(':') {
        Some(i) if !name[i + 1..].contains(' ') => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    if let Some(&g) = cache.group_by_name.get(base) {
        // prefer native
        for &p in &cache.groups[g].pkgs {
            if cache.pkgs[p].arch == cache.native_arch {
                return p;
            }
        }
        if !arch.is_empty() {
            for &p in &cache.groups[g].pkgs {
                if cache.pkgs[p].arch == arch {
                    return p;
                }
            }
        }
        if let Some(&p) = cache.groups[g].pkgs.first() {
            return p;
        }
    }
    // create blank pkg in a new group
    let g = cache.groups.len();
    cache.groups.push(Group {
        name: base.to_string(),
        pkgs: Vec::new(),
    });
    cache.group_by_name.insert(base.to_string(), g);
    let want = if arch.is_empty() || arch == "all" || arch == "any" {
        cache.native_arch.clone()
    } else {
        arch.to_string()
    };
    let p = cache.pkgs.len();
    cache.pkgs.push(Pkg {
        group: g,
        arch: want,
        versions: Vec::new(),
        current: None,
        selected: SEL_UNKNOWN,
        instate: 0,
        curstate: CUR_NOT_INSTALLED,
        flags: 0,
        auto: false,
        ord: {
            let o = *next_ord;
            *next_ord += 1;
            o
        },
        provides: Vec::new(),
    });
    cache.groups[g].pkgs.push(p);
    p
}

fn decompress_bytes(raw: &[u8]) -> Option<String> {
    use std::io::Read;
    let mut out = Vec::new();
    if raw.len() > 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        flate2::read::GzDecoder::new(raw)
            .read_to_end(&mut out)
            .ok()?;
    } else if raw.len() > 3 && &raw[..3] == b"BZh" {
        bzip2::read::BzDecoder::new(raw)
            .read_to_end(&mut out)
            .ok()?;
    } else if raw.len() > 6 && &raw[..6] == b"\xfd7zXZ\x00" {
        xz2::read::XzDecoder::new(raw).read_to_end(&mut out).ok()?;
    } else if raw.len() > 4 && &raw[..4] == b"\x28\xb5\x2f\xfd" {
        zstd::stream::decode_all(raw).ok()?;
    } else if raw.len() > 8 && &raw[..4] == b"\x04\x22\x4d\x18" {
        lz4_flex::frame::FrameDecoder::new(raw)
            .read_to_end(&mut out)
            .ok()?;
    } else {
        return Some(String::from_utf8_lossy(raw).into_owned());
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

// ---------------------------------------------------------------------------
// Cache loading (decode pkgcache.bin, else text fallback)
// ---------------------------------------------------------------------------

fn empty_cache(native_arch: &str, cfg: &Config) -> Cache {
    Cache {
        native_arch: native_arch.to_string(),
        architectures: cfg
            .find_vector("APT::Architectures", "", false)
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect(),
        groups: Vec::new(),
        group_by_name: HashMap::new(),
        pkgs: Vec::new(),
        versions: Vec::new(),
        provides: Vec::new(),
        pkgfiles: Vec::new(),
        relfiles: Vec::new(),
        pkg_hash_order: Vec::new(),
        grp_hash_order: Vec::new(),
        creation_rank: Vec::new(),
        source: CacheSource::Text,
    }
}

/// Load the cache: prefer the real pkgcache.bin when valid; otherwise
/// build the in-memory equivalent from dpkg status + apt lists.
/// Applies extended_states (auto marks) and `APT::Architectures`.
pub fn load_cache(cfg: &Config) -> Result<Cache, String> {
    let cache_file = cfg.find_file("Dir::Cache::pkgcache", "");
    let cache_path = std::path::Path::new(&cache_file);
    let native_arch = {
        let a = cfg.find("APT::Architecture", "");
        if a.is_empty() {
            // pkgInitSystem-like default: `dpkg --print-architecture`
            std::process::Command::new("dpkg")
                .args(["--print-architecture"])
                .output()
                .ok()
                .and_then(|o| {
                    if o.status.success() {
                        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "amd64".to_string())
        } else {
            a
        }
    };

    let mut cache = if cache_path.exists() {
        match decode_pkgcache(cache_path, &native_arch) {
            Ok(c) if !c.pkgs.is_empty() => c,
            _ => build_text_cache(cfg, &native_arch)
                .unwrap_or_else(|_| empty_cache(&native_arch, cfg)),
        }
    } else {
        build_text_cache(cfg, &native_arch).unwrap_or_else(|_| empty_cache(&native_arch, cfg))
    };
    cache.architectures = cfg
        .find_vector("APT::Architectures", "", false)
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    if cache.architectures.is_empty() {
        cache.architectures.push(native_arch.clone());
    }

    // extended_states: "Package: x\nArchitecture: y\nAuto-Installed: 1"
    let es_path = cfg.find_file("Dir::State::extended_states", "");
    if let Ok(raw) = fs::read(&es_path) {
        let text = String::from_utf8_lossy(&raw);
        let mut pkg_name = String::new();
        let mut arch = String::new();
        let mut auto = false;
        let flush = |name: &str, arch: &str, auto: bool, cache: &mut Cache| {
            if name.is_empty() {
                return;
            }
            let arch = if arch.is_empty() { "native" } else { arch };
            if let Some(p) = cache.find_pkg(name, arch) {
                cache.pkgs[p].auto = auto;
            }
        };
        for line in text.lines() {
            if line.trim().is_empty() {
                flush(&pkg_name, &arch, auto, &mut cache);
                pkg_name.clear();
                arch.clear();
                auto = false;
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                match k.trim() {
                    "Package" => pkg_name = v.trim().to_string(),
                    "Architecture" => arch = v.trim().to_string(),
                    "Auto-Installed" => auto = v.trim() == "1",
                    _ => {}
                }
            }
        }
        flush(&pkg_name, &arch, auto, &mut cache);
    }
    Ok(cache)
}

// ---------------------------------------------------------------------------
// Name resolution (CacheSetHelper::pkgFromString approximation)
// ---------------------------------------------------------------------------

/// Resolve a command-line package spec to cache pkg indices.
/// Handles: exact name, name:arch, glob patterns, virtual provides,
/// tasks (approximation: skipped unless implemented), and regex.
pub fn resolve_specs(cache: &Cache, specs: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for spec in specs {
        for p in resolve_one(cache, spec) {
            if seen.insert(p) {
                out.push(p);
            }
        }
    }
    out
}

fn resolve_one(cache: &Cache, spec: &str) -> Vec<usize> {
    // exact name[:arch]
    let (name, arch) = match spec.rfind(':') {
        Some(i) if !spec[i + 1..].is_empty() => (&spec[..i], Some(&spec[i + 1..])),
        _ => (spec, None),
    };
    // glob?
    let is_glob = spec.contains('*') || spec.contains('?') || spec.contains('[');
    if is_glob {
        return glob_pkgs(cache, spec);
    }
    if let Some(&g) = cache.group_by_name.get(name) {
        let mut res: Vec<usize> = cache.groups[g].pkgs.clone();
        if let Some(a) = arch {
            res.retain(|&p| cache.pkgs[p].arch == a);
        } else {
            // prefer native arch variant only for display? Keep all arch
            // variants like apt does (PackageFromString returns all).
        }
        if !res.is_empty() {
            return res;
        }
    }
    // Virtual/provided names are themselves package entries in the cache
    // (Provides.ParentPkg), so the group lookup above already covers them.
    Vec::new()
}

fn glob_pkgs(cache: &Cache, pat: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for (gname, &g) in &cache.group_by_name {
        if fnmatch(pat, gname) {
            out.extend(cache.groups[g].pkgs.iter().copied());
        }
    }
    out.sort_by_key(|&p| cache.pkgs[p].ord);
    out
}

// ---------------------------------------------------------------------------
// Name resolution — faithful PackageFromString chain
// ---------------------------------------------------------------------------

/// Order pkgs are visited when scanning groups: group hash order for the
/// binary cache, creation order for the text cache.
fn group_scan_order(cache: &Cache) -> Vec<usize> {
    cache.grp_hash_order.clone()
}

/// `GrpIterator::FindPkg(arch)`.
fn grp_find_pkg(cache: &Cache, group: usize, arch: &str) -> Option<usize> {
    cache.group_find_pkg(group, arch)
}

/// `PackageFromPackageName` — exact `name` or `name:arch`.
/// Returns pkgs in group-chain order (usually 0 or 1).
fn pkg_from_name(cache: &Cache, spec: &str, _diags: &Diags) -> Vec<usize> {
    let (name, arch) = split_arch(spec);
    let mut arch = arch.unwrap_or_default();
    if arch == "all" || arch == "native" {
        arch = cache.native_arch.clone();
    }
    if let Some(g) = cache.find_group(&name) {
        if arch.is_empty() {
            if let Some(p) = cache.find_preferred_pkg(g, false) {
                return vec![p];
            }
        } else {
            // arch may contain glob ('linux-*'); match against pkg arch
            let is_global = arch.contains('*');
            let mut found = Vec::new();
            for &p in &cache.groups[g].pkgs {
                if arch_match(&arch, &cache.pkgs[p].arch) {
                    found.push(p);
                    if !is_global {
                        break;
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
        }
    }
    // canNotFindPkgName — virtual/provided names resolve through groups
    // already (provides create group entries), so nothing more to do.
    Vec::new()
}

fn split_arch(spec: &str) -> (String, Option<String>) {
    match spec.rfind(':') {
        Some(i) if i > 0 => (spec[..i].to_string(), Some(spec[i + 1..].to_string())),
        _ => (spec.to_string(), None),
    }
}

/// `APT::CacheFilter::PackageArchitectureMatchesSpecification` —
/// supports exact arch, `any`, `native`, and `*` globs.
fn arch_match(spec: &str, arch: &str) -> bool {
    if spec == "any" {
        return true;
    }
    if spec == "native" {
        // resolved by caller to real arch normally; treat literally
        return arch == spec;
    }
    if spec.contains('*') || spec.contains('?') {
        return fnmatch(spec, arch);
    }
    spec == arch
}

/// `PackageFromFnmatch` — glob patterns like `apt*`, `lib?.*`.
fn pkgs_from_fnmatch(cache: &Cache, pattern: &str) -> Vec<usize> {
    const ISFNMATCH: &str = ".?*[]!";
    if !pattern.contains(|c: char| ISFNMATCH.contains(c)) {
        return Vec::new();
    }
    let (pat, arch) = split_arch_keep(pattern);
    let mut out = Vec::new();
    for &g in &group_scan_order(cache) {
        let gname = &cache.groups[g].name;
        if !fnmatch(&pat, gname) {
            continue;
        }
        let p = match &arch {
            Some(a) if !a.is_empty() => grp_find_pkg(cache, g, a),
            _ => cache
                .find_preferred_pkg(g, true)
                .or_else(|| grp_find_pkg(cache, g, "native")),
        };
        if let Some(p) = p {
            out.push(p);
        }
    }
    out
}

/// Like split_arch but keeps the pattern intact for matching when the
/// suffix after ':' itself contains pattern chars.
fn split_arch_keep(pattern: &str) -> (String, Option<String>) {
    let (name, arch) = split_arch(pattern);
    match arch {
        Some(a) if !a.contains(|c: char| ".?*[]!".contains(c)) => (name, Some(a)),
        _ => (pattern.to_string(), None),
    }
}

/// `PackageFromRegEx` — `^...$` or patterns containing regex chars.
/// Uses the POSIX-ERE engine from config.rs (REG_EXTENDED|REG_ICASE is
/// approximated; upstream uses regcomp without REG_ICASE for pkg names).
fn pkgs_from_regex(cache: &Cache, pattern: &str) -> Vec<usize> {
    const ISREGEX: &str = ".?+*|[^$";
    let explicit = pattern.starts_with('^') || pattern.ends_with('$');
    if !explicit && !pattern.contains(|c: char| ISREGEX.contains(c)) {
        return Vec::new();
    }
    if pattern.is_empty() {
        return Vec::new();
    }
    let (pat, arch) = split_arch_keep(pattern);
    let mut out = Vec::new();
    for &g in &group_scan_order(cache) {
        let gname = &cache.groups[g].name;
        match config::ere_match(&pat, gname) {
            Ok(true) => {}
            _ => continue,
        }
        let p = match &arch {
            Some(a) if !a.is_empty() => grp_find_pkg(cache, g, a),
            _ => cache
                .find_preferred_pkg(g, true)
                .or_else(|| grp_find_pkg(cache, g, "native")),
        };
        if let Some(p) = p {
            out.push(p);
        }
    }
    out
}

/// `PackageFromTask` — `~task` lookups in tasksel task files.
fn pkgs_from_task(cache: &Cache, pattern: &str, diags: &Diags) -> Vec<usize> {
    if !pattern.starts_with('~') {
        return Vec::new();
    }
    let mut pat = pattern[1..].to_string();
    if let Some(i) = pat.rfind(':') {
        let suffix = &pat[i + 1..];
        if !suffix.contains(|c: char| ".?*[]!".contains(c)) {
            pat.truncate(i);
        }
    }
    if pat.ends_with('^') {
        pat.pop();
    }
    // task files: /usr/share/tasksel/tasks/<name>.tasks (+ .desc)
    let tasks_dir = "/usr/share/tasksel/tasks";
    let mut found_pkgs: Vec<usize> = Vec::new();
    let mut task_found = false;
    if let Ok(rd) = fs::read_dir(tasks_dir) {
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().to_string();
            if !fname.ends_with(".tasks") {
                continue;
            }
            // task name = file stem; match requested name
            let stem = fname.trim_end_matches(".tasks");
            if stem != pat {
                continue;
            }
            task_found = true;
            if let Ok(text) = fs::read_to_string(e.path()) {
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    // Packages: field lists package names
                    if let Some(rest) = line.strip_prefix("Packages:") {
                        for name in rest.split([',', ' ']) {
                            let name = name.trim();
                            if name.is_empty() {
                                continue;
                            }
                            if let Some(p) = cache.find_pkg(name, "native") {
                                found_pkgs.push(p);
                            }
                        }
                    }
                }
            }
        }
    }
    if !task_found {
        diags.error(format!("Couldn't find task '{pat}'"));
    }
    found_pkgs
}

/// `PackageFromString` — tries PACKAGENAME, TASK, FNMATCH, REGEX in
/// order; first success wins. When every matcher fails the single
/// "Unable to locate package" diagnostic is emitted (matching
/// `canNotFindPackage(PACKAGENAME)` at the end of the chain).
pub fn pkg_from_string(cache: &Cache, spec: &str, diags: &Diags, show_errors: bool) -> Vec<usize> {
    let _ = show_errors;
    // 1. PACKAGENAME (exact name[:arch])
    let r = pkg_from_name(cache, spec, diags);
    if !r.is_empty() {
        return r;
    }
    // 2. TASK (~name)
    let r = pkgs_from_task(cache, spec, diags);
    if !r.is_empty() {
        return r;
    }
    // 3. FNMATCH (glob)
    let r = pkgs_from_fnmatch(cache, spec);
    if !r.is_empty() {
        return r;
    }
    // 4. REGEX
    let r = pkgs_from_regex(cache, spec);
    if !r.is_empty() {
        return r;
    }
    diags.error(format!("Unable to locate package {spec}"));
    Vec::new()
}

/// `PackageFromCommandLine` for `APT::PackageList` — a std::list, so
/// duplicates are preserved in argument order.
pub fn package_list_from_args(cache: &Cache, specs: &[String], diags: &Diags) -> Vec<usize> {
    let mut out = Vec::new();
    for spec in specs {
        out.extend(pkg_from_string(cache, spec, diags, true));
    }
    out
}

/// `APT::PackageSet::FromCommandLine` — std::set ordered by pkg pointer
/// (creation/hash order), deduplicated.
pub fn package_set_from_args(cache: &Cache, specs: &[String], diags: &Diags) -> Vec<usize> {
    let mut set = HashSet::new();
    let mut out = Vec::new();
    for spec in specs {
        for p in pkg_from_string(cache, spec, diags, true) {
            if set.insert(p) {
                out.push(p);
            }
        }
    }
    // PackageSet iterates in pointer order, not insertion order.
    out.sort_by_key(|&p| cache.pkgs[p].ord);
    out
}

/// `APT::VersionVector::FromCommandLine(..., INSTCAND)` — for each pkg
/// the installed version, else the candidate version.
pub fn version_vector_instcand(
    cache: &Cache,
    specs: &[String],
    diags: &Diags,
) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for spec in specs {
        for p in pkg_from_string(cache, spec, diags, true) {
            let v = cache.installed_ver(p).or_else(|| cache.candidate_ver(p));
            match v {
                Some(v) => out.push((p, v)),
                None => {
                    diags.error(format!(
                        "A candidate version is not found for {}",
                        cache.pkgs[p].full_name(cache, true)
                    ));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// pkgDepCache::writeStateFile — extended_states merge + rewrite
// ---------------------------------------------------------------------------

/// Read existing extended_states sections as raw field lists.
fn read_extended_states(path: &Path) -> Vec<Vec<(String, String)>> {
    let Ok(raw) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&raw);
    let mut sections = Vec::new();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut cur_key: Option<String> = None;
    let mut cur_val = String::new();
    let flush_field =
        |fields: &mut Vec<(String, String)>, key: &mut Option<String>, val: &mut String| {
            if let Some(k) = key.take() {
                fields.push((k, std::mem::take(val)));
            }
        };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush_field(&mut fields, &mut cur_key, &mut cur_val);
            if !fields.is_empty() {
                sections.push(std::mem::take(&mut fields));
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if cur_key.is_some() && !cur_val.is_empty() {
                cur_val.push('\n');
                cur_val.push_str(line.trim_start());
            }
            continue;
        }
        flush_field(&mut fields, &mut cur_key, &mut cur_val);
        if let Some((k, v)) = line.split_once(':') {
            cur_key = Some(k.trim().to_string());
            cur_val = v.trim().to_string();
        }
    }
    flush_field(&mut fields, &mut cur_key, &mut cur_val);
    if !fields.is_empty() {
        sections.push(fields);
    }
    sections
}

fn field_get<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// `pkgDepCache::writeStateFile(NULL)` — InstalledOnly=false.
/// Returns false on I/O failure (caller maps to exit 100).
pub fn write_state_file(cfg: &Config, cache: &Cache) -> bool {
    let state = cfg.find_file("Dir::State::extended_states", "");
    let state_dir = cfg.find_dir("Dir::State", "/var/lib/apt");
    if fs::create_dir_all(&state_dir).is_err() {
        return false;
    }
    // create empty file if missing (upstream touches it first)
    if !Path::new(&state).exists() && fs::write(&state, b"").is_err() {
        return false;
    }
    let sections = read_extended_states(Path::new(&state));

    let mut out = String::new();
    let mut pkgs_seen: HashSet<String> = HashSet::new();
    for fields in &sections {
        let pkgname = field_get(fields, "Package").unwrap_or("");
        let mut pkgarch = field_get(fields, "Architecture").unwrap_or("").to_string();
        if pkgarch.is_empty() {
            pkgarch = "native".to_string();
        }
        // FindPkg(pkgname, pkgarch); skip unknown or versionless
        let p = cache.find_pkg(pkgname, &pkgarch);
        let Some(p) = p else { continue };
        if cache.pkgs[p].versions.is_empty() {
            continue;
        }
        let new_auto = cache.pkgs[p].auto;
        if !new_auto {
            // drop obsolete sections carrying no other information
            let has_auto = fields.iter().any(|(k, _)| k == "Auto-Installed");
            let has_arch = fields.iter().any(|(k, _)| k == "Architecture");
            let count = fields.len();
            if count < 2 || (count == 2 && has_auto) || (count == 3 && has_auto && has_arch) {
                continue;
            }
        }
        // rewrite Architecture + Auto-Installed, keep other fields
        let arch_out = &cache.pkgs[p].arch;
        for (k, v) in fields {
            if k == "Architecture" {
                out.push_str(&format!("Architecture: {arch_out}\n"));
            } else if k == "Auto-Installed" {
                out.push_str(&format!(
                    "Auto-Installed: {}\n",
                    if new_auto { 1 } else { 0 }
                ));
            } else {
                out.push_str(&format!("{k}: {v}\n"));
            }
        }
        out.push('\n');
        pkgs_seen.insert(format!(
            "{}:{}",
            cache.groups[cache.pkgs[p].group].name, cache.pkgs[p].arch
        ));
    }

    // append auto packages not already written, in PkgBegin order
    for &p in cache.pkg_order() {
        if !cache.pkgs[p].auto {
            continue;
        }
        let fullname = format!(
            "{}:{}",
            cache.groups[cache.pkgs[p].group].name, cache.pkgs[p].arch
        );
        if pkgs_seen.contains(&fullname) {
            continue;
        }
        out.push_str(&format!(
            "Package: {}\nArchitecture: {}\nAuto-Installed: 1\n\n",
            cache.groups[cache.pkgs[p].group].name, cache.pkgs[p].arch
        ));
    }

    // atomic-ish write: temp + rename like FileFd::Atomic
    let tmp = format!("{state}.tmp");
    if fs::write(&tmp, out.as_bytes()).is_err() {
        return false;
    }
    fs::rename(&tmp, &state).is_ok()
}

// ---------------------------------------------------------------------------
// StateChanges::Save — dpkg --set-selections
// ---------------------------------------------------------------------------

fn dpkg_base_command(cfg: &Config) -> Vec<String> {
    let exe = cfg.find_file("Dir::Bin::dpkg", "/usr/bin/dpkg");
    let exe = if exe.is_empty() {
        "dpkg".to_string()
    } else {
        exe
    };
    let mut args = vec![exe];
    // DPkg::Options::* values in config order
    for v in cfg.subtree_values("DPkg::Options") {
        if !v.is_empty() {
            args.push(v);
        }
    }
    args
}

fn dpkg_multi_arch_supported(cfg: &Config) -> bool {
    let mut args = dpkg_base_command(cfg);
    args.push("--assert-multi-arch".to_string());
    std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Exit code of the last dpkg child (for ExecWait diagnostics).
fn exec_dpkg_status(args: &[String], input: &str, discard_stderr: bool) -> Option<i32> {
    use std::io::Write as _;
    let mut cmd = std::process::Command::new(&args[0]);
    cmd.args(&args[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(if discard_stderr {
            std::process::Stdio::null()
        } else {
            std::process::Stdio::inherit()
        });
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return None,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
        let _ = stdin.flush();
    }
    child.wait().ok().and_then(|s| s.code())
}

/// dpkg name for --set-selections: `name` when arch is "none" or
/// multiarch unsupported → FullName(true); else `name:arch`.
fn dpkg_sel_name(cache: &Cache, pkg: usize, ver_arch: &str, multiarch: bool) -> String {
    let p = &cache.pkgs[pkg];
    let name = &cache.groups[p.group].name;
    if ver_arch == "none" {
        name.clone()
    } else if !multiarch {
        p.full_name(cache, true)
    } else {
        format!("{name}:{ver_arch}")
    }
}

/// `StateChanges::Save` for the mark commands.
/// `marks`: ordered (pkg, ver) lists per action.
pub fn state_changes_save(
    cfg: &Config,
    cache: &Cache,
    unhold: &mut Vec<(usize, usize)>,
    purge: &mut Vec<(usize, usize)>,
    deinstall: &mut Vec<(usize, usize)>,
    hold: &mut Vec<(usize, usize)>,
    install: &mut Vec<(usize, usize)>,
) -> bool {
    if unhold.is_empty()
        && purge.is_empty()
        && deinstall.is_empty()
        && hold.is_empty()
        && install.is_empty()
    {
        return true;
    }
    let mut args = dpkg_base_command(cfg);
    // --merge-avail for hold/install of not-installed packages
    let needs_avail = !hold.is_empty() || !install.is_empty();
    if needs_avail {
        let mut avail_pkgs: Vec<(usize, usize)> = Vec::new();
        for v in hold.iter().chain(install.iter()) {
            if cache.pkgs[v.0].current.is_none() {
                avail_pkgs.push(*v);
            }
        }
        if !avail_pkgs.is_empty() {
            let mut a = args.clone();
            a.push("--merge-avail".to_string());
            a.push("-".to_string());
            // feed dummy records via stdin
            let mut input = String::new();
            for &(p, v) in &avail_pkgs {
                let ver_arch = cache.versions[v].arch(cache).to_string();
                input.push_str(&format!(
                    "Package: {}\nVersion: 0~\nArchitecture: {}\nMaintainer: Dummy Example <dummy@example.org>\nDescription: dummy package record\n A record is needed to put a package on hold, so here it is.\n\n",
                    cache.groups[cache.pkgs[p].group].name,
                    ver_arch
                ));
            }
            // ExecWait(..., Reap=true): failure is silent, result ignored.
            let _ = exec_dpkg_status(&a, &input, true);
        }
    }
    args.push("--set-selections".to_string());
    let multiarch = dpkg_multi_arch_supported(cfg);
    let mut input = String::new();
    let emit = |list: &[(usize, usize)], state: &str, input: &mut String| {
        for &(p, v) in list {
            let ver_arch = cache.versions[v].arch(cache).to_string();
            input.push_str(&dpkg_sel_name(cache, p, &ver_arch, multiarch));
            input.push(' ');
            input.push_str(state);
            input.push('\n');
        }
    };
    // order: unhold, purge, deinstall, hold, install
    for &(p, v) in unhold.iter() {
        let ver_arch = cache.versions[v].arch(cache).to_string();
        let state = if cache.pkgs[p].current.is_some() {
            "install"
        } else {
            "deinstall"
        };
        input.push_str(&dpkg_sel_name(cache, p, &ver_arch, multiarch));
        input.push(' ');
        input.push_str(state);
        input.push('\n');
    }
    emit(&*purge, "purge", &mut input);
    emit(&*deinstall, "deinstall", &mut input);
    emit(&*hold, "hold", &mut input);
    emit(&*install, "install", &mut input);
    match exec_dpkg_status(&args, &input, false) {
        Some(0) => true,
        Some(code) => {
            // ExecWait diagnostic (Reap=false)
            eprintln!("E: Sub-process dpkg --set-selections returned an error code ({code})");
            // all pending changes move to the error list -> cleared
            unhold.clear();
            purge.clear();
            deinstall.clear();
            hold.clear();
            install.clear();
            false
        }
        None => {
            unhold.clear();
            purge.clear();
            deinstall.clear();
            hold.clear();
            install.clear();
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Output helpers — ioprintf(c1out/c1o), ShowList, YnPrompt
// ---------------------------------------------------------------------------

/// c1out: suppressed when `quiet` > 1 (InitOutput sends it to /dev/null
/// only at quiet level 2+; level 1 silences c0out).
fn c1_write(cfg: &Config, s: &str) {
    if cfg.find_i("quiet", 0) > 1 {
        return;
    }
    print!("{s}");
    let _ = std::io::stdout().flush();
}

/// Screen width for ShowList: COLUMNS env else ioctl TIOCGWINSZ else 79.
fn screen_width() -> usize {
    if let Ok(cols) = std::env::var("COLUMNS") {
        if let Ok(n) = cols.trim().parse::<usize>() {
            if n > 0 {
                return n;
            }
        }
    }
    // ioctl fallback omitted; non-tty default 80-1
    79
}

/// `ShowList` template — Title + wrapped "  name name name" lines, or
/// one-per-line with versions when APT::Get::Show-Versions.
/// Returns true when nothing was printed (printedTitle == false).
fn show_list<F, G>(
    cfg: &Config,
    title: &str,
    items: &[usize],
    _cache: &Cache,
    filter: F,
    pkg_display: impl Fn(usize) -> String,
    verbose_display: G,
) -> bool
where
    F: Fn(usize) -> bool,
    G: Fn(usize) -> String,
{
    let width = screen_width().saturating_sub(3);
    let show_versions = config_bool(cfg, "APT::Get::Show-Versions", false);
    let mut printed_title = false;
    let mut buf = String::new();
    let mut screen_used = 0usize;
    for &p in items {
        if !filter(p) {
            continue;
        }
        if !printed_title {
            buf.push_str(title);
            printed_title = true;
        }
        if show_versions {
            buf.push_str(&format!("\n   {}", pkg_display(p)));
            let verbose = verbose_display(p);
            if !verbose.is_empty() {
                buf.push_str(&format!(" ({verbose})"));
            }
        } else {
            let name = pkg_display(p);
            if screen_used == 0 || screen_used + name.len() >= width {
                buf.push_str("\n  ");
                screen_used = 0;
            } else if screen_used != 0 {
                buf.push(' ');
                screen_used += 1;
            }
            buf.push_str(&name);
            screen_used += name.len();
        }
    }
    if printed_title {
        buf.push('\n');
        c1_write(cfg, &buf);
        return false;
    }
    true
}

/// `YnPrompt` — [Y/n] default true or [y/N] default false.
/// Returns the answer; Assume-Yes/No short-circuit.
fn yn_prompt(cfg: &Config, question: &str, default: bool) -> bool {
    let assume_yes = config_bool(cfg, "APT::Get::Assume-Yes", false);
    let assume_no = config_bool(cfg, "APT::Get::Assume-No", false);
    // dump pending errors before the question (stderr)
    // (Diags handled by caller ordering; keep simple)
    let prompt = if cfg.find_i("quiet", 0) > 1 {
        String::new()
    } else {
        format!("{question} {} ", if default { "[Y/n]" } else { "[y/N]" })
    };
    if !prompt.is_empty() {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
    }
    if assume_yes {
        if cfg.find_i("quiet", 0) <= 1 {
            println!("Y");
        }
        return true;
    }
    if assume_no {
        if cfg.find_i("quiet", 0) <= 1 {
            println!("N");
        }
        return false;
    }
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    let resp = line.trim_end_matches(['\n', '\r']);
    if resp.is_empty() {
        return default;
    }
    // YESEXPR locale approx: ^([yY]|yes|YES...) — use simple check
    let lower = resp.to_ascii_lowercase();
    matches!(lower.as_str(), "y" | "yes" | "yeah" | "yep" | "true" | "1")
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn mark_auto_flag(cache: &Cache, p: usize) -> bool {
    cache.pkgs[p].auto
}

/// `DoAuto` — auto/manual.
fn do_auto(cfg: &Config, cache: &mut Cache, cmd: &str, specs: &[String], diags: &Diags) -> bool {
    let pkgset = package_list_from_args(cache, specs, diags);
    if pkgset.is_empty() {
        diags.error("No packages found");
        return false;
    }
    let mark_auto = cmd.eq_ignore_ascii_case("auto");
    let mut marked: Vec<String> = Vec::new();
    for &p in &pkgset {
        let pkg = &cache.pkgs[p];
        if pkg.current.is_none() {
            c1_write(
                cfg,
                &format!(
                    "{} can not be marked as it is not installed.\n",
                    pkg.full_name(cache, true)
                ),
            );
            continue;
        }
        if mark_auto_flag(cache, p) == mark_auto {
            if !mark_auto {
                c1_write(
                    cfg,
                    &format!(
                        "{} was already set to manually installed.\n",
                        pkg.full_name(cache, true)
                    ),
                );
            } else {
                c1_write(
                    cfg,
                    &format!(
                        "{} was already set to automatically installed.\n",
                        pkg.full_name(cache, true)
                    ),
                );
            }
            continue;
        }
        marked.push(pkg.full_name(cache, true));
        cache.pkgs[p].auto = mark_auto;
    }
    let simulate = config_bool(cfg, "APT::Mark::Simulate", false);
    let mut mark_written = false;
    if !marked.is_empty() && !simulate {
        mark_written = write_state_file(cfg, cache);
        if !mark_written {
            return false;
        }
    }
    if simulate || mark_written {
        for m in &marked {
            if !mark_auto {
                c1_write(cfg, &format!("{m} set to manually installed.\n"));
            } else {
                c1_write(cfg, &format!("{m} set to automatically installed.\n"));
            }
        }
    }
    true
}

/// `DoMarkAuto` — deprecated markauto/unmarkauto.
fn do_mark_auto(
    cfg: &Config,
    cache: &mut Cache,
    cmd: &str,
    specs: &[String],
    diags: &Diags,
) -> bool {
    let pkgset = package_list_from_args(cache, specs, diags);
    if pkgset.is_empty() {
        diags.error("No packages found");
        return false;
    }
    let mark_auto = cmd.eq_ignore_ascii_case("markauto");
    let verbose = config_bool(cfg, "APT::MarkAuto::Verbose", false);
    let mut changed = 0;
    for &p in &pkgset {
        if cache.pkgs[p].current.is_none() || mark_auto_flag(cache, p) == mark_auto {
            continue;
        }
        if verbose {
            c1_write(
                cfg,
                &format!(
                    "changing {} to {}\n",
                    cache.groups[cache.pkgs[p].group].name,
                    if mark_auto { 1 } else { 0 }
                ),
            );
        }
        cache.pkgs[p].auto = mark_auto;
        changed += 1;
    }
    let simulate = config_bool(cfg, "APT::Mark::Simulate", false);
    if changed > 0 && !simulate {
        return write_state_file(cfg, cache);
    }
    diags.notice(
        "This command is deprecated. Please use 'apt-mark auto' and 'apt-mark manual' instead.",
    );
    true
}

/// `is_root` for DoMinimize.
fn minimize_is_root(cfg: &Config, cache: &Cache, p: usize) -> bool {
    let Some(v) = cache.pkgs[p].current else {
        return false;
    };
    if cache.pkgs[p].auto {
        return false;
    }
    let sec = &cache.versions[v].section;
    !sec.is_empty() && section_in_subtree(cfg, "APT::Never-MarkAuto-Sections", sec)
}

/// `DoMinimize` — minimize-manual.
fn do_minimize(cfg: &Config, cache: &mut Cache, specs: &[String], diags: &Diags) -> bool {
    if !specs.is_empty() {
        diags.error("apt-mark minimize-manual does not take any arguments");
        return false;
    }
    let debug = config_bool(cfg, "Debug::AptMark::Minimize", false);
    // roots: PkgBegin order
    let mut roots: HashSet<usize> = HashSet::new();
    for &p in cache.pkg_order() {
        if minimize_is_root(cfg, cache, p) {
            if debug {
                eprintln!("Found root {}", cache.groups[cache.pkgs[p].group].name);
            }
            roots.insert(p);
        }
    }
    // workset = ordered set like APT::PackageSet (pkg order)
    let mut workset: Vec<usize> = cache
        .pkg_order()
        .iter()
        .copied()
        .filter(|p| roots.contains(p))
        .collect();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut changed: Vec<usize> = Vec::new();
    while !workset.is_empty() {
        if debug {
            eprintln!("Iteration");
        }
        let mut workset2: Vec<usize> = Vec::new();
        for &p in &workset {
            if !seen.insert(p) {
                continue;
            }
            if debug {
                eprintln!("    Visiting {}", cache.pkgs[p].full_name(cache, true));
            }
            if !roots.contains(&p) && !cache.pkgs[p].auto {
                cache.pkgs[p].auto = true;
                changed.push(p);
            }
            // visit deps of current version
            let Some(cv) = cache.pkgs[p].current else {
                continue;
            };
            let deps = cache.versions[cv].deps.clone();
            for dep in &deps {
                if !cache.is_important_dep(cfg, dep, cv) {
                    continue;
                }
                for (tp, tv) in cache.dep_targets(dep, p, cv) {
                    // Tgt.ParentPkg()->CurrentVer != 0 && CurrentVer()->ID == Tgt->ID
                    if cache.pkgs[tp].current == Some(tv) {
                        workset2.push(tp);
                    }
                }
            }
        }
        // PackageSet ordering by pkg pointer
        workset2.sort_by_key(|&p| cache.pkgs[p].ord);
        workset2.dedup();
        workset = workset2;
    }
    if changed.is_empty() {
        println!("No changes necessary");
        return true;
    }
    changed.sort_by_key(|&p| cache.pkgs[p].ord);
    show_list(
        cfg,
        "The following packages will be marked as automatically installed:",
        &changed,
        cache,
        |_| true,
        |p| cache.pkgs[p].full_name(cache, true),
        |p| cache.pkgs[p].full_name(cache, true),
    );
    if !config_bool(cfg, "APT::Mark::Simulate", false) {
        if !yn_prompt(cfg, "Do you want to continue?", false) {
            return true;
        }
        return write_state_file(cfg, cache);
    }
    true
}

/// `ShowAuto` — showauto/showmanual.
fn show_auto(_cfg: &Config, cache: &Cache, cmd: &str, specs: &[String], _diags: &Diags) -> bool {
    let show_auto = cmd.eq_ignore_ascii_case("showauto");
    let mut packages: Vec<String> = Vec::new();
    if specs.is_empty() {
        for &p in cache.pkg_order() {
            if cache.pkgs[p].current.is_some() && cache.pkgs[p].auto == show_auto {
                packages.push(cache.pkgs[p].full_name(cache, true));
            }
        }
    } else {
        // helper(false): errors suppressed — resolve quietly
        let quiet_diags = Diags::new();
        for p in package_set_from_args(cache, specs, &quiet_diags) {
            if cache.pkgs[p].current.is_some() && cache.pkgs[p].auto == show_auto {
                packages.push(cache.pkgs[p].full_name(cache, true));
            }
        }
    }
    packages.sort();
    for p in packages {
        println!("{p}");
    }
    true
}

/// `ShowSelection` — showhold/showinstall/showdeinstall/showpurge (+plurals).
fn show_selection(_cfg: &Config, cache: &Cache, cmd: &str, specs: &[String]) -> bool {
    let selector = if cmd.len() >= 9 && cmd[..9].eq_ignore_ascii_case("showpurge") {
        SEL_PURGE
    } else if (cmd.len() >= 13 && cmd[..13].eq_ignore_ascii_case("showdeinstall"))
        || (cmd.len() >= 10 && cmd[..10].eq_ignore_ascii_case("showremove"))
    {
        SEL_DEINSTALL
    } else if (cmd.len() >= 8 && cmd[..8].eq_ignore_ascii_case("showhold"))
        || (cmd.len() >= 8 && cmd[..8].eq_ignore_ascii_case("showheld"))
    {
        SEL_HOLD
    } else {
        SEL_INSTALL
    };
    let mut packages: Vec<String> = Vec::new();
    if specs.is_empty() {
        for &p in cache.pkg_order() {
            if cache.pkgs[p].selected == selector {
                packages.push(cache.pkgs[p].full_name(cache, true));
            }
        }
    } else {
        let quiet_diags = Diags::new();
        // PackageSet semantics
        let mut set = HashSet::new();
        let mut pkgs = Vec::new();
        for spec in specs {
            for p in pkg_from_string(cache, spec, &quiet_diags, false) {
                if set.insert(p) {
                    pkgs.push(p);
                }
            }
        }
        pkgs.sort_by_key(|&p| cache.pkgs[p].ord);
        for p in pkgs {
            if cache.pkgs[p].selected == selector {
                packages.push(cache.pkgs[p].full_name(cache, true));
            }
        }
    }
    packages.sort();
    for p in packages {
        println!("{p}");
    }
    true
}

/// `DoSelection` — hold/unhold/install/remove/deinstall/purge.
fn do_selection(cfg: &Config, cache: &Cache, cmd: &str, specs: &[String], diags: &Diags) -> bool {
    let pkgset = version_vector_instcand(cache, specs, diags);
    if pkgset.is_empty() {
        diags.error("No packages found");
        return false;
    }
    // marks lists
    let mut hold: Vec<(usize, usize)> = Vec::new();
    let mut unhold: Vec<(usize, usize)> = Vec::new();
    let mut purge: Vec<(usize, usize)> = Vec::new();
    let mut remove: Vec<(usize, usize)> = Vec::new();
    let mut install: Vec<(usize, usize)> = Vec::new();

    let cmd_lower = cmd.to_ascii_lowercase();
    if cmd_lower == "hold" || cmd_lower == "unhold" {
        // stable_partition by SelectedState == Hold
        let is_hold = |v: &(usize, usize)| cache.pkgs[v.0].selected == SEL_HOLD;
        // stable_partition: holds first, then non-holds
        let (held, not_held): (Vec<_>, Vec<_>) = {
            let mut h = Vec::new();
            let mut n = Vec::new();
            for v in &pkgset {
                if is_hold(v) {
                    h.push(*v);
                } else {
                    n.push(*v);
                }
            }
            (h, n)
        };
        let mark_hold = cmd_lower == "hold";
        let (done, change) = if mark_hold {
            (&held, &not_held)
        } else {
            (&not_held, &held)
        };
        for &(p, _) in done {
            if mark_hold {
                c1_write(
                    cfg,
                    &format!(
                        "{} was already set on hold.\n",
                        cache.pkgs[p].full_name(cache, true)
                    ),
                );
            } else {
                c1_write(
                    cfg,
                    &format!(
                        "{} was already not on hold.\n",
                        cache.pkgs[p].full_name(cache, true)
                    ),
                );
            }
        }
        if done.len() == pkgset.len() {
            return true;
        }
        if mark_hold {
            hold = change.clone();
        } else {
            unhold = change.clone();
        }
    } else if cmd_lower == "purge" {
        purge = pkgset;
    } else if cmd_lower == "deinstall" || cmd_lower == "remove" {
        remove = pkgset;
    } else {
        install = pkgset;
    }

    let simulate = config_bool(cfg, "APT::Mark::Simulate", false);
    let mut success = true;
    if !simulate {
        success = state_changes_save(
            cfg,
            cache,
            &mut unhold,
            &mut purge,
            &mut remove,
            &mut hold,
            &mut install,
        );
        if !success {
            diags.error("Executing dpkg failed. Are you root?");
        }
    }
    for &(p, _) in &hold {
        c1_write(
            cfg,
            &format!("{} set on hold.\n", cache.pkgs[p].full_name(cache, true)),
        );
    }
    for &(p, _) in &unhold {
        c1_write(
            cfg,
            &format!(
                "Canceled hold on {}.\n",
                cache.pkgs[p].full_name(cache, true)
            ),
        );
    }
    for &(p, _) in &purge {
        c1_write(
            cfg,
            &format!(
                "Selected {} for purge.\n",
                cache.pkgs[p].full_name(cache, true)
            ),
        );
    }
    for &(p, _) in &remove {
        c1_write(
            cfg,
            &format!(
                "Selected {} for removal.\n",
                cache.pkgs[p].full_name(cache, true)
            ),
        );
    }
    for &(p, _) in &install {
        c1_write(
            cfg,
            &format!(
                "Selected {} for installation.\n",
                cache.pkgs[p].full_name(cache, true)
            ),
        );
    }
    success
}

// ---------------------------------------------------------------------------
// Command-line parsing + dispatch (ParseCommandLine/CommandLine::Parse)
// ---------------------------------------------------------------------------

const COMMANDS: &[(&str, &str)] = &[
    ("auto", "mark-auto"),
    ("manual", "mark-auto"),
    ("minimize-manual", "minimize"),
    ("hold", "selection"),
    ("unhold", "selection"),
    ("install", "selection"),
    ("remove", "selection"),
    ("deinstall", "selection"),
    ("purge", "selection"),
    ("showauto", "show-auto"),
    ("showmanual", "show-auto"),
    ("showhold", "show-selection"),
    ("showholds", "show-selection"),
    ("showheld", "show-selection"),
    ("showinstall", "show-selection"),
    ("showinstalls", "show-selection"),
    ("showdeinstall", "show-selection"),
    ("showdeinstalls", "show-selection"),
    ("showremove", "show-selection"),
    ("showremoves", "show-selection"),
    ("showpurge", "show-selection"),
    ("showpurges", "show-selection"),
    ("markauto", "markauto-deprecated"),
    ("unmarkauto", "markauto-deprecated"),
];

fn command_kind(cmd: &str) -> Option<&'static str> {
    COMMANDS.iter().find(|(n, _)| *n == cmd).map(|(_, k)| *k)
}

/// Which command-specific options apply (addArgumentsAPTMark).
struct CmdOpts {
    extended_states_file: bool,
    markauto_verbose: bool,
    minimize_yes: bool,
    simulate: bool,
}

fn cmd_opts(cmd: &str) -> CmdOpts {
    // addArgumentsAPTMark: -f/--file only for auto/manual/hold/unhold/
    // showauto/showmanual/showhold*/markauto/unmarkauto/minimize-manual
    let extended_states_file = matches!(
        cmd,
        "auto"
            | "manual"
            | "hold"
            | "unhold"
            | "showauto"
            | "showmanual"
            | "showhold"
            | "showholds"
            | "showheld"
            | "markauto"
            | "unmarkauto"
            | "minimize-manual"
    );
    let kind = command_kind(cmd);
    CmdOpts {
        extended_states_file,
        markauto_verbose: kind == Some("markauto-deprecated"),
        minimize_yes: kind == Some("minimize"),
        simulate: kind
            .map(|k| k != "show-auto" && k != "show-selection")
            .unwrap_or(false),
    }
}

/// `aptDispatchWithHelp` table for the help listing.
const HELP_COMMANDS: &[(&str, &str)] = &[
    ("auto", "Mark the given packages as automatically installed"),
    ("manual", "Mark the given packages as manually installed"),
    (
        "minimize-manual",
        "Mark all dependencies of meta packages as automatically installed.",
    ),
    ("hold", "Mark a package as held back"),
    ("unhold", "Unset a package set as held back"),
    (
        "showauto",
        "Print the list of automatically installed packages",
    ),
    (
        "showmanual",
        "Print the list of manually installed packages",
    ),
    ("showhold", "Print the list of packages on hold"),
];

fn show_help_text() {
    print!(
        "Usage: apt-mark [options] {{auto|manual}} pkg1 [pkg2 ...]\n\
         \n\
         apt-mark is a simple command line interface for marking packages\n\
         as manually or automatically installed. It can also be used to\n\
         manipulate the dpkg(1) selection states of packages, and to list\n\
         all packages with or without a certain marking.\n"
    );
}

fn show_common_help() {
    let arch = std::process::Command::new("dpkg")
        .args(["--print-architecture"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "amd64".to_string());
    println!("apt {} ({arch})", APT_VERSION);
    show_help_text();
    println!("\nMost used commands:");
    for (m, h) in HELP_COMMANDS {
        println!("  {m} - {h}");
    }
    println!(
        "\nSee apt-mark(8) for more information about the available commands.\n\
         Configuration options and syntax is detailed in apt.conf(5).\n\
         Information about how to configure sources can be found in sources.list(5).\n\
         Package and version choices can be expressed via apt_preferences(5).\n\
         Security details are available in apt-secure(8)."
    );
}

/// Main entry: parse argv[1..], dispatch, return exit code.
/// `cfg` must already have system defaults loaded (apt.conf etc.).
pub fn run(cfg: &mut Config, args: &[String], diags: &Diags) -> i32 {
    // InitOutput: non-tty stdout without explicit quiet → quiet=1
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() && cfg.find_i("quiet", -1) == -1 {
        cfg.set("quiet", "1");
    }

    // GetCommand: first non-option word matching a command name
    // (option arguments are skipped because they don't match commands).
    let mut cmd_called: Option<String> = None;
    let is_cmd = |s: &str| command_kind(s).is_some();
    let mut dashdash = None;
    for (idx, a) in args.iter().enumerate() {
        if a == "--" {
            dashdash = Some(idx);
            break;
        }
    }
    if let Some(di) = dashdash {
        for a in &args[..di] {
            if is_cmd(a) {
                cmd_called = Some(a.clone());
                break;
            }
        }
        if cmd_called.is_none() && di + 1 < args.len() && is_cmd(&args[di + 1]) {
            cmd_called = Some(args[di + 1].clone());
        }
    } else {
        for a in args {
            if !a.starts_with('-') && is_cmd(a) {
                cmd_called = Some(a.clone());
                break;
            }
        }
    }
    let opts = cmd_called.as_deref().map(cmd_opts).unwrap_or(CmdOpts {
        extended_states_file: false,
        markauto_verbose: false,
        minimize_yes: false,
        simulate: false,
    });

    // CommandLine::Parse
    let mut files: Vec<String> = Vec::new();
    let mut parse_error: Option<String> = None;
    let mut i = 0;
    let mut end_opts = false;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if end_opts {
            files.push(arg.clone());
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            files.push(arg.clone());
            continue;
        }
        if arg == "--" {
            end_opts = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            // --name, --name=value, --no-name
            let (body, inline_val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let (negate, name) = if let Some(n) = body.strip_prefix("no-") {
                (true, n)
            } else {
                (false, body)
            };
            // resolve option name against allowed set
            let resolved = resolve_long_opt(name, &opts, cmd_called.as_deref());
            match resolved {
                Some(OptKind::Bool(key)) => {
                    if negate {
                        cfg.set(key, "0");
                    } else {
                        cfg.set(key, "1");
                    }
                }
                Some(OptKind::Int(key)) => {
                    let cur = cfg.find_i(key, 0);
                    cfg.set(key, &(cur + 1).to_string());
                }
                Some(OptKind::HasArg {
                    key,
                    config_file,
                    arb_item,
                }) => {
                    let value = match inline_val {
                        Some(v) => v,
                        None => {
                            if i < args.len() && !args[i].starts_with('-') {
                                let v = args[i].clone();
                                i += 1;
                                v
                            } else {
                                parse_error =
                                    Some(format!("Option --{name} requires an argument."));
                                break;
                            }
                        }
                    };
                    if config_file {
                        // -c/--config-file: merge file into config
                        let text = fs::read_to_string(&value).unwrap_or_default();
                        let _ = config::parse_config_text(cfg, &text);
                    } else if arb_item {
                        if let Some((k, v)) = value.split_once('=') {
                            cfg.set(k, v);
                        } else {
                            parse_error = Some(format!(
                                "Option --{name}: Configuration item specification must have an =<val>."
                            ));
                            break;
                        }
                    } else {
                        cfg.set(key, &value);
                    }
                }
                None => {
                    parse_error = Some(format!(
                        "Command line option --{name} is not understood in combination with the other options"
                    ));
                    break;
                }
            }
            continue;
        }
        // short options, possibly bundled: -abc, -fvalue, -f value
        let shorts = &arg[1..];
        let chars: Vec<char> = shorts.chars().collect();
        let mut j = 0;
        while j < chars.len() {
            let c = chars[j];
            j += 1;
            match resolve_short_opt(c, &opts, cmd_called.as_deref()) {
                Some(OptKind::Bool(key)) => {
                    cfg.set(key, "1");
                }
                Some(OptKind::Int(key)) => {
                    let cur = cfg.find_i(key, 0);
                    cfg.set(key, &(cur + 1).to_string());
                }
                Some(OptKind::HasArg {
                    key,
                    config_file,
                    arb_item,
                }) => {
                    // rest of this arg is the value, else next argv
                    let rest: String = chars[j..].iter().collect();
                    let value = if !rest.is_empty() {
                        j = chars.len();
                        rest
                    } else if i < args.len() && !args[i].starts_with('-') {
                        let v = args[i].clone();
                        i += 1;
                        v
                    } else {
                        parse_error = Some(format!("Option '{c}' requires an argument."));
                        break;
                    };
                    if config_file {
                        let text = fs::read_to_string(&value).unwrap_or_default();
                        let _ = config::parse_config_text(cfg, &text);
                    } else if arb_item {
                        if let Some((k, v)) = value.split_once('=') {
                            cfg.set(k, v);
                        } else {
                            parse_error = Some(format!(
                                "Option '{c}': Configuration item specification must have an =<val>."
                            ));
                            break;
                        }
                    } else {
                        cfg.set(key, &value);
                    }
                }
                None => {
                    parse_error = Some(format!(
                        "Command line option '{c}' [from {arg}] is not understood in combination with the other options."
                    ));
                    break;
                }
            }
        }
        if parse_error.is_some() {
            break;
        }
    }

    if let Some(e) = parse_error {
        diags.error(e);
        diags.dump(&mut std::io::stderr(), Level::Notice);
        return 100;
    }

    // help / version / empty command
    let help = cfg.find_b("help", false);
    let version = cfg.find_b("version", false);
    if help || version || files.first().map(|s| s.as_str()) == Some("help") {
        if version
            && command_kind(cmd_called.as_deref().unwrap_or("")) != Some("markauto-deprecated")
        {
            // ShowCommonHelp prints version line then returns for -v
            // (only when binary != apt-get — apt-mark qualifies)
            show_common_help_version_only();
        } else {
            show_common_help();
        }
        return 0;
    }
    if files.is_empty() {
        show_common_help();
        return 1;
    }

    // dispatch — exact strcmp match on FileList[0]
    let cmd = files[0].clone();
    let specs = &files[1..];
    let result = match command_kind(&cmd) {
        Some("mark-auto") => match load_cache(cfg) {
            Ok(mut cache) => {
                if cache.pkgs.is_empty() {
                    false
                } else {
                    do_auto(cfg, &mut cache, &cmd, specs, diags)
                }
            }
            Err(e) => {
                diags.error(e);
                false
            }
        },
        Some("markauto-deprecated") => match load_cache(cfg) {
            Ok(mut cache) => do_mark_auto(cfg, &mut cache, &cmd, specs, diags),
            Err(e) => {
                diags.error(e);
                false
            }
        },
        Some("minimize") => match load_cache(cfg) {
            Ok(mut cache) => do_minimize(cfg, &mut cache, specs, diags),
            Err(e) => {
                diags.error(e);
                false
            }
        },
        Some("show-auto") => match load_cache(cfg) {
            Ok(c) => show_auto(cfg, &c, &cmd, specs, diags),
            Err(e) => {
                diags.error(e);
                false
            }
        },
        Some("show-selection") => match load_cache(cfg) {
            Ok(c) => show_selection(cfg, &c, &cmd, specs),
            Err(e) => {
                diags.error(e);
                false
            }
        },
        Some("selection") => match load_cache(cfg) {
            Ok(c) => do_selection(cfg, &c, &cmd, specs, diags),
            Err(e) => {
                diags.error(e);
                false
            }
        },
        _ => {
            diags.error(format!("Invalid operation {cmd}"));
            false
        }
    };

    // dump diagnostics; quiet>0 → errors only
    let threshold = if cfg.find_i("quiet", 0) > 0 {
        Level::Error
    } else {
        Level::Debug
    };
    diags.dump(&mut std::io::stderr(), threshold);
    if !result || diags.has_error() {
        100
    } else {
        0
    }
}

enum OptKind {
    Bool(&'static str),
    Int(&'static str),
    HasArg {
        key: &'static str,
        config_file: bool,
        arb_item: bool,
    },
}

fn resolve_long_opt(name: &str, opts: &CmdOpts, cmd: Option<&str>) -> Option<OptKind> {
    // globals first? No — command args precede globals in ArgList, so a
    // command option wins over a global of the same name.
    match name {
        "help" => return Some(OptKind::Bool("help")),
        "version" => return Some(OptKind::Bool("version")),
        "quiet" | "silent" => return Some(OptKind::Int("quiet")),
        "config-file" => {
            return Some(OptKind::HasArg {
                key: "",
                config_file: true,
                arb_item: false,
            })
        }
        "option" => {
            return Some(OptKind::HasArg {
                key: "",
                config_file: false,
                arb_item: true,
            })
        }
        _ => {}
    }
    // command-specific
    if opts.extended_states_file && name == "file" {
        return Some(OptKind::HasArg {
            key: "Dir::State::extended_states",
            config_file: false,
            arb_item: false,
        });
    }
    if opts.markauto_verbose && name == "verbose" {
        return Some(OptKind::Bool("APT::MarkAuto::Verbose"));
    }
    if opts.minimize_yes && (name == "yes" || name == "assume-yes") {
        return Some(OptKind::Bool("APT::Get::Assume-Yes"));
    }
    if opts.minimize_yes && name == "assume-no" {
        return Some(OptKind::Bool("APT::Get::Assume-No"));
    }
    if opts.simulate
        && (name == "simulate"
            || name == "just-print"
            || name == "recon"
            || name == "dry-run"
            || name == "no-act")
    {
        return Some(OptKind::Bool("APT::Mark::Simulate"));
    }
    if name == "with-source" {
        return Some(OptKind::HasArg {
            key: "APT::Sources::With::",
            config_file: false,
            arb_item: false,
        });
    }
    let _ = cmd;
    None
}

fn resolve_short_opt(c: char, opts: &CmdOpts, cmd: Option<&str>) -> Option<OptKind> {
    // command args precede globals
    if c == 'f' && opts.extended_states_file {
        return Some(OptKind::HasArg {
            key: "Dir::State::extended_states",
            config_file: false,
            arb_item: false,
        });
    }
    if c == 'v' {
        if opts.markauto_verbose {
            return Some(OptKind::Bool("APT::MarkAuto::Verbose"));
        }
        return Some(OptKind::Bool("version"));
    }
    if c == 'y' && opts.minimize_yes {
        return Some(OptKind::Bool("APT::Get::Assume-Yes"));
    }
    if c == 's' && opts.simulate {
        return Some(OptKind::Bool("APT::Mark::Simulate"));
    }
    match c {
        'h' => Some(OptKind::Bool("help")),
        'q' => Some(OptKind::Int("quiet")),
        'c' => Some(OptKind::HasArg {
            key: "",
            config_file: true,
            arb_item: false,
        }),
        'o' => Some(OptKind::HasArg {
            key: "",
            config_file: false,
            arb_item: true,
        }),
        _ => {
            let _ = cmd;
            None
        }
    }
}

fn show_common_help_version_only() {
    let arch = std::process::Command::new("dpkg")
        .args(["--print-architecture"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "amd64".to_string());
    println!("apt {} ({arch})", APT_VERSION);
}

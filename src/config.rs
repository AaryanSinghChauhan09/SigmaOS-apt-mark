//! SigmaOS-apt-extracttemplates — shared infrastructure.
//!
//! Faithful port of apt 2.8.x `Configuration` (apt-pkg/contrib/
//! configuration.cc + strutl.cc ParseQuoteWord/ParseCWord) and the
//! line-oriented `ReadConfigFile` parser used by `-c`/`--config-file`
//! and `#include`/`#clear`/`#x-apt-configure-index` directives.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;

/// Errors raised while parsing configuration text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line number where the error was detected.
    pub line: usize,
    /// Detail message (reference phrasing, without the
    /// `Syntax error <file>:<line>:` prefix added by the caller).
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}
impl std::error::Error for ParseError {}

// ---------------------------------------------------------------------------
// Item arena — mirrors Configuration::Item {Value,Tag,Parent,Child,Next}
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Item {
    tag: String,
    value: String,
    parent: Option<usize>,
    children: Vec<usize>,
}

/// Ordered configuration tree.
#[derive(Debug)]
pub struct Config {
    items: Vec<Item>,
    root: usize,
    /// Non-fatal diagnostics appended during lookups (e.g. the
    /// `ExistsAny` type-abbreviation warning). Drained by the driver.
    pub warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Config {
    fn clone(&self) -> Self {
        Config {
            items: self
                .items
                .iter()
                .map(|i| Item {
                    tag: i.tag.clone(),
                    value: i.value.clone(),
                    parent: i.parent,
                    children: i.children.clone(),
                })
                .collect(),
            root: self.root,
            warnings: self.warnings.clone(),
        }
    }
}

impl Config {
    /// Empty configuration (single root item).
    pub fn new() -> Self {
        Config {
            items: vec![Item {
                tag: String::new(),
                value: String::new(),
                parent: None,
                children: Vec::new(),
            }],
            root: 0,
            warnings: Vec::new(),
        }
    }

    fn new_item(&mut self, tag: &str, parent: usize) -> usize {
        let idx = self.items.len();
        self.items.push(Item {
            tag: tag.to_string(),
            value: String::new(),
            parent: Some(parent),
            children: Vec::new(),
        });
        self.items[parent].children.push(idx);
        idx
    }

    /// `Lookup(Head, S, Len, Create)` for one path segment.
    /// `Len == 0` (empty tag from `::`) never matches and, when
    /// creating, always appends a new "" child at the end.
    fn lookup_seg(&mut self, head: usize, seg: &str, create: bool) -> Option<usize> {
        if seg.is_empty() {
            return if create {
                Some(self.new_item("", head))
            } else {
                None
            };
        }
        if let Some(&i) = self.items[head]
            .children
            .iter()
            .find(|&&c| self.items[c].tag.eq_ignore_ascii_case(seg))
        {
            return Some(i);
        }
        if create {
            Some(self.new_item(seg, head))
        } else {
            None
        }
    }

    fn lookup_seg_ro(&self, head: usize, seg: &str) -> Option<usize> {
        if seg.is_empty() {
            return None;
        }
        self.items[head]
            .children
            .iter()
            .copied()
            .find(|&c| self.items[c].tag.eq_ignore_ascii_case(seg))
    }

    /// `Lookup(Name, Create)` — `::` split exactly like apt
    /// (non-overlapping pairs; empty segments allowed).
    fn lookup_path(&mut self, name: &str, create: bool) -> Option<usize> {
        let mut it = self.root;
        let mut pos = 0usize;
        let b = name.as_bytes();
        while b.len() - pos >= 2 {
            match find_subslice(&b[pos..], b"::") {
                Some(off) => {
                    let end = pos + off;
                    it = self.lookup_seg(it, &name[pos..end], create)?;
                    pos = end + 2;
                }
                None => break,
            }
        }
        self.lookup_seg(it, &name[pos..], create)
    }

    /// Immutable `Lookup(Name, false)`.
    pub fn tree(&self, name: &str) -> Option<usize> {
        let mut it = self.root;
        let mut pos = 0usize;
        let b = name.as_bytes();
        while b.len() - pos >= 2 {
            match find_subslice(&b[pos..], b"::") {
                Some(off) => {
                    let end = pos + off;
                    it = self.lookup_seg_ro(it, &name[pos..end])?;
                    pos = end + 2;
                }
                None => break,
            }
        }
        self.lookup_seg_ro(it, &name[pos..])
    }

    /// Values of the direct children of the tree node `name` —
    /// `Configuration::Tree(name)->Child` iteration used by
    /// `SectionInSubTree`-style lookups.
    pub fn subtree_values(&self, name: &str) -> Vec<String> {
        let Some(i) = self.tree(name) else {
            return Vec::new();
        };
        self.items[i]
            .children
            .iter()
            .map(|&c| self.items[c].value.clone())
            .filter(|v| !v.is_empty())
            .collect()
    }

    /// `Conf.Set(Name, Value)`.
    pub fn set(&mut self, name: &str, value: &str) {
        if let Some(i) = self.lookup_path(name, true) {
            self.items[i].value = value.to_string();
        }
    }

    /// `Conf.CndSet(Name, Value)` — only when current value is empty.
    pub fn cnd_set(&mut self, name: &str, value: &str) {
        if let Some(i) = self.lookup_path(name, true) {
            if self.items[i].value.is_empty() {
                self.items[i].value = value.to_string();
            }
        }
    }

    /// `Conf.Clear(Name)` — clear value, detach whole subtree.
    pub fn clear(&mut self, name: &str) {
        let Some(top) = self.lookup_path(name, false) else {
            return;
        };
        self.items[top].value.clear();
        let children = std::mem::take(&mut self.items[top].children);
        for c in children {
            self.detach_subtree(c);
        }
    }

    fn detach_subtree(&mut self, idx: usize) {
        let children = std::mem::take(&mut self.items[idx].children);
        for c in children {
            self.detach_subtree(c);
        }
    }

    /// `Conf.Clear(Name, Value)` — remove children whose Value matches.
    pub fn clear_value(&mut self, name: &str, value: &str) {
        let Some(top) = self.lookup_path(name, false) else {
            return;
        };
        let children = std::mem::take(&mut self.items[top].children);
        let mut kept = Vec::with_capacity(children.len());
        for c in children {
            if self.items[c].value == value {
                self.detach_subtree(c);
            } else {
                kept.push(c);
            }
        }
        self.items[top].children = kept;
    }

    /// `Conf.Find(Name, Default)` — default when the item is missing
    /// or its value is empty.
    pub fn find(&self, name: &str, default: &str) -> String {
        match self.tree(name) {
            Some(i) if !self.items[i].value.is_empty() => self.items[i].value.clone(),
            _ => default.to_string(),
        }
    }

    /// Raw stored value, if the item exists.
    pub fn find_raw(&self, name: &str) -> Option<&str> {
        self.tree(name).map(|i| self.items[i].value.as_str())
    }

    /// `Conf.Exists(Name)`.
    pub fn exists(&self, name: &str) -> bool {
        self.tree(name).is_some()
    }

    /// `Conf.FindB` — StringToBool semantics.
    pub fn find_b(&self, name: &str, default: bool) -> bool {
        match self.tree(name) {
            Some(i) => string_to_bool(&self.items[i].value, default),
            None => default,
        }
    }

    /// `Conf.FindI` — strtol base 0 (partial parse allowed).
    pub fn find_i(&self, name: &str, default: i64) -> i64 {
        match self.tree(name) {
            Some(i) => strtol0(&self.items[i].value).unwrap_or(default),
            None => default,
        }
    }

    /// `Conf.FindVector(Name, Default, Keys)`.
    pub fn find_vector(&self, name: &str, default: &str, keys: bool) -> Vec<String> {
        let Some(top) = self.tree(name) else {
            return vectorize(default, ',');
        };
        if !self.items[top].value.is_empty() {
            return vectorize(&self.items[top].value, ',');
        }
        let vec: Vec<String> = self.items[top]
            .children
            .iter()
            .map(|&c| {
                if keys {
                    self.items[c].tag.clone()
                } else {
                    self.items[c].value.clone()
                }
            })
            .collect();
        if vec.is_empty() {
            vectorize(default, ',')
        } else {
            vec
        }
    }

    /// `Item::FullTag(Stop)`.
    fn full_tag(&self, idx: usize, stop: Option<usize>) -> String {
        let mut parts = Vec::new();
        let mut cur = Some(idx);
        while let Some(i) = cur {
            if Some(i) == stop || self.items[i].parent.is_none() {
                break;
            }
            parts.push(self.items[i].tag.clone());
            cur = self.items[i].parent;
        }
        parts.reverse();
        parts.join("::")
    }

    /// `Conf.FindFile(Name, Default)`.
    pub fn find_file(&self, name: &str, default: &str) -> String {
        let mut result = String::new();
        if let Some(ri) = self.tree("RootDir") {
            result = self.items[ri].value.clone();
            if !result.is_empty() && !result.ends_with('/') {
                result.push('/');
            }
        }
        let Some(itm) = self.tree(name) else {
            result.push_str(default);
            return fl_normalize(&result);
        };
        if self.items[itm].value.is_empty() {
            result.push_str(default);
            return fl_normalize(&result);
        }
        let mut val = self.items[itm].value.clone();
        let mut cur = itm;
        while let Some(p) = self.items[cur].parent {
            if self.items[p].value.is_empty() {
                cur = p;
                continue;
            }
            if val.starts_with('/') {
                if val.starts_with("/dev/null") {
                    val.replace_range(0..9, "");
                }
                break;
            }
            if val.starts_with("~/") || val.starts_with("./") || val.starts_with("../") {
                break;
            }
            let pv = self.items[p].value.clone();
            if !pv.ends_with('/') {
                val.insert(0, '/');
            }
            val.insert_str(0, &pv);
            cur = p;
        }
        result.push_str(&val);
        fl_normalize(&result)
    }

    /// `Conf.FindDir(Name, Default)`.
    pub fn find_dir(&self, name: &str, default: &str) -> String {
        let res = self.find_file(name, default);
        if res.ends_with('/') || res.ends_with("/dev/null") {
            return res;
        }
        format!("{res}/")
    }

    /// `Conf.ExistsAny` — `/f` `/d` `/b` `/i` suffix; warns on
    /// unrecognized type abbreviations (appended to `warnings`).
    pub fn exists_any(&mut self, name: &str) -> bool {
        let mut key = name.to_string();
        if key.len() > 2 && key.as_bytes()[key.len() - 2] == b'/' {
            let last = key.as_bytes()[key.len() - 1];
            if b"fdbi".contains(&last) {
                key.truncate(key.len() - 2);
                return self.exists(&key);
            }
            let c = key.as_bytes()[key.len() - 3] as char;
            self.warnings
                .push(format!("Unrecognized type abbreviation: '{c}'"));
        }
        self.exists(name)
    }

    /// `Conf.FindAny` — typed lookup. `/b` defaults to true and `/i`
    /// parses `default` with atoi when the item is missing/empty.
    pub fn find_any(&self, name: &str, default: &str) -> String {
        let mut key = name.to_string();
        let mut ty = '\0';
        if key.len() > 2 && key.as_bytes()[key.len() - 2] == b'/' {
            ty = key.as_bytes()[key.len() - 1] as char;
            key.truncate(key.len() - 2);
        }
        match ty {
            'f' => self.find_file(&key, default),
            'd' => self.find_dir(&key, default),
            'b' => {
                if self.find_b(&key, true) {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            'i' => self.find_i(&key, atoi(default)).to_string(),
            _ => self.find(name, default),
        }
    }

    /// `Conf.MoveSubTree(OldRoot, NewRoot, Overwrite)`.
    pub fn move_subtree(&mut self, old_root: &str, new_root: Option<&str>, overwrite: bool) {
        if old_root.is_empty() {
            return;
        }
        if let Some(nr) = new_root {
            if old_root == nr {
                return;
            }
            let prefix = format!("{old_root}::").to_lowercase();
            if nr.to_lowercase().contains(&prefix) {
                return;
            }
        }
        let Some(old) = self.lookup_path(old_root, false) else {
            return;
        };
        let mut ops: Vec<(String, String)> = Vec::new();
        self.collect_subtree(old, old, &mut ops);
        let new_prefix = new_root.map(|n| format!("{n}::")).unwrap_or_default();
        for (rel, val) in ops {
            let target = format!("{new_prefix}{rel}");
            if overwrite {
                self.set(&target, &val);
            } else {
                self.cnd_set(&target, &val);
            }
        }
        self.items[old].value.clear();
        let children = std::mem::take(&mut self.items[old].children);
        for c in children {
            self.detach_subtree(c);
        }
    }

    /// Post-order DFS: children before node, `FullTag` relative to stop.
    fn collect_subtree(&self, idx: usize, stop: usize, out: &mut Vec<(String, String)>) {
        for &c in &self.items[idx].children {
            self.collect_subtree(c, stop, out);
        }
        if idx != stop {
            let mut parts = Vec::new();
            let mut cur = Some(idx);
            while let Some(i) = cur {
                if i == stop || self.items[i].parent.is_none() {
                    break;
                }
                parts.push(self.items[i].tag.clone());
                cur = self.items[i].parent;
            }
            parts.reverse();
            out.push((parts.join("::"), self.items[idx].value.clone()));
        }
    }

    /// `Conf.Dump(out, root, format, emptyValue)`.
    pub fn dump(&self, root: Option<&str>, format: &str, empty_value: bool) -> String {
        let start = match root {
            None => Some(self.root),
            Some(r) => self.tree(r),
        };
        let Some(start) = start else {
            return String::new();
        };
        let mut out = String::new();
        if root.is_none() {
            // Dump(ostream, NULL, ...) iterates the root's children;
            // the root item itself is never printed.
            for &c in &self.items[start].children {
                self.dump_node(c, format, empty_value, &mut out);
            }
        } else {
            self.dump_node(start, format, empty_value, &mut out);
        }
        out
    }

    fn dump_node(&self, idx: usize, format: &str, empty: bool, out: &mut String) {
        let item = &self.items[idx];
        if empty || !item.value.is_empty() {
            render_item(self, idx, format, out);
        }
        for &c in &item.children {
            self.dump_node(c, format, empty, out);
        }
    }
}

fn render_item(cfg: &Config, idx: usize, format: &str, out: &mut String) {
    let parts = vectorize(format, '%');
    let mut it = parts.iter();
    if let Some(first) = it.next() {
        out.push_str(first);
    }
    while let Some(piece) = it.next() {
        if piece.is_empty() {
            match it.next() {
                Some(n) => {
                    out.push('%');
                    out.push_str(n);
                }
                None => break,
            }
            continue;
        }
        let ty = piece.as_bytes()[0] as char;
        match ty {
            'f' => out.push_str(&cfg.full_tag(idx, None)),
            't' => out.push_str(&cfg.items[idx].tag),
            'v' => out.push_str(&cfg.items[idx].value),
            'F' => out.push_str(&quote_string(&cfg.full_tag(idx, None), "=\"\n")),
            'T' => out.push_str(&quote_string(&cfg.items[idx].tag, "=\"\n")),
            'V' => out.push_str(&quote_string(&cfg.items[idx].value, "=\"\n")),
            'n' => out.push('\n'),
            'N' => out.push('\t'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
        out.push_str(&piece[ty.len_utf8()..]);
    }
}

/// `QuoteString(Str, Bad)`.
pub fn quote_string(s: &str, bad: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        let c = b as char;
        if bad.contains(c)
            || !(b as char).is_ascii_graphic() && b != b' '
            || b == b'%'
            || b <= 0x20
            || b >= 0x7f
        {
            out.push_str(&format!("%{b:02x}"));
        } else {
            out.push(c);
        }
    }
    out
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn fl_normalize(file: &str) -> String {
    let mut f = file.to_string();
    if f.is_empty() {
        return f;
    }
    while let Some(p) = f.find("/./") {
        f.replace_range(p..p + 3, "/");
    }
    while let Some(p) = f.find("//") {
        f.replace_range(p..p + 2, "/");
    }
    if f.starts_with("/dev/null") {
        f.truncate(9);
    }
    f
}

/// `flNotDir`.
pub fn fl_not_dir(file: &str) -> String {
    match file.rfind('/') {
        Some(p) => file[p + 1..].to_string(),
        None => file.to_string(),
    }
}

/// `flExtension`.
pub fn fl_extension(file: &str) -> String {
    match file.rfind('.') {
        Some(p) => file[p + 1..].to_string(),
        None => file.to_string(),
    }
}

/// `VectorizeString(haystack, split)`.
pub fn vectorize(haystack: &str, split: char) -> Vec<String> {
    let mut out = Vec::new();
    if haystack.is_empty() {
        return out;
    }
    let b = haystack.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    loop {
        while i < b.len() && b[i] != split as u8 {
            i += 1;
        }
        out.push(haystack[start..i].to_string());
        start = i + 1;
        if i >= b.len() {
            break;
        }
        i += 1;
    }
    out
}

/// C `atoi` — `strtol(nptr, NULL, 10)`: leading whitespace, optional
/// sign, decimal digits, stops at first non-digit (0 when none).
pub fn atoi(text: &str) -> i64 {
    let t = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (neg, ds) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let mut v: i64 = 0;
    let mut any = false;
    for ch in ds.chars() {
        match ch.to_digit(10) {
            Some(d) => {
                v = v * 10 + d as i64;
                any = true;
            }
            None => break,
        }
    }
    if !any {
        return 0;
    }
    if neg {
        -v
    } else {
        v
    }
}

/// `strtol(Text, nullptr, 0)` — partial parse, base auto-detect.
pub fn strtol0(text: &str) -> Option<i64> {
    let t = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if t.is_empty() {
        return None;
    }
    parse_prefix_int(t)
}

fn parse_prefix_int(t: &str) -> Option<i64> {
    let (neg, ds) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let (radix, digs) = if ds.starts_with("0x") || ds.starts_with("0X") {
        (16u32, &ds[2..])
    } else if ds.len() > 1 && ds.starts_with('0') {
        (8u32, &ds[1..])
    } else {
        (10u32, ds)
    };
    let mut v: i64 = 0;
    let mut any = false;
    for ch in digs.chars() {
        match ch.to_digit(radix) {
            Some(d) => {
                v = v.wrapping_mul(radix as i64).wrapping_add(d as i64);
                any = true;
            }
            None => break,
        }
    }
    if !any {
        if ds.starts_with('0') {
            return Some(0);
        }
        return None;
    }
    Some(if neg { -v } else { v })
}

/// `StringToBool(Text)` three-state form: `Some(true/false)` for
/// recognized senses, `None` for the indeterminate (-1) case.
/// No trimming — `strtol` must consume the entire string and word
/// matches are exact case-insensitive compares.
pub fn string_to_bool_opt(text: &str) -> Option<bool> {
    // strtol(Text, &end, 0) with ParseEnd == TextEnd and 0 <= Res <= 1.
    let t = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let lead_ws = text.len() - t.len();
    if let Some((v, used)) = strtol0_prefix(t) {
        if lead_ws + used == text.len() && (0..=1).contains(&v) {
            return Some(v == 1);
        }
    }
    match text.to_lowercase().as_str() {
        "no" | "false" | "without" | "off" | "disable" => Some(false),
        "yes" | "true" | "with" | "on" | "enable" => Some(true),
        _ => None,
    }
}

/// `strtol` base-0 prefix parse: returns (value, bytes consumed in `t`).
fn strtol0_prefix(t: &str) -> Option<(i64, usize)> {
    let (neg, ds) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let sign_len = t.len() - ds.len();
    let (radix, digs) = if ds.starts_with("0x") || ds.starts_with("0X") {
        (16u32, &ds[2..])
    } else if ds.len() > 1 && ds.starts_with('0') {
        (8u32, &ds[1..])
    } else {
        (10u32, ds)
    };
    let prefix_len = t.len() - digs.len();
    let mut v: i64 = 0;
    let mut used = prefix_len;
    let mut any = false;
    for ch in digs.chars() {
        match ch.to_digit(radix) {
            Some(d) => {
                v = v.wrapping_mul(radix as i64).wrapping_add(d as i64);
                used += ch.len_utf8();
                any = true;
            }
            None => break,
        }
    }
    if !any {
        // "0" alone, or "0x" with no hex digits → strtol yields 0
        // consuming just the '0'.
        if ds.starts_with('0') {
            return Some((0, sign_len + 1));
        }
        return None;
    }
    let _ = sign_len;
    Some((if neg { -v } else { v }, used))
}

/// `StringToBool(Text, Default)`.
pub fn string_to_bool(text: &str, default: bool) -> bool {
    string_to_bool_opt(text).unwrap_or(default)
}

/// `SubstVar(Str, Subst, Contents)`.
pub fn subst_var(s: &str, subst: &str, contents: &str) -> String {
    if subst.is_empty() {
        return s.to_string();
    }
    s.replace(subst, contents)
}

// ---------------------------------------------------------------------------
// Line-oriented parser (ReadConfigFile port)
// ---------------------------------------------------------------------------

const MAGIC_COMMENTS: [&str; 3] = ["clear", "include", "x-apt-configure-index"];

/// Parse outcome: `error` aborts the file parse (first error wins,
/// like `ReadConfigFile` returning false); `warnings` are non-fatal
/// diagnostics collected before the abort or on success.
#[derive(Debug, Default)]
pub struct ParseResult {
    /// First fatal parse error, if any.
    pub error: Option<ParseError>,
    /// Non-fatal warnings (configure-index load failures).
    pub warnings: Vec<ParseError>,
    /// Parse aborted without a syntax error — the reference's
    /// `return _error->Warning(...)` propagates `false` out of
    /// `ReadConfigFile` (e.g. failed `#x-apt-configure-index`).
    pub failed: bool,
}

/// `#include` handler — invoked inline at the directive's position.
/// `target` is the directive word (a trailing `/` means directory),
/// `depth` is the child's depth (parent depth + 1). Return `Err(())`
/// when the include failed; the parser then reports "Included from
/// here" at the directive line.
pub type IncludeFn<'a> = dyn FnMut(&mut Config, &str, usize) -> Result<(), ()> + 'a;

/// `#x-apt-configure-index` handler — return false to emit the
/// "Loading the configure index ... failed!" warning.
pub type IndexFn<'a> = dyn FnMut(&str) -> bool + 'a;

/// Parse config text into `cfg` with no include resolution.
pub fn parse_config_text(cfg: &mut Config, text: &str) -> ParseResult {
    let mut include = |_: &mut Config, _: &str, _: usize| Ok(());
    let mut index = |_: &str| true;
    parse_config_text_full(cfg, text, "<string>", 0, &mut include, &mut index)
}

/// Full `ReadConfigFile` port. `src_name` is used only inside the
/// configure-index warning text. `depth` is the include nesting depth
/// (top-level files use 0).
#[allow(clippy::too_many_arguments)]
pub fn parse_config_text_full(
    cfg: &mut Config,
    text: &str,
    src_name: &str,
    depth: usize,
    include: &mut IncludeFn<'_>,
    index: &mut IndexFn<'_>,
) -> ParseResult {
    let mut st = ParseState {
        cfg,
        src_name: src_name.to_string(),
        parent_tag: String::new(),
        stack: Vec::new(),
        in_comment: false,
        line_buffer: String::new(),
        cur_line: 0,
        depth,
        include,
        index,
        warnings: Vec::new(),
        failed: false,
    };
    let error = st.parse_text(text).err();
    ParseResult {
        error,
        failed: st.failed,
        warnings: st.warnings,
    }
}

struct ParseState<'a> {
    cfg: &'a mut Config,
    src_name: String,
    parent_tag: String,
    stack: Vec<String>,
    in_comment: bool,
    line_buffer: String,
    cur_line: usize,
    depth: usize,
    include: &'a mut IncludeFn<'a>,
    index: &'a mut IndexFn<'a>,
    warnings: Vec<ParseError>,
    failed: bool,
}

impl<'a> ParseState<'a> {
    fn parse_text(&mut self, text: &str) -> Result<(), ParseError> {
        for raw_line in text.lines() {
            self.cur_line += 1;
            self.parse_line(raw_line)?;
            if self.failed {
                break;
            }
        }
        // The reference's CurLine counts consumed newlines + 1: a file
        // ending in '\n' leaves a phantom final line, so end-of-file
        // errors report one past the last `lines()` entry.
        if self.failed {
            return Ok(());
        }
        if text.ends_with('\n') {
            self.cur_line += 1;
        }
        if !self.line_buffer.is_empty() {
            return Err(self.err("Extra junk at end of file"));
        }
        Ok(())
    }

    fn err(&self, msg: &str) -> ParseError {
        ParseError {
            line: self.cur_line,
            message: msg.to_string(),
        }
    }

    fn parse_line(&mut self, raw: &str) -> Result<(), ParseError> {
        let expanded = raw.replace('\t', "        ");
        let input = expanded.trim().to_string();
        let mut line = input.as_str();

        if self.in_comment {
            match line.find("*/") {
                Some(end) => {
                    line = &line[end + 2..];
                    self.in_comment = false;
                }
                None => return Ok(()),
            }
        }

        // // comments (quote-parity on this line).
        if let Some(pos) = find_line_comment(line, "//") {
            line = &line[..pos];
        }
        // # comments except magic directives (prefix match).
        if let Some(pos) = find_hash_comment(line) {
            line = &line[..pos];
        }

        // Remove /* ... */ sections, tracking continuation.
        let mut fragment = String::new();
        let mut rest = line;
        loop {
            match rest.find("/*") {
                Some(start) => {
                    // quote parity before start
                    if !rest[..start].matches('"').count().is_multiple_of(2) {
                        fragment.push_str(&rest[..start + 2]);
                        rest = &rest[start + 2..];
                        continue;
                    }
                    fragment.push_str(&rest[..start]);
                    match rest[start + 2..].find("*/") {
                        Some(end) => {
                            rest = &rest[start + 2 + end + 2..];
                        }
                        None => {
                            self.in_comment = true;
                            break;
                        }
                    }
                }
                None => {
                    fragment.push_str(rest);
                    break;
                }
            }
        }
        if fragment.is_empty() {
            return Ok(());
        }

        // Terminator scan outside quotes.
        let fb = fragment.as_bytes();
        let mut in_quote = false;
        let mut start = 0usize;
        let mut i = 0usize;
        while i < fb.len() {
            let ch = fb[i] as char;
            if ch == '"' {
                in_quote = !in_quote;
            }
            if !in_quote && (ch == '{' || ch == ';' || ch == '}') {
                let seg = fragment[start..i].trim();
                if !self.line_buffer.is_empty() && !seg.is_empty() {
                    self.line_buffer.push(' ');
                }
                if !seg.is_empty() {
                    self.line_buffer.push_str(seg);
                }
                let term = ch;
                start = i + 1;
                self.handle_terminator(term)?;
                if self.failed {
                    return Ok(());
                }
            }
            i += 1;
        }
        let seg = fragment[start..].trim();
        if !seg.is_empty() {
            if !self.line_buffer.is_empty() {
                self.line_buffer.push(' ');
            }
            self.line_buffer.push_str(seg);
        }
        Ok(())
    }

    fn leave_scope(&mut self) {
        match self.stack.pop() {
            Some(p) => self.parent_tag = p,
            None => self.parent_tag.clear(),
        }
    }

    fn handle_terminator(&mut self, term: char) -> Result<(), ParseError> {
        let buffer = std::mem::take(&mut self.line_buffer);
        if term == '{' && buffer.is_empty() {
            return Err(self.err("Block starts with no name."));
        }
        if buffer.is_empty() {
            if term == '}' {
                self.leave_scope();
            }
            return Ok(());
        }

        let mut pos = buffer.as_str();
        let mut tag = match parse_quote_word(&mut pos) {
            Some(t) => t,
            None => return Err(self.err("Malformed tag")),
        };
        let mut word = String::new();
        let mut no_word = false;
        let mut second_missing = false;
        match parse_c_word(&mut pos).or_else(|| parse_quote_word(&mut pos)) {
            Some(v) => word = v,
            None => {
                if term != '{' {
                    word = tag.clone();
                    second_missing = true;
                } else {
                    no_word = true;
                }
            }
        }
        if !pos.is_empty() {
            return Err(self.err("Extra junk after value"));
        }
        if second_missing {
            tag.clear();
        }

        // Scope descent.
        if term == '{' {
            self.stack.push(self.parent_tag.clone());
            if self.parent_tag.is_empty() {
                self.parent_tag = tag.clone();
            } else {
                self.parent_tag.push_str("::");
                self.parent_tag.push_str(&tag);
            }
            tag.clear();
        }

        // Item name.
        let item = if self.parent_tag.is_empty() {
            tag.clone()
        } else if term != '{' || !tag.is_empty() {
            format!("{}::{}", self.parent_tag, tag)
        } else {
            self.parent_tag.clone()
        };

        // Specials.
        if !tag.is_empty() && tag.starts_with('#') {
            if !self.parent_tag.is_empty() {
                return Err(self.err("Directives can only be done at the top level"));
            }
            let directive = tag[1..].to_string();
            match directive.as_str() {
                "clear" => {
                    self.cfg.clear(&word);
                }
                "include" => {
                    if self.depth > 10 {
                        return Err(self.err("Too many nested includes"));
                    }
                    if (self.include)(self.cfg, &word, self.depth + 1).is_err() {
                        return Err(self.err("Included from here"));
                    }
                }
                "x-apt-configure-index" => {
                    if !(self.index)(&word) {
                        self.warnings.push(ParseError {
                            line: self.cur_line,
                            message: format!(
                                "Loading the configure index {word} in file {}:{} failed!",
                                self.src_name, self.cur_line
                            ),
                        });
                        self.failed = true;
                        return Ok(());
                    }
                }
                other => {
                    return Err(self.err(&format!("Unsupported directive '{other}'")));
                }
            }
        } else if tag.is_empty() && !no_word && word == "#clear" {
            return Err(self.err("clear directive requires an option tree as argument"));
        } else {
            if !no_word {
                self.cfg.set(&item, &word);
            }
        }

        if term == '}' {
            self.leave_scope();
        }
        Ok(())
    }
}

/// Find `//` outside quotes (quote parity on the line prefix).
fn find_line_comment(line: &str, needle: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut start = 0usize;
    loop {
        let pos = find_subslice(&b[start..], needle.as_bytes())? + start;
        if b[..pos].iter().filter(|&&c| c == b'"').count() % 2 == 0 {
            return Some(pos);
        }
        start = pos + 1;
    }
}

/// Find `#` outside quotes, skipping magic-comment prefixes.
fn find_hash_comment(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut start = 0usize;
    loop {
        let pos = memchr(b'#', &b[start..])? + start;
        let quoted = b[..pos].iter().filter(|&&c| c == b'"').count() % 2 != 0;
        let magic = MAGIC_COMMENTS
            .iter()
            .any(|m| line[pos + 1..].starts_with(m));
        if !quoted && !magic {
            return Some(pos);
        }
        start = pos + 1;
    }
}

fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&c| c == needle)
}

// ---------------------------------------------------------------------------
// strutl.cc ports: ParseQuoteWord / ParseCWord
// ---------------------------------------------------------------------------

fn is_space_c(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `ParseQuoteWord` — one word, `"`/`[]` sections skipped, `%XX`
/// decoded, `"` stripped. Advances past trailing whitespace.
fn parse_quote_word(s: &mut &str) -> Option<String> {
    let b = s.as_bytes();
    let mut c = 0usize;
    while c < b.len() && b[c] == b' ' {
        c += 1;
    }
    if c >= b.len() {
        return None;
    }
    // Scan to end of word.
    let mut end = c;
    while end < b.len() && !is_space_c(b[end]) {
        if b[end] == b'"' {
            let o = memchr(b'"', &b[end + 1..])?;
            end = end + 1 + o + 1;
            continue;
        }
        if b[end] == b'[' {
            let o = memchr(b']', &b[end + 1..])?;
            end = end + 1 + o + 1;
            continue;
        }
        end += 1;
    }
    // De-quote region s[0..end] (leading spaces included, like apt).
    let region = &s.as_bytes()[..end];
    let mut res = String::new();
    let mut i = 0usize;
    while i < region.len() {
        if region[i] == b'%'
            && i + 2 < region.len()
            && region[i + 1].is_ascii_hexdigit()
            && region[i + 2].is_ascii_hexdigit()
        {
            let h = (hex_val(region[i + 1]) << 4) | hex_val(region[i + 2]);
            res.push(h as char);
            i += 3;
            continue;
        }
        if region[i] != b'"' {
            res.push(region[i] as char);
        }
        i += 1;
    }
    // Skip trailing whitespace.
    let mut np = end;
    while np < b.len() && is_space_c(b[np]) {
        np += 1;
    }
    *s = &s[np..];
    Some(res)
}

fn hex_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// `ParseCWord` — C-style quoted-string concatenation.
fn parse_c_word(s: &mut &str) -> Option<String> {
    let b = s.as_bytes();
    let mut c = 0usize;
    while c < b.len() && b[c] == b' ' {
        c += 1;
    }
    if c >= b.len() {
        return None;
    }
    let mut res = String::new();
    let mut p = c;
    while p < b.len() {
        let ch = b[p];
        if ch == b'"' {
            p += 1;
            while p < b.len() && b[p] != b'"' {
                res.push(b[p] as char);
                p += 1;
            }
            if p >= b.len() {
                return None;
            }
            p += 1; // past closing quote
            continue;
        }
        if p != 0 && is_space_c(ch) && is_space_c(b[p - 1]) {
            p += 1;
            continue;
        }
        if !is_space_c(ch) {
            return None;
        }
        res.push(' ');
        p += 1;
    }
    *s = &s[p..];
    Some(res)
}

// ---------------------------------------------------------------------------
// POSIX ERE (REG_EXTENDED | REG_ICASE) subset — NFA/Pike-VM style matcher
// used for `Dir::Ignore-Files-Silently` (Configuration::MatchAgainstConfig).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EReNode {
    Empty,
    Char(u8), // ASCII-lowercased literal
    Any,
    Class {
        neg: bool,
        items: Vec<ClassItem>,
    },
    Concat(Vec<EReNode>),
    Alt(Vec<EReNode>),
    Repeat {
        node: Box<EReNode>,
        min: u32,
        max: Option<u32>,
    },
    Bol,
    Eol,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Lit(u8),
    Range(u8, u8),
}

struct EReParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> EReParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn next(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<EReNode, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some(b'|') {
            self.i += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(EReNode::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<EReNode, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == b'|' || c == b')' {
                break;
            }
            items.push(self.parse_repeat()?);
        }
        match items.len() {
            0 => Ok(EReNode::Empty),
            1 => Ok(items.pop().unwrap()),
            _ => Ok(EReNode::Concat(items)),
        }
    }

    fn parse_repeat(&mut self) -> Result<EReNode, String> {
        let atom = self.parse_atom()?;
        let (min, max) = match self.peek() {
            Some(b'*') => {
                self.i += 1;
                (0, None)
            }
            Some(b'+') => {
                self.i += 1;
                (1, None)
            }
            Some(b'?') => {
                self.i += 1;
                (0, Some(1))
            }
            Some(b'{') => {
                // {n} {n,} {n,m}
                let save = self.i;
                self.i += 1;
                let mut min = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        min.push(c as char);
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                if min.is_empty() {
                    self.i = save;
                    return Ok(atom);
                }
                let max = match self.peek() {
                    Some(b',') => {
                        self.i += 1;
                        let mut m = String::new();
                        while let Some(c) = self.peek() {
                            if c.is_ascii_digit() {
                                m.push(c as char);
                                self.i += 1;
                            } else {
                                break;
                            }
                        }
                        if m.is_empty() {
                            None // {n,}
                        } else {
                            Some(m.parse::<u32>().map_err(|_| "bad interval")?)
                        }
                    }
                    _ => Some(min.parse::<u32>().map_err(|_| "bad interval")?),
                };
                if self.peek() != Some(b'}') {
                    // Not a valid interval — regcomp would fail.
                    return Err("bad interval".to_string());
                }
                self.i += 1;
                let mn: u32 = min.parse().map_err(|_| "bad interval")?;
                (mn, max)
            }
            _ => return Ok(atom),
        };
        // Lazy suffix '?' makes it non-greedy — matching result is the
        // same for existence checks; accept and ignore.
        if self.peek() == Some(b'?') {
            self.i += 1;
        }
        Ok(EReNode::Repeat {
            node: Box::new(atom),
            min,
            max,
        })
    }

    fn parse_atom(&mut self) -> Result<EReNode, String> {
        match self.next() {
            None => Ok(EReNode::Empty),
            Some(b'(') => {
                let n = self.parse_alt()?;
                if self.next() != Some(b')') {
                    return Err("unmatched (".to_string());
                }
                Ok(n)
            }
            Some(b')') => Err("unmatched )".to_string()),
            Some(b'[') => self.parse_class(),
            Some(b'.') => Ok(EReNode::Any),
            Some(b'^') => Ok(EReNode::Bol),
            Some(b'$') => Ok(EReNode::Eol),
            Some(b'\\') => match self.next() {
                None => Err("trailing backslash".to_string()),
                Some(c) => Ok(EReNode::Char(c.to_ascii_lowercase())),
            },
            Some(c) => Ok(EReNode::Char(c.to_ascii_lowercase())),
        }
    }

    fn parse_class(&mut self) -> Result<EReNode, String> {
        let mut neg = false;
        if self.peek() == Some(b'^') {
            neg = true;
            self.i += 1;
        }
        // ']' as first char is a literal in POSIX.
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = match self.next() {
                None => return Err("unterminated [".to_string()),
                Some(c) => c,
            };
            if c == b']' && !first {
                break;
            }
            first = false;
            let lo = if c == b'\\' {
                match self.next() {
                    None => return Err("trailing backslash".to_string()),
                    Some(e) => e,
                }
            } else {
                c
            };
            // Range?
            if self.peek() == Some(b'-')
                && self.b.get(self.i + 1).copied() != Some(b']')
                && self.b.get(self.i + 1).is_some()
            {
                self.i += 1; // '-'
                let mut hi = self.next().unwrap();
                if hi == b'\\' {
                    hi = self.next().ok_or("trailing backslash")?;
                }
                items.push(ClassItem::Range(
                    lo.to_ascii_lowercase(),
                    hi.to_ascii_lowercase(),
                ));
            } else {
                items.push(ClassItem::Lit(lo.to_ascii_lowercase()));
            }
        }
        Ok(EReNode::Class { neg, items })
    }
}

/// `regcomp(REG_EXTENDED|REG_ICASE)` + `regexec` (unanchored search).
/// Returns `Err` for patterns the reference would reject.
pub fn ere_match(pattern: &str, text: &str) -> Result<bool, String> {
    let mut p = EReParser {
        b: pattern.as_bytes(),
        i: 0,
    };
    let ast = p.parse_alt()?;
    if p.i != p.b.len() {
        return Err("trailing garbage".to_string());
    }
    // Unanchored: try every start offset.
    let tb = text.as_bytes();
    for start in 0..=tb.len() {
        if ere_match_at(&ast, tb, start) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ere_match_at(ast: &EReNode, text: &[u8], start: usize) -> bool {
    ere_ends(ast, text, start).iter().any(|&e| e <= text.len())
}

/// All end positions reachable by matching `node` at `pos`.
/// Bounded: at most text.len()+1 distinct positions per call.
fn ere_ends(node: &EReNode, text: &[u8], pos: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    ere_ends_into(node, text, pos, &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

fn ere_ends_into(node: &EReNode, text: &[u8], pos: usize, out: &mut Vec<usize>) {
    match node {
        EReNode::Empty => out.push(pos),
        EReNode::Char(c) => {
            if pos < text.len() && text[pos].to_ascii_lowercase() == *c {
                out.push(pos + 1);
            }
        }
        EReNode::Any => {
            if pos < text.len() {
                out.push(pos + 1);
            }
        }
        EReNode::Bol => {
            if pos == 0 {
                out.push(pos);
            }
        }
        EReNode::Eol => {
            if pos == text.len() {
                out.push(pos);
            }
        }
        EReNode::Class { neg, items } => {
            if pos < text.len() {
                let b = text[pos].to_ascii_lowercase();
                let mut hit = false;
                for it in items {
                    match it {
                        ClassItem::Lit(l) => {
                            if b == *l {
                                hit = true;
                                break;
                            }
                        }
                        ClassItem::Range(lo, hi) => {
                            if b >= *lo && b <= *hi {
                                hit = true;
                                break;
                            }
                        }
                    }
                }
                if hit != *neg {
                    out.push(pos + 1);
                }
            }
        }
        EReNode::Concat(items) => {
            let mut positions = vec![pos];
            for item in items {
                let mut next = Vec::new();
                for &p in &positions {
                    ere_ends_into(item, text, p, &mut next);
                }
                next.sort_unstable();
                next.dedup();
                positions = next;
                if positions.is_empty() {
                    return;
                }
            }
            out.extend(positions);
        }
        EReNode::Alt(branches) => {
            for b in branches {
                ere_ends_into(b, text, pos, out);
            }
        }
        EReNode::Repeat { node, min, max } => {
            let mut positions = vec![pos];
            // Mandatory repetitions.
            for _ in 0..*min {
                let mut next = Vec::new();
                for &p in &positions {
                    ere_ends_into(node, text, p, &mut next);
                }
                next.sort_unstable();
                next.dedup();
                positions = next;
                if positions.is_empty() {
                    return;
                }
            }
            // Optional repetitions: union of ends after each count.
            let extra = match max {
                Some(mx) => mx.saturating_sub(*min),
                None => u32::MAX,
            };
            // `all` tracks every position ever reached; unbounded
            // iteration stops at fixpoint (next ⊆ all).
            let mut all: Vec<usize> = positions.clone();
            for _ in 0..extra {
                out.extend(positions.iter().copied());
                let mut next = Vec::new();
                for &p in &positions {
                    ere_ends_into(node, text, p, &mut next);
                }
                next.sort_unstable();
                next.dedup();
                if max.is_none() && next.iter().all(|p| all.contains(p)) {
                    break;
                }
                for &p in &next {
                    if !all.contains(&p) {
                        all.push(p);
                    }
                }
                positions = next;
                if positions.is_empty() {
                    break;
                }
            }
            if extra == u32::MAX || matches!(max, Some(mx) if *min + extra >= *mx) {
                // Ensure ends at the final allowed count are included:
                // the loop above already extended `out` before each
                // expansion, covering counts min..min+extra-1; add the
                // last positions once more.
                out.extend(positions.iter().copied());
            }
        }
    }
}

/// `regcomp` validity probe for `MatchAgainstConfig` setup.
pub fn ere_valid(pattern: &str) -> bool {
    let mut p = EReParser {
        b: pattern.as_bytes(),
        i: 0,
    };
    match p.parse_alt() {
        Ok(_) => p.i == p.b.len(),
        Err(_) => false,
    }
}

#![forbid(unsafe_code)]

//! SigmaOS apt-mark — faithful port of apt 2.8.4 `apt-mark(8)`.
//!
//! Wires `pkgInitConfig` (builtin defaults + APT_CONFIG + apt.conf.d +
//! apt.conf), `pkgInitSystem` (debSystem defaults), then delegates
//! option parsing and command dispatch to `apt_mark::run`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use apt_mark::config::{parse_config_text_full, Config, ParseResult};
use apt_mark::{defaults, Diags};

// ---------------------------------------------------------------------------
// Diagnostics bridging — lib::Diags collects; we dump at the right times.
// ---------------------------------------------------------------------------

fn diag(diags: &Diags, level: char, message: String) {
    match level {
        'E' => diags.error(message),
        'W' => diags.warning(message),
        _ => diags.notice(message),
    }
}

fn dump(diags: &Diags, threshold: apt_mark::Level) {
    diags.dump(&mut std::io::stderr(), threshold);
}

// ---------------------------------------------------------------------------
// errno → strerror table (common cases; fallback uses the OS message)
// ---------------------------------------------------------------------------

fn errno_str(errno: i32) -> String {
    let name = match errno {
        1 => "Operation not permitted",
        2 => "No such file or directory",
        5 => "Input/output error",
        12 => "Cannot allocate memory",
        13 => "Permission denied",
        20 => "Not a directory",
        21 => "Is a directory",
        27 => "File too large",
        30 => "Read-only file system",
        36 => "File name too long",
        40 => "Too many levels of symbolic links",
        _ => return String::new(),
    };
    name.to_string()
}

fn open_warning(path: &str, err: &std::io::Error) -> String {
    let errno = err.raw_os_error().unwrap_or(0);
    let text = errno_str(errno);
    if text.is_empty() {
        format!("Unable to read {path} - open ({errno}: {err})")
    } else {
        format!("Unable to read {path} - open ({errno}: {text})")
    }
}

// ---------------------------------------------------------------------------
// File loading (ReadConfigFile / ReadConfigDir / GetListOfFilesInDir)
// ---------------------------------------------------------------------------

fn fl_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(p) => &name[p + 1..],
        None => name,
    }
}

fn list_config_files(cfg: &Config, diags: &Diags, dir: &str) -> Option<Vec<PathBuf>> {
    let ignore_pats = cfg.find_vector("Dir::Ignore-Files-Silently", "", false);
    let mut silent_ignore: Vec<String> = Vec::new();
    for pat in &ignore_pats {
        if apt_mark::config::ere_valid(pat) {
            silent_ignore.push(pat.clone());
        } else {
            diag(
                diags,
                'W',
                format!(
                    "Invalid regular expression '{pat}' in configuration option 'Dir::Ignore-Files-Silently' will be ignored."
                ),
            );
        }
    }
    let silent_matches = |name: &str| -> bool {
        silent_ignore
            .iter()
            .any(|p| apt_mark::config::ere_match(p, name).unwrap_or(false))
    };

    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            if e.raw_os_error() == Some(13) {
                diag(
                    diags,
                    'W',
                    format!("Unable to read {dir} - opendir (13: Permission denied)"),
                );
            } else {
                diag(
                    diags,
                    'E',
                    format!("Unable to read {dir} - opendir ({})", e),
                );
            }
            return Some(Vec::new());
        }
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let p = ent.path();
        let md = std::fs::metadata(&p).ok();
        let is_reg = md.as_ref().map(|m| m.is_file()).unwrap_or(false);
        if !is_reg {
            let is_dir = md.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let d_ext = fl_extension(name);
            if is_dir && (d_ext.is_empty() || d_ext == name || d_ext != "conf") {
                continue;
            }
            if !silent_matches(name) {
                diag(
                    diags,
                    'N',
                    format!("Ignoring '{name}' in directory '{dir}' as it is not a regular file"),
                );
            }
            continue;
        }
        let ext = fl_extension(name);
        if ext == name {
            // no '.' — accepted
        } else if ext != "conf" {
            if !silent_matches(name) {
                diag(
                    diags,
                    'N',
                    format!(
                        "Ignoring file '{name}' in directory '{dir}' as it has an invalid filename extension"
                    ),
                );
            }
            continue;
        }
        let mut ok = true;
        let mut bad = false;
        for (i, c) in name.chars().enumerate() {
            let good = c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.');
            if !good {
                bad = true;
                break;
            }
            if i == name.len() - 1 && c == '.' {
                ok = false;
            }
        }
        if bad || !ok {
            continue;
        }
        out.push(p);
    }
    out.sort();
    Some(out)
}

fn read_config_dir(cfg: &mut Config, diags: &Diags, dir: &str, depth: usize) -> bool {
    let Some(files) = list_config_files(cfg, diags, dir) else {
        diag(
            diags,
            'E',
            format!("List of files can't be created as '{dir}' is not a directory"),
        );
        return false;
    };
    let mut good = true;
    for f in files {
        let path = f.to_string_lossy().into_owned();
        if !read_config_file(cfg, diags, &path, depth) {
            good = false;
        }
    }
    good
}

fn read_config_file(cfg: &mut Config, diags: &Diags, path: &str, depth: usize) -> bool {
    if Path::new(path).is_dir() {
        diag(
            diags,
            'E',
            "Read error - read (21: Is a directory)".to_string(),
        );
        return true;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            diag(diags, 'W', open_warning(path, &e));
            return false;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_into(cfg, diags, &text, path, depth)
}

fn parse_into(cfg: &mut Config, diags: &Diags, text: &str, src_name: &str, depth: usize) -> bool {
    let d = diags;
    let mut include = move |c: &mut Config, target: &str, child_depth: usize| {
        let ok = if target.ends_with('/') {
            read_config_dir(c, d, target, child_depth)
        } else {
            read_config_file(c, d, target, child_depth)
        };
        if ok {
            Ok(())
        } else {
            Err(())
        }
    };
    let d2 = diags;
    let mut index = move |word: &str| {
        if word.is_empty() {
            return true;
        }
        let mut tmp = Config::new();
        read_config_file(&mut tmp, d2, word, 0)
    };
    let res: ParseResult =
        parse_config_text_full(cfg, text, src_name, depth, &mut include, &mut index);
    for w in &res.warnings {
        diag(diags, 'W', w.message.clone());
    }
    if res.failed {
        return false;
    }
    match res.error {
        Some(e) => {
            diag(
                diags,
                'E',
                format!("Syntax error {src_name}:{}: {}", e.line, e.message),
            );
            false
        }
        None => true,
    }
}

// ---------------------------------------------------------------------------
// pkgInitConfig / pkgInitSystem
// ---------------------------------------------------------------------------

fn native_arch() -> String {
    if let Ok(out) = std::process::Command::new("dpkg")
        .arg("--print-architecture")
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    match std::env::consts::ARCH {
        "x86_64" => "amd64".to_string(),
        "aarch64" => "arm64".to_string(),
        "arm" => "armhf".to_string(),
        "riscv64" => "riscv64".to_string(),
        "ppc64le" => "ppc64le".to_string(),
        "s390x" => "s390x".to_string(),
        other => other.to_string(),
    }
}

fn apply_ops(cfg: &mut Config, ops: &[(&str, &str, bool)]) {
    for (name, value, cnd) in ops {
        let v = match *value {
            "@ARCH@" => native_arch(),
            "@BINARY@" => "apt-mark".to_string(),
            other => other.to_string(),
        };
        if *cnd {
            cfg.cnd_set(name, &v);
        } else {
            cfg.set(name, &v);
        }
    }
}

fn pkg_init_config(cfg: &mut Config, diags: &Diags) -> bool {
    apply_ops(cfg, defaults::INIT_OPS);

    if let Ok(cfg_env) = std::env::var("APT_CONFIG") {
        if !cfg_env.is_empty() {
            if Path::new(&cfg_env).exists() {
                read_config_file(cfg, diags, &cfg_env, 0);
            } else {
                diag(
                    diags,
                    'W',
                    format!(
                        "Unable to read {cfg_env} - RealFileExists (2: No such file or directory)"
                    ),
                );
            }
        }
    }

    let parts = cfg.find_dir("Dir::Etc::parts", "/dev/null");
    if Path::new(&parts).is_dir() {
        read_config_dir(cfg, diags, &parts, 0);
    } else if !parts.ends_with("/dev/null") {
        diag(
            diags,
            'W',
            format!("Unable to read {parts} - DirectoryExists (2: No such file or directory)"),
        );
    }

    let fname = cfg.find_file("Dir::Etc::main", "/dev/null");
    if Path::new(&fname).exists() {
        read_config_file(cfg, diags, &fname, 0);
    }

    !diags.has_error()
}

fn fl_combine(a: &str, b: &str) -> String {
    let mut r = a.trim_end_matches('/').to_string();
    r.push('/');
    r.push_str(b.trim_start_matches('/'));
    r
}

fn dpkg_status_location(cfg: &Config) -> String {
    let dir = cfg.find("Dir", "/");
    let cnf_state = cfg.find("Dir::State", "var/lib/apt");
    let statedir = if cnf_state.ends_with("/apt/") {
        cnf_state[..cnf_state.len() - 5].to_string()
    } else if cnf_state.ends_with("/apt") {
        cnf_state[..cnf_state.len() - 4].to_string()
    } else {
        String::new()
    };
    let state = if statedir.is_empty() {
        "var/lib/dpkg".to_string()
    } else {
        fl_combine(&statedir, "dpkg")
    };
    let mut val = "status".to_string();
    if !state.ends_with('/') {
        val.insert(0, '/');
    }
    val.insert_str(0, &state);
    if !dir.ends_with('/') {
        val.insert(0, '/');
    }
    val.insert_str(0, &dir);
    val
}

fn pkg_init_system(cfg: &mut Config) {
    apply_ops(cfg, defaults::SYSTEM_OPS);
    if !cfg.exists("Dir::State::status") {
        let loc = dpkg_status_location(cfg);
        cfg.set("Dir::State::status", &loc);
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let diags = Diags::new();
    let mut cfg = Config::new();

    if !pkg_init_config(&mut cfg, &diags) {
        dump(&diags, apt_mark::Level::Notice);
        return ExitCode::from(100);
    }

    // BinarySpecificConfiguration: only `Binary` is set for apt-mark
    // (the apt/apt-config CndSet block does not apply).
    cfg.set("Binary", "apt-mark");

    // pkgInitSystem — debSystem defaults. CndSet semantics mean user
    // -o/-c values applied during run()'s parse still win.
    pkg_init_system(&mut cfg);

    let code = apt_mark::run(&mut cfg, &args, &diags);
    ExitCode::from(code as u8)
}

//! SigmaOS-apt-mark — show and change automatic/manual/hold marks.
//!
//! `apt-mark [--file PATH] <command>`:
//!   auto|manual|hold <pkg...>   set a mark
//!   unmark <pkg...>             clear marks
//!   show <pkg>                  show one package's mark
//!   list [auto|manual|hold]     list marked packages
//!   stats                       mark counts
//!
//! Database: `--file PATH`, `$SIGMAOS_APT_MARKS`, else
//! `$XDG_STATE_HOME/sigmaos/apt-marks` (default `~/.local/state/...`).

use std::path::PathBuf;
use std::process::ExitCode;

use apt_mark::{Mark, Marks};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("apt-mark: {msg}");
    ExitCode::FAILURE
}

fn usage() -> ! {
    eprintln!(
        "usage: apt-mark [--file PATH] <command>\n\
         \n\
         commands:\n\
         \x20 auto|manual|hold <pkg...>   set a mark\n\
         \x20 unmark <pkg...>             clear marks\n\
         \x20 show <pkg>                  show one package's mark\n\
         \x20 list [auto|manual|hold]     list marked packages\n\
         \x20 stats                       mark counts"
    );
    std::process::exit(2);
}

fn db_path(args: &[String]) -> Result<(PathBuf, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_APT_MARKS")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .ok()
                .map(|d| PathBuf::from(d).join("sigmaos/apt-marks"))
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/state/sigmaos/apt-marks"))
        })
        .unwrap_or_else(|| PathBuf::from("apt-marks"));
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--file" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--file requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((path, rest))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
    }
    let (path, rest) = match db_path(&args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let (cmd, rest) = match rest.split_first() {
        Some((c, r)) => (c.as_str(), r),
        None => usage(),
    };
    let mut db = match Marks::open(&path) {
        Ok(d) => d,
        Err(e) => return fail(format!("cannot open {}: {e}", path.display())),
    };

    match cmd {
        "auto" | "manual" | "hold" => {
            if rest.is_empty() {
                usage();
            }
            for pkg in rest {
                let r = match cmd {
                    "auto" => db.mark_auto(pkg),
                    "manual" => db.mark_manual(pkg),
                    _ => db.mark_hold(pkg),
                };
                if let Err(e) = r {
                    return fail(format!("{pkg}: {e}"));
                }
            }
        }
        "unmark" => {
            if rest.is_empty() {
                usage();
            }
            for pkg in rest {
                if let Err(e) = db.clear(pkg) {
                    return fail(format!("{pkg}: {e}"));
                }
            }
        }
        "show" => {
            let pkg = match rest.first() {
                Some(p) => p,
                None => usage(),
            };
            match db.get(pkg) {
                Some(m) => println!("{pkg} {m}"),
                None => println!("{pkg} (unmarked)"),
            }
        }
        "list" => {
            let mark = match rest.first().map(String::as_str) {
                Some("auto") => Some(Mark::Auto),
                Some("manual") => Some(Mark::Manual),
                Some("hold") => Some(Mark::Hold),
                Some(_) => usage(),
                None => None,
            };
            match mark {
                Some(m) => {
                    for p in db.list(m) {
                        println!("{p}");
                    }
                }
                None => {
                    for (p, m) in db.all() {
                        println!("{p} {m}");
                    }
                }
            }
        }
        "stats" => {
            println!("auto: {}", db.list(Mark::Auto).len());
            println!("manual: {}", db.list(Mark::Manual).len());
            println!("hold: {}", db.list(Mark::Hold).len());
        }
        _ => usage(),
    }
    ExitCode::SUCCESS
}

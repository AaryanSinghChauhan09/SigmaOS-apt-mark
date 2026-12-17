//! SigmaOS-apt-mark — show and change automatic/manual/hold marks.
//!
//! `apt-mark [--file PATH] <command>`:
//!   auto|manual <pkg...>       set install mark
//!   hold|unhold <pkg...>       set/clear hold (orthogonal to install mark)
//!   unmark <pkg...>            clear all marks
//!   show <pkg>                 show one package's marks
//!   list [auto|manual|hold]    list marked packages
//!   stats                      mark counts
//!
//! Database: `--file PATH`, `$SIGMAOS_APT_MARKS`, else
//! `$XDG_STATE_HOME/sigmaos/apt-marks` (default `~/.local/state/...`).

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::path::PathBuf;
use std::process::ExitCode;

use apt_mark::{Mark, Marks};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("apt-mark: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: apt-mark [--file PATH] <command>\n\
     \n\
     commands:\n\
     \x20 auto|manual <pkg...>       set install mark\n\
     \x20 hold|unhold <pkg...>       set/clear hold\n\
     \x20 unmark <pkg...>            clear all marks\n\
     \x20 show <pkg>                 show one package's marks\n\
     \x20 list [auto|manual|hold]    list marked packages\n\
     \x20 stats                      mark counts";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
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
        help();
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
        "auto" | "manual" => {
            if rest.is_empty() {
                usage();
            }
            for pkg in rest {
                let r = if cmd == "auto" {
                    db.mark_auto(pkg)
                } else {
                    db.mark_manual(pkg)
                };
                if let Err(e) = r {
                    return fail(format!("{pkg}: {e}"));
                }
            }
        }
        "hold" | "unhold" => {
            if rest.is_empty() {
                usage();
            }
            for pkg in rest {
                let r = if cmd == "hold" {
                    db.mark_hold(pkg)
                } else {
                    db.unhold(pkg)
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
            let st = db.state(pkg);
            if st.install.is_none() && !st.hold {
                println!("{pkg} (unmarked)");
            } else {
                if let Some(m) = st.install {
                    println!("{pkg} {m}");
                }
                if st.hold {
                    println!("{pkg} hold");
                }
            }
        }
        "list" => match rest.first().map(String::as_str) {
            Some("auto") => {
                for p in db.list(Mark::Auto) {
                    println!("{p}");
                }
            }
            Some("manual") => {
                for p in db.list(Mark::Manual) {
                    println!("{p}");
                }
            }
            Some("hold") => {
                for p in db.list_held() {
                    println!("{p}");
                }
            }
            Some(_) => usage(),
            None => {
                for (p, st) in db.all() {
                    if let Some(m) = st.install {
                        println!("{p} {m}");
                    }
                    if st.hold {
                        println!("{p} hold");
                    }
                }
            }
        },
        "stats" => {
            println!("auto: {}", db.list(Mark::Auto).len());
            println!("manual: {}", db.list(Mark::Manual).len());
            println!("hold: {}", db.list_held().len());
        }
        _ => usage(),
    }
    ExitCode::SUCCESS
}

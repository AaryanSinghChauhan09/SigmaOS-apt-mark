//! Integration tests for the `apt-mark` CLI — AAA pattern.

use std::path::PathBuf;
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_apt-mark"))
}

fn db_file(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("aptmark-it-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("marks")
}

fn run(args: &[&str]) -> std::process::Output {
    bin().args(args).output().unwrap()
}

fn stdout(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn mark_show_and_list_roundtrip() {
    // Arrange
    let db = db_file("roundtrip");
    let f = db.to_str().unwrap();

    // Act + Assert: mark two packages, one auto one manual
    assert!(run(&["--file", f, "auto", "libc6"]).status.success());
    assert!(run(&["--file", f, "manual", "bash"]).status.success());

    let out = stdout(&run(&["--file", f, "list", "auto"]));
    assert_eq!(out.trim(), "libc6");
    let out = stdout(&run(&["--file", f, "list", "manual"]));
    assert_eq!(out.trim(), "bash");

    // show reports the mark
    let out = stdout(&run(&["--file", f, "show", "bash"]));
    assert!(out.contains("bash manual"), "unexpected show output: {out}");

    // stats counts both
    let out = stdout(&run(&["--file", f, "stats"]));
    assert!(out.contains("auto: 1"), "{out}");
    assert!(out.contains("manual: 1"), "{out}");
    assert!(out.contains("hold: 0"), "{out}");
}

#[test]
fn hold_is_orthogonal_to_install_mark() {
    // Arrange
    let db = db_file("hold");
    let f = db.to_str().unwrap();

    // Act
    run(&["--file", f, "manual", "kernel"]);
    assert!(run(&["--file", f, "hold", "kernel"]).status.success());

    // Assert: package appears under both manual and hold listings
    let out = stdout(&run(&["--file", f, "list", "manual"]));
    assert!(out.contains("kernel"));
    let out = stdout(&run(&["--file", f, "list", "hold"]));
    assert!(out.contains("kernel"));

    // unhold keeps the install mark
    assert!(run(&["--file", f, "unhold", "kernel"]).status.success());
    let out = stdout(&run(&["--file", f, "list", "hold"]));
    assert!(!out.contains("kernel"));
    let out = stdout(&run(&["--file", f, "show", "kernel"]));
    assert!(out.contains("kernel manual"), "{out}");
}

#[test]
fn unmark_clears_all_state() {
    // Arrange
    let db = db_file("unmark");
    let f = db.to_str().unwrap();
    run(&["--file", f, "auto", "foo"]);
    run(&["--file", f, "hold", "foo"]);

    // Act
    assert!(run(&["--file", f, "unmark", "foo"]).status.success());

    // Assert
    let out = stdout(&run(&["--file", f, "show", "foo"]));
    assert!(out.contains("unmarked"), "{out}");
}

#[test]
fn env_var_selects_database() {
    // Arrange: SIGMAOS_APT_MARKS overrides the default state path
    let db = db_file("env");
    let f = db.to_str().unwrap();

    // Act
    let o = Command::new(env!("CARGO_BIN_EXE_apt-mark"))
        .args(["manual", "envpkg"])
        .env("SIGMAOS_APT_MARKS", f)
        .output()
        .unwrap();

    // Assert
    assert!(o.status.success());
    assert!(db.exists());
    let text = std::fs::read_to_string(&db).unwrap();
    assert!(text.contains("manual\tenvpkg"), "{text}");
}

#[test]
fn help_exits_zero_on_stdout() {
    let o = run(&["--help"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("usage: apt-mark"));
    assert!(o.stderr.is_empty());
}

#[test]
fn usage_errors_exit_nonzero() {
    // no command -> usage, exit 2
    let o = run(&[]);
    assert_eq!(o.status.code(), Some(2));

    // unknown command -> usage, exit 2
    let o = run(&["bogus"]);
    assert_eq!(o.status.code(), Some(2));

    // --file without value -> error exit 1
    let o = run(&["--file"]);
    assert_eq!(o.status.code(), Some(1));

    // command missing package args -> usage exit 2
    let db = db_file("usage");
    let f = db.to_str().unwrap();
    let o = run(&["--file", f, "auto"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn malformed_database_is_rejected() {
    // Arrange
    let db = db_file("malformed");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::write(&db, "bogus-state\tpkg\n").unwrap();

    // Act + Assert: open fails with nonzero exit
    let o = run(&["--file", db.to_str().unwrap(), "list"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("malformed"));
}

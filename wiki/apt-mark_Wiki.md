# SigmaOS-apt-mark Component Wiki

set/clear auto/manual/hold marks and query mark state

## Component contract

- **Provides:** `apt-mark`, `sigmaos-apt-mark`
- **Maturity:** Implemented
- **Language:** rust

## Engineering principles

SigmaOS components follow fleet-wide rules: single responsibility,
fail-fast errors, secure defaults, SOLID/GRASP, DRY/KISS/YAGNI,
AAA + FIRST testing, SigmaOS identity only, GPL-3.0-or-later, and
`#![forbid(unsafe_code)]` outside kernel/driver modules.

## Development & verification

- Run the build/test/lint gates documented in `AGENTS.md` and `README.md`
  before committing (e.g. `cargo build`, `cargo test`,
  `cargo clippy -- -D warnings`, `cargo fmt --check` for Rust crates).
- Agents must read `.agents/skills/sigmaos-apt-mark-maintenance/SKILL.md` before changing code, tests, manifests, or docs.

## See Also

- [Home](Home.md)
- [SigmaOS connector](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet registry and hub

---

*This page summarizes registry metadata; implementation status is established from the component repository's source, CI, and release evidence.*

## Faithful-port status (apt 2.8.4)

`SigmaOS-apt-mark` is a line-level port of upstream `apt-mark(8)`:

- **Cache**: decodes `pkgcache.bin` (cache format v16 — header, hash
  tables, Group/Package/Version/Provides/Dependency/DependencyData/
  VerFile/DescFile/PkgFile/ReleaseFile pools, `sHash` djb2 ordering).
  Falls back to building the cache from the dpkg status file plus apt
  `Packages`/`Sources` indices (gzip/bzip2/xz/lz4/zstd) when the binary
  cache is absent or fails validation.
- **Marks**: `auto`/`manual`/`markauto`/`unmarkauto` write
  `extended_states` stanzas (`Package`/`Architecture`/`Auto-Installed`),
  merging existing sections and dropping obsolete ones like upstream
  `writeStateFile`.
- **Selections**: `hold`/`unhold`/`install`/`remove`/`deinstall`/`purge`
  drive `StateChanges::Save` — `dpkg --merge-avail` dummy records for
  not-installed hold/install targets, `dpkg --set-selections` with
  unhold→install/deinstall resolution, `ExecWait` diagnostics, and
  `Debug::pkgDpkgPm` print-instead-of-exec.
- **minimize-manual**: full depcache traversal — `IsImportantDep`
  (critical deps + Recommends per `APT::Install-Recommends`/`Sections`,
  Suggests per `APT::Install-Suggests`), `AllTargets` over version +
  provide satisfaction (`debVersioningSystem::CheckDep` port incl.
  epoch/revision handling), `IsIgnorable` self-conflict and
  Multi-Arch-implicit rules, `APT::Never-MarkAuto-Sections` roots.
- **Name resolution**: exact/glob/regex/task patterns via
  `PackageSet::FromCommandLine` semantics.

Differential verification vs `apt-mark` 2.8.4ubuntu0.1: all `show*`
listings, mark flows (incl. "already set"/"not installed"/"Unable to
locate" paths), extended_states file contents, simulate output, and
the non-root `dpkg --set-selections` failure path are byte-identical.

Known edges: `~task` patterns hit the upstream regex-parse error path;
corrupt-compressor index diagnostics use generic text.

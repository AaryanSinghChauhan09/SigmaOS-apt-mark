# SigmaOS-apt-mark

set/clear auto/manual/hold marks and query mark state

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `apt-mark`, `sigmaos-apt-mark`
- **Depends on:** none declared
- **Test evidence:** `Compiles and passes AAA unit tests; tests/build-deb.sh PASS`
- **Next milestone:** Integrate with SigmaOS package manager for auto/manual dependency tracking

## Modules

- `config`
- `defaults`

## Overview

`apt-mark`-compatible package mark manager for SigmaOS — set/clear auto/manual/hold marks and query mark state.

- **Category:** Package Management
- **Engine:** package_manager
- **Language:** Rust

## Usage

Faithful port of apt 2.8.4 `apt-mark(8)` — same commands, options, output,
and exit codes as the reference tool.

```sh
apt-mark auto|manual pkg1 [pkg2 ...]   # mark packages auto/manual
apt-mark minimize-manual               # mark deps of metapackages auto
apt-mark hold|unhold pkg...            # set/clear dpkg hold
apt-mark install|remove|deinstall|purge pkg...
apt-mark showauto|showmanual           # list auto/manual packages
apt-mark showhold|showinstall|showdeinstall|showpurge [pkg...]
apt-mark markauto|unmarkauto pkg...    # obsolete compat commands
```

Options: `-f/--file` (extended_states path), `-s` simulate, `-y`, `-v`,
`-o` config overrides, `-c` config file, `--`, `--help`, `--version`.

Package state is read from `pkgcache.bin` (cache format v16 decoder);
when the binary cache is missing or stale the port falls back to parsing
the dpkg status file plus apt `Packages` indices (all supported
compressions). Auto/manual marks persist in the apt `extended_states`
file; hold/install/remove selections are applied via
`dpkg --set-selections` exactly like upstream `StateChanges::Save`.



## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

Tests follow AAA pattern; where the component mirrors a standard Debian
tool, output is verified byte-identical against the reference
implementation.

## Packaging

`scripts/build-deb.sh` builds the binary with cargo and packs it as
`sigmaos-apt-mark_<ver>_<arch>.deb` via `dpkg-deb` for the SigmaOS Debian
overlay (`SigmaOS-pkgs-deb`, suite `trixie-sigmaos`). The binary
installs as `/usr/bin/sigmaos-apt-mark` — deliberately **not** the
upstream archive name — so it cannot collide with the corresponding
Debian package. `tests/build-deb.sh` verifies the package. Flags:
`--debug`, `--output=DIR`, `--version=VER` (default `0.1.0-1` from
`Cargo.toml`).

## Debian-track readiness

Ships as `sigmaos-apt-mark` in the `trixie-sigmaos` apt overlay — open
release gates (signed publish, HTTPS hosting, installed-system
verification) are tracked in `STATUS.md` "Debian-track readiness".

## What's next

- Declared next milestone: Integrate with SigmaOS package manager for auto/manual dependency tracking
- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS-pkgs-deb](https://github.com/AaryanSinghChauhan09/SigmaOS-pkgs-deb) — overlay publish pipeline
- [SigmaOS-apt](https://github.com/AaryanSinghChauhan09/SigmaOS-apt) — apt front-end
- [SigmaOS-dpkg](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg) — dpkg core

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-apt-mark)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)

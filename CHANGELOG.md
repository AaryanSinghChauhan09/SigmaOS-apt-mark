# Changelog

## Unreleased

### Added

- faithful port of apt 2.8.4 apt-mark(8): pkgcache.bin (cache v16)
  decoder with text fallback (dpkg status + apt lists), extended_states
  IO, name resolution (glob/regex/task), all commands incl.
  minimize-manual depcache traversal, StateChanges::Save
  dpkg --set-selections incl. --merge-avail and ExecWait diagnostics
- ship changelog.Debian.gz in .deb payload (2026-12-20, `5873f5e`)
- add .deb packaging for the SigmaOS Debian overlay (2026-12-20, `f9d2d8e`)
- real apt-mark CLI — auto/manual/hold marks (2026-12-04, `e1d8636`)

### Fixed

- DependencyData.NextData is the target package's dedup'd spec list,
  not OR-alternatives — dep decode now emits one Dep per Dependency
  record (was inflating minimize-manual traversal ~12x)
- hold/install/remove failure path now clears pending selections and
  emits `E: Sub-process dpkg --set-selections returned an error code`
  like upstream ExecWait; --merge-avail stderr discarded per
  ExecDpkg(DiscardOutput)
- help/version output matches reference (`apt 2.8.4`, unhold entry)


- strip ELF payload and repair changelog test (2026-12-20, `d9cd2a2`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `7d72124`)
- --help prints usage to stdout and exits 0 (2026-12-14, `f07e8b3`)

### Changed

- apt-mark: make hold orthogonal to auto/manual marks (2026-12-09, `7d14f3a`)
- Make Component::is_ready reflect actual initialisation state (2026-12-08, `53d164f`)
- Remove wiki staging files (docs live in GitHub Wiki) (2026-11-21, `4978ea8`)

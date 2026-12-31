# Debian Channel Switcher 27.6.0

GTK4/libadwaita application for inspecting and switching official Debian APT
sources between Testing and Sid, with signed Debian mirror discovery.

## Features

- Detects active official Debian sources in `sources.list`, `.list` and Deb822
  `.sources` files.
- Switches supported official archive suites between Testing and Sid.
- Detects the active official archive mirror before benchmarking candidates.
- Finds and benchmarks a curated set of Debian archive mirrors in parallel.
- Does not offer to apply a mirror when the best result is already configured; HTTP/HTTPS and trailing-slash variants of the same host/path are treated as the same mirror.
- Disables application when the current official archive source cannot be identified safely.
- Verifies each candidate's Testing and Unstable `InRelease` signatures with
  the Debian archive keyring before ranking it.
- Measures a bounded 1 MiB download sample; mirrors that ignore HTTP Range are
  rejected. Throughput determines ranking, with latency as a tie-breaker.
- Replaces only verified official archive URIs. Security and third-party
  repositories are preserved.
- Validates the complete proposed APT source configuration with
  `apt-get indextargets` before committing changes.
- Uses an operation lock, timestamped backups, atomic writes and rollback.
- English and Brazilian Portuguese interface; light/dark appearance follows
  the desktop preference.

## Safety

- Supports Debian only (`ID=debian`).
- Regional mirrors must provide valid Debian archive signatures and the
  expected Debian Release identity before they are treated as official.
- Third-party repositories and manually disabled source entries are kept
  unchanged.
- Unsupported suites and mixed official/third-party Deb822 stanzas are not
  rewritten automatically.
- Changes require explicit confirmation and Polkit authorization.
- Mirror discovery is read-only and does not require administrator privileges.
- The application does not run `apt update`, perform upgrades or downgrade
  installed packages automatically. Run `sudo apt update` after changing a
  mirror or channel, then review package changes before upgrading.

## Build on Debian

Install the build dependencies (`cargo`, `rustc`, `rustfmt`, `pkg-config`,
`libgtk-4-dev`, `libadwaita-1-dev`, `build-essential`, `dpkg-dev` and `curl`),
then run:

```bash
cargo fmt --all
bash scripts/build-deb.sh
```

The build script checks formatting, runs all Cargo targets' tests, builds both
binaries in release mode and validates the resulting Debian package. It asks
before installing missing build dependencies.

Cargo uses `~/.cache/debian-channel-switcher/cargo-target` as a shared build
cache by default. Set `CARGO_TARGET_DIR` to override it. `Cargo.lock` is included
so dependency versions are pinned for `--locked` builds.

The generated package is saved under:

```text
~/Downloads/debian-channel-switcher_27.6.0_<architecture>.deb
```

Install it with:

```bash
sudo apt install ~/Downloads/debian-channel-switcher_27.6.0_*.deb
```

## Runtime requirements

Debian APT, `curl`, `gpgv`, `debian-archive-keyring`, Polkit (`polkitd` and
`pkexec`), GTK4 and libadwaita runtime libraries.

# Debian Channel Switcher 26.3.5

## Release summary

This release closes the release-preparation work while keeping the application's purpose and channel-switching behavior unchanged: switching supported official Debian APT sources between Testing and Sid.

## Changes

- Synchronize the application version, Cargo package version, build script, README, and Debian changelog at 26.3.5.
- Split the release-preparation work across 26.3.4 and 26.3.5: first-time Cargo.lock generation is handled before locked build steps, and the final release metadata is synchronized here.
- `cargo test --locked --bin dcs-backend` and `cargo build --release --locked` remain the validation path after the lockfile exists.
- No new application features or channel-switching behavior were introduced.

## Testing status

The application has previously been opened and exercised manually in a Debian virtual machine during the 26.3.0/26.3.2 development cycle. Those checks count as manual VM smoke testing, but they are not a substitute for the Rust backend test suite or a fresh package build.

The current source archive was prepared in an environment without Cargo. Therefore, this archive has not itself been validated by running Rust tests, compiling the binaries, or generating the `.deb`.

## Build

On Debian Testing or Sid with the required development packages installed:

```bash
bash scripts/build-deb.sh
```

If `Cargo.lock` is absent, the script generates it once before running tests and compiling with `--locked`. Keep the generated `Cargo.lock` in the source tree and commit/include it in the GitHub release source archive to pin dependency resolution for subsequent builds.

The script runs:

```bash
cargo test --locked --bin dcs-backend
cargo build --release --locked
```

The resulting package is written to `~/Downloads/debian-channel-switcher_26.3.5_<architecture>.deb`.

# Debian Channel Switcher 27.4.1

## Fix

The 27.4.0 source archive contained Rust files that were not formatted, while
the package generator required `cargo fmt --all -- --check` to pass. A clean
extraction therefore stopped before tests, compilation, or `.deb` generation.

This release ships `src/backend.rs` and `src/main.rs` in rustfmt's formatted
layout. The strict formatting check remains enabled in the standalone build
script and Debian packaging rules.

## Scope

This is a source-packaging and release-quality fix only. No application logic,
APT source rewriting, channel detection, or GTK interaction behavior changed.

## Validation

The formatting changes were reconstructed from the complete rustfmt diff
produced by the Debian Testing VM. The source archive has not yet been rebuilt
inside a Debian VM in this environment; run `bash scripts/build-deb.sh` from a
fresh extraction to confirm formatting, all-target tests, release compilation,
and `.deb` generation on the target system.

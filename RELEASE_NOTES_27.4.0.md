# Debian Channel Switcher 27.4.0

## Release sequence

The version after 27.3.9 is 27.4.0. Changes developed after 27.3.9 are consolidated in this release.

## Changes

- Fix GTK asynchronous callback ownership and preserve the backend `status` subcommand.
- Accept the signed Debian security archive Release identity (`Origin: Debian`, `Label: Debian-Security`) only for security archive URIs.
- Consolidate equivalent active official Deb822 stanzas after suite mapping, preventing duplicate Sid targets when Testing main and updates sources collapse to the same Sid archive.
- Preserve reversible updates-pocket state and merge administrator comments while leaving manually disabled and third-party sources untouched.
- Capture the verified Testing codename once per switch and pass it into Deb822, `.list` and legacy migration helpers.
- Restrict Deb822 deduplication to sources already verified as official for the current transaction; avoid repeating metadata/cache checks during identity calculation.
- Normalize set-valued Deb822 fields for stable semantic identity and add regression tests for duplicate Sid stanzas and idempotent rewrites.
- Respect locale precedence (`LC_ALL`, then `LC_MESSAGES`, then `LANG`).
- Align standalone and Debian package builds: run `cargo fmt --all -- --check` and `cargo test --locked --all-targets` before release compilation.

## Validation status

This source package has not been compiled in the packaging environment used to prepare the archive. Run the formatter check, all-target tests, release build and `.deb` packaging on Debian before publishing. A source ZIP is not evidence of a successful build or a generated binary package.

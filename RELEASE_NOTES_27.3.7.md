# Debian Channel Switcher 27.3.7

## Security and mirror detection
- Verify regional mirror `InRelease` signatures using `gpgv` and only the dedicated Debian archive keyring; use valid `gpgv` options.
- Require Debian archive identity fields after signature verification.
- Verify every active official source's exact URI + suite `InRelease` before any privileged source-file write, including canonical Debian endpoints.
- Keep canonical Debian archive host/path pairs as explicit URI trust anchors, but never bypass signature verification before a write.
- Match Testing metadata to the same configured URI and suite, preventing cross-mirror stale-cache classification.

## Source rewriting and migration
- Preserve `*-updates` suite semantics in one-line `.list` sources.
- Validate legacy suite names before conversion to Deb822.
- Compare URI sets, suites, source types, components, and APT acquisition/security options (including Include, Exclude, Snapshot, InRelease-Path and Check-Date) before reusing an existing Deb822 stanza.
- Preserve user-disabled source stanzas; create a separate active stanza instead of re-enabling an administrator-disabled entry.
- Preserve valid stanza separation when appending to an existing `.sources` file.

## Interface and packaging
- Run the privileged switch operation asynchronously to keep the GTK interface responsive.
- Declare `gpgv` and `debian-archive-keyring` as runtime dependencies.
- Keep package, GUI, Cargo, and build-script versions synchronized at 27.3.7.

The release still requires a successful Rust test run, release build, and package validation on Debian before publication.

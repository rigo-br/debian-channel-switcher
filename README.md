# Debian Channel Switcher 27.4.3

GTK4/libadwaita utility to inspect and switch Debian between Testing and Sid.

## Interface
- English and Brazilian Portuguese (`pt_BR`), selected from the desktop locale.
- Light/dark appearance follows libadwaita and the desktop preference.
- Native header bar with the application title, responsive scrollable layout, and a prominent current-channel status card.
- Footer credit: “Made by Rigo” / “Feito por Rigo”.
- Larger default window height to reduce unnecessary scrolling on typical displays.
- Clear confirmation before repository changes and visible operation errors.

## Safety
- Supports Debian only (`ID=debian`).
- Detects enabled official Debian sources in `/etc/apt/sources.list`, `*.list` and Deb822 `*.sources`.
- Recognizes exact canonical Debian archive endpoints through an explicit host/path allowlist. Regional and other non-canonical mirrors are accepted only when their cached `InRelease` verifies against `/usr/share/keyrings/debian-archive-keyring.gpg` and declares `Origin: Debian` with a URI-appropriate label: `Debian` for the primary archive or `Debian-Security` for the security archive. Every channel-change transaction performs this additional local signature check for non-canonical mirrors before writing any file; canonical Debian endpoints remain subject to APT signature verification during normal repository updates.
- Ignores cached Release metadata for unrelated codenames; a codename is accepted as Testing only when matching installed-codename metadata explicitly reports `Suite: testing`.
- Disables unusable `deb cdrom:` / `deb-src cdrom:` entries in `.list` files and `cdrom://` stanzas in Deb822 `.sources`, preserving their original definitions and including changed files in the backup.
- Preserves third-party repositories.
- Backs up modified source files under `/var/backups/debian-channel-switcher/<timestamp>/`.
- Refuses to modify a Deb822 stanza that combines Testing/Sid with unrelated suites.
- Uses the rolling `testing` alias. Testing security sources are mapped to `testing-security`; Sid security sources are disabled because Sid has no separate security suite.
- Does not run `apt update`, `apt full-upgrade`, or downgrade packages automatically.
- Does not disable APT signature verification.
- Switching back from Sid to Testing changes repository configuration only; it does not downgrade installed packages.

## Build on Debian

Format the Rust sources after editing, then build the package:

```bash
cargo fmt --all
bash scripts/build-deb.sh
```

The build script checks formatting with `cargo fmt --all -- --check` and refuses to package the application if formatting, tests, or compilation fail.

The final `.deb` is always written to the literal `$HOME/Downloads` directory. Cargo uses a shared cache at `~/.cache/debian-channel-switcher/cargo-target` by default, so dependencies are reused across extracted releases. Override it with `CARGO_TARGET_DIR` if needed.

For reproducible releases, generate `Cargo.lock` with `cargo generate-lockfile`,
review it, and commit it to the Git repository. If the file is absent, the build
scripts generate it once before testing; subsequent test and compilation commands
use `--locked`. Keep the generated file with the source tree and include it in the
published GitHub source archive whenever possible.

The script:
- Generates `Cargo.lock` only when it is absent, then uses `--locked` for tests and compilation.
- Runs regression tests for all Cargo targets, including the GTK frontend, before compiling the release binaries.
- Checks build dependencies and asks before installing missing packages.
- Builds for the host architecture instead of assuming amd64.
- Declares GTK4, libadwaita, `gpgv`, and `debian-archive-keyring` as runtime dependencies; GTK and libadwaita packages provide their transitive libraries.
- Validates the resulting package before moving it into the user's Downloads folder.

Output:

```text
~/Downloads/debian-channel-switcher_27.4.3_<architecture>.deb
```

Install:

```bash
sudo apt install ~/Downloads/debian-channel-switcher_27.4.3_*.deb
```

After switching channels, run `sudo apt update` manually and review proposed package changes before upgrading.

## Development note

Runtime authorization requires `polkitd` and `pkexec` (the package declares both explicitly). The Rust application and backend require GTK4/libadwaita development libraries and Cargo dependencies. The build script compiles locally; it does not claim a successful build until Cargo finishes and `dpkg-deb` validates the package.


## 26.2.3 startup fix

The header bar is placed inside the application content. `AdwApplicationWindow`
does not support `gtk_window_set_titlebar()`, which caused GTK to abort at startup.
Mesa/Zink warnings from virtualized graphics are separate from that fatal GTK error.


## 26.2.3 safety review

- Stable release codenames are never assumed to mean Testing. Only explicit `testing` aliases are detected automatically.
- Switching is blocked when active official Debian sources use unsupported suites, when a Deb822 stanza combines official and third-party URIs, or when a source file is a symbolic link.
- The interface enables only the action opposite to the detected channel; mixed configurations allow choosing a destination to align supported official sources, while unknown and unsupported configurations remain blocked.
- The generated source file adds binary (`deb`) entries only; source-package (`deb-src`) entries are not enabled implicitly.


## 26.2.3 interface and build improvements

- Add a visible native header bar with the application title.
- Increase the default window height and let the content area expand.
- Keep vertical scrolling available for short displays and narrow windows.
- Add the “Feito por Rigo” / “Made by Rigo” footer credit.
- Reuse a shared Cargo target directory to avoid recompiling unchanged dependencies for each release.


## 26.2.3 build fix

The build script now reads the GUI and backend binaries from the configured
`CARGO_TARGET_DIR`, including the shared cache directory. On interactive
terminal launches, build failures remain visible instead of closing immediately.


## 26.2.3 detection and APT cleanup

- Stop treating any cached Testing InRelease as proof that the installed codename is Testing.
- Require the cached signed metadata codename to match `VERSION_CODENAME` and `Suite: testing`.
- During a confirmed switch, comment out stale CD-ROM installation sources while preserving their original lines and backing up the source file.
- Add backend regression tests for CD-ROM handling.


## 26.2.3 in-place source editing

- Reads and edits both classic `.list` entries and Deb822 `.sources` stanzas.
- Changes the active suite in the existing source instead of disabling it and creating a replacement `.list`.
- Preserves Deb822 fields such as `Types`, `URIs`, `Components`, `Signed-By`, `Architectures`, and other source options.
- Preserves one-line options (including `signed-by`) and components when replacing the suite token.
- Keeps CD-ROM source lines commented and backed up during a confirmed channel switch.
- Creates timestamped backups before writing; if a write fails, previously written files are restored where possible.

The backend has regression tests for Deb822 field preservation, CRLF input, one-line options, CD-ROM handling, and security source handling. A successful Rust build and runtime test must still be confirmed on Debian.


## 26.2.4 reliability fixes

- Disable active Deb822 `cdrom://` stanzas without deleting their original fields.
- Avoid repeatedly rewriting already-disabled Deb822 CD-ROM stanzas.
- Sync the containing directory after atomic source-file replacement for stronger crash durability.
- Use exclusive creation for temporary files to avoid overwriting a colliding temporary path.
- Align the mixed-channel explanation with the recovery actions actually enabled by the interface.
- Add regression tests for Deb822 CD-ROM source handling.


## 26.2.5 reliability and detection fixes

- Match cached Testing Release metadata only to an exact suite that remains configured in an enabled official Debian source.
- Prevent stale cached Testing metadata from classifying an unrelated active Sid suite as Testing.
- Preserve Testing updates pockets when rewriting Deb822 multi-suite sources; map the updates pocket to the main Sid archive when switching to Sid.
- Deduplicate suites after channel mapping.
- Serialize source changes with a kernel-managed lock so concurrent application instances cannot race.
- Report rollback failures explicitly and identify the transaction backup directory.
- Add regression tests for active-suite metadata matching and multi-suite rewrites.


## 26.2.6 CD-ROM compatibility

- Recognize both `cdrom:` and `cdrom://` APT URI schemes.
- Detect one-line CD-ROM entries even when options such as `[arch=amd64]` appear before the URI.
- Preserve the original CD-ROM source definition while disabling it during a confirmed channel switch.
- Add regression tests for both legacy and option-bearing CD-ROM source forms.


## 26.2.7 third-party source safety

- Unrelated third-party source files that are symlinks no longer block channel changes.
- Symlinked files containing official Debian sources remain protected and must be resolved manually before switching.
- Regression tests cover third-party, official, and DCS-managed disabled security symlink targets.


## 26.2.8 source formatting preservation

- Preserve CRLF line endings in modified classic `.list` files.
- Preserve files that intentionally have no final newline.
- Add regression tests for both formatting cases.


## 26.3.0 legacy source migration

* Migrate the application's own managed `debian-channel-switcher.list` entries into the canonical Deb822 `debian-channel-switcher.sources` file.
* Enable an existing disabled DCS-managed Deb822 archive stanza and preserve its fields, including `Signed-By` and `Components`.
* Convert legacy one-line entries when no canonical Deb822 entry exists; preserve recognized source options and refuse unknown options rather than silently dropping them.
* Comment migrated official lines in the legacy `.list` file while preserving third-party entries and unrelated comments.
* Write/activate the canonical `.sources` file before disabling the legacy `.list` entries; back up existing files and roll back earlier writes if a later write fails.
* Add regression tests for existing Deb822 migration, fresh conversion, option preservation, refusal of unknown options, and security-only source handling.
* Refuse a switch that would leave no active Debian archive source; security repositories alone do not define the primary channel.
* Run backend regression tests automatically before building the release `.deb`.

## 26.3.1 security-source recognition

- Recognize the official `deb.debian.org/debian-security` mirror as a Debian security source, including HTTP/HTTPS and an optional trailing slash.
- Use the same security URI classifier across `.list`, Deb822 `.sources`, migration, channel detection, disabling, and restoration paths.
- Add regression coverage for the modern security mirror in both source formats.
- Correct the version displayed by the GTK interface.

## 26.3.2 release metadata

- Correct the Debian changelog structure and restore the missing 26.3.0 version heading.
- Update the README title and package installation examples to the current release.

## 26.3.3 release preparation

- Synchronize the application, Cargo package, build script, README, and Debian package metadata at 26.3.3.
- Introduce locked test and compilation commands and document the Cargo.lock release requirement.
- Run backend regression tests and compile with Cargo's `--locked` mode in both the helper build script and Debian packaging rules.
- No application features or channel-switching behavior were changed in this release-preparation update.

## 26.3.4 build preparation

- Add a one-time Cargo.lock bootstrap when the source tree does not yet contain the lockfile.
- Keep tests and release compilation in `--locked` mode after lockfile generation.
- Record the existing manual virtual-machine smoke testing separately from automated Rust tests.

## 26.3.5 release packaging

- Synchronize the application, Cargo package, build script, README, and Debian package metadata at 26.3.5.
- Keep the Testing/Sid feature set unchanged.
- Keep Cargo.lock generation explicit and one-time; retain and publish the generated lockfile for reproducible subsequent builds.


## 26.3.6 regional mirror detection

- Detect Debian archive mirrors from the cached APT `InRelease` metadata instead of relying only on `deb.debian.org` and `ftp.debian.org` hostnames.
- Match the metadata file generated for the exact configured URI and suite before identifying the active Testing codename.
- Require `Origin: Debian` and `Label: Debian` before treating an unlisted mirror as a managed Debian archive source.
- Add regression tests for regional mirror URI mapping and Release metadata parsing.

APT remains responsible for validating repository signatures when it downloads metadata. Run `sudo apt update` before using channel detection so the cache reflects the currently configured sources.


## 27.3.7 security and migration fixes

- Verify regional mirror `InRelease` signatures against the Debian archive keyring with `gpgv`; do not accept `Origin` and `Label` alone. The explicit Debian keyring is the only keyring used for this check.
- Validate the exact configured URI + suite pair before switching, so stale metadata from another suite or mirror cannot satisfy the preflight.
- Match each cached Testing Release to the exact source URI and suite; keep third-party repositories out of the candidate set.
- Preserve the `*-updates` pocket when rewriting one-line `.list` sources, and map it to the main Sid suite when switching to Sid.
- Validate the previous suite before migrating a managed legacy `.list` entry; refuse unknown or stable suites rather than silently changing release tracks.
- Require exact URI and suite identity, matching acquisition/security options, and compatible component/type coverage before reusing a Deb822 stanza.
- Preserve user-disabled Deb822 sources during migration and append migrated stanzas with valid Deb822 separation.
- Run privileged channel changes asynchronously and add regression coverage for signature validation, migration identity and disabled-source preservation.

## 27.3.8 responsiveness and URI detection fixes

- Run backend status checks asynchronously, including startup and manual refresh.
- Restrict canonical Debian endpoint detection to HTTP/HTTPS and plain authorities.
- Match APT URI-to-filename rules for ports, credentials, IPv6 and reserved path characters, respecting `.list` and Deb822 decoding differences.
- Reject unsupported URI schemes and ambiguous query/fragment source URIs.

## 27.3.9 GUI status invocation fix

- Restore the required `status` subcommand when the GTK frontend launches `dcs-backend` asynchronously.
- Centralize status argv construction and add a regression test for the executable/subcommand pair.
- Run regression tests for all Cargo targets during package builds.

## 27.4.0 source migration, deduplication and release validation

- Fix GTK asynchronous callback ownership by cloning widgets before nested `move` callbacks.
- Accept the official signed Debian security Release identity (`Origin: Debian`, `Label: Debian-Security`) only for security archive URIs.
- Consolidate equivalent active official Deb822 sources after mapping suites, preventing separate Testing main and updates stanzas from becoming duplicate Sid sources.
- Preserve Testing updates-pocket semantics with reversible markers, merge administrator comments and leave manually disabled or third-party sources untouched.
- Capture the verified Testing codename once per switch and pass it explicitly to Deb822, one-line and legacy migration helpers, keeping the tests independent of the machine's current APT channel.
- Restrict deduplication to sources already verified as official in the current transaction, and normalize set-valued Deb822 fields when comparing identities.
- Respect `LC_ALL`, `LC_MESSAGES` and `LANG` precedence when selecting the interface language.
- Run `cargo fmt --check` and `cargo test --locked --all-targets` in both the standalone build script and Debian packaging rules.


## 27.4.1 source formatting release

- Ship `src/backend.rs` and `src/main.rs` formatted with rustfmt. This fixes the
  clean-source build failure where `cargo fmt --all -- --check` stopped the
  package generator before tests or compilation.
- Keep the strict formatting check in both build paths.
- No runtime behavior or APT source migration logic changed in this release.


## 27.4.2 GTK channel action button contrast

- Remove the `suggested-action` style from the custom channel card buttons. In light themes, combining that style with the `card` class caused the enabled button's icon and label (for example, “Usar Sid” while Testing is active) to become invisible.
- Keep the existing state logic: only the valid target channel is enabled, and both targets remain available for a recoverable mixed configuration.


## 27.4.3 canonical Debian security source validation

- Skip the redundant application-level cached `InRelease` signature check for exact canonical Debian archive endpoints already covered by the explicit host/path allowlist, including `security.debian.org/debian-security`.
- Continue requiring locally verified Debian signatures and URI-appropriate `Origin`/`Label` metadata for regional and other non-canonical mirrors.
- Keep APT signature verification enabled; this change does not bypass APT's own authentication when repository metadata is updated.

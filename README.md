# Debian Channel Switcher 26.3.5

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
- Ignores cached Release metadata for unrelated codenames; a codename is accepted as Testing only when matching installed-codename metadata explicitly reports `Suite: testing`.
- Disables unusable `deb cdrom:` / `deb-src cdrom:` entries in `.list` files and `cdrom://` stanzas in Deb822 `.sources`, preserving their original definitions and including changed files in the backup.
- Preserves third-party repositories.
- Backs up modified source files under `/var/backups/debian-channel-switcher/<timestamp>/`.
- Refuses to modify a Deb822 stanza that combines Testing/Sid with unrelated suites.
- Uses the rolling `testing` alias; Testing and Sid do not use a separate Debian Security repository.
- Does not run `apt update`, `apt full-upgrade`, or downgrade packages automatically.
- Does not disable APT signature verification.
- Switching back from Sid to Testing changes repository configuration only; it does not downgrade installed packages.

## Build on Debian

```bash
bash scripts/build-deb.sh
```

The final `.deb` is always written to the literal `$HOME/Downloads` directory. Cargo uses a shared cache at `~/.cache/debian-channel-switcher/cargo-target` by default, so dependencies are reused across extracted releases. Override it with `CARGO_TARGET_DIR` if needed.

For reproducible releases, generate `Cargo.lock` with `cargo generate-lockfile`,
review it, and commit it to the Git repository. If the file is absent, the build
scripts generate it once before testing; subsequent test and compilation commands
use `--locked`. Keep the generated file with the source tree and include it in the
published GitHub source archive whenever possible.

The script:
- Generates `Cargo.lock` only when it is absent, then uses `--locked` for tests and compilation.
- Runs backend regression tests before compiling the release binaries.
- Checks build dependencies and asks before installing missing packages.
- Builds for the host architecture instead of assuming amd64.
- Declares the direct GTK4 and libadwaita runtime packages; their Debian dependencies provide the transitive libraries.
- Validates the resulting package before moving it into the user's Downloads folder.

Output:

```text
~/Downloads/debian-channel-switcher_26.3.5_<architecture>.deb
```

Install:

```bash
sudo apt install ~/Downloads/debian-channel-switcher_26.3.5_*.deb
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

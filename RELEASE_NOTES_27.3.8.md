# Debian Channel Switcher 27.3.8

## Responsiveness
- Run the backend `status` command through `Gio::Subprocess` asynchronously during startup, refresh, and after channel changes.
- Keep the GTK main loop responsive while the backend verifies signed mirror metadata and inspects APT sources.
- Disable channel actions while a status request is pending and restore controls when it completes.

## URI and cache handling
- Restrict archive URI parsing to HTTP and HTTPS; unsupported schemes and query/fragment URIs are conservatively rejected.
- Restrict canonical Debian endpoint classification to plain canonical authorities without user information or custom ports.
- Align cached APT list filename mapping with APT's `URItoFileName` rules: remove user information, retain port separators, quote reserved filename characters, and replace path separators. Preserve the parser difference: legacy `.list` percent-decodes URI tokens before URI parsing, while Deb822 `.sources` does not.
- Add regression coverage for regional mirrors, ports, credentials, IPv6 literals, source-format-specific percent decoding, escaped path characters, and unsupported URI forms.

## Validation status
- Source-level checks and archive integrity were reviewed for this source package.
- A complete `cargo fmt`, Rust test run, GTK build, and `.deb` package build still need to run on a Debian build host with Rust tooling and GTK/libadwaita development packages installed.

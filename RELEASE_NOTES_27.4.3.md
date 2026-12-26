# Debian Channel Switcher 27.4.3

## Canonical Debian security source validation

The canonical `security.debian.org/debian-security` endpoint is already
recognized by the application's exact Debian host/path allowlist. Requiring a
second application-level lookup and signature verification of its cached
`InRelease` could block channel changes even though the endpoint is the
canonical Debian security archive.

The application now relies on that explicit allowlist for canonical Debian
endpoints. Regional and other non-canonical mirrors still require a locally
cached `InRelease` that verifies against the Debian archive keyring and has the
expected signed `Origin` and URI-specific `Label`.

APT signature verification is not disabled or bypassed by this change. APT
continues to authenticate repository metadata during normal `apt update`
operations.

## Validation status

Regression tests were added for canonical endpoints and regional mirrors.
This editing environment does not provide Cargo, rustc or rustfmt; a complete
Rust test run, release build and Debian package generation have not been
performed here. Verify those on a Debian build host before distributing this
source archive.

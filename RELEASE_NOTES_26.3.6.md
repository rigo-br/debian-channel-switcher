# Debian Channel Switcher 26.3.6

- Detect Debian archive mirrors using cached APT `InRelease` metadata instead of relying only on a fixed hostname allowlist.
- Match Testing metadata against the exact configured mirror URI and suite.
- Require `Origin: Debian` and `Label: Debian` metadata before treating an unlisted mirror as a managed Debian archive source.
- Add regression tests for regional mirror URI mapping and Release metadata parsing.

APT is responsible for validating repository signatures when metadata is downloaded. Refresh package metadata with `sudo apt update` before relying on channel detection.

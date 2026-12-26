# Debian Channel Switcher 27.3.9

## Bug fix

- Fixed the GTK frontend status subprocess invocation. The asynchronous status query now passes the required `status` subcommand to `dcs-backend`; without it, the backend printed usage information and the UI reported that the backend was unavailable.

## Regression protection

- Centralized construction of the backend status argv.
- Added a unit test that asserts the executable path and `status` argument are both present.
- Updated the Debian build script to run `cargo test --locked --all-targets`, including frontend tests, before compiling the release binaries.

## Validation status

The source change and release metadata are prepared. A complete Rust test run, `cargo fmt --check`, release build, and `.deb` generation must still be executed on a Debian build host with Rust and the GTK4/libadwaita development packages installed.

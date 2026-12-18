# Changelog

## Unreleased

* Committed-file identity capture verifies Git and content hashes in one streamed read and uses no temporary file. The hash implementation uses ARM SHA instructions when available.

* Build info identifies the Rust target and source revision for CI and packaged Cargo builds. Qualification installs the extracted crate offline and exercises its installed binary.

* Linux and macOS integrations can submit a complete response to a live v0.9.1 OpenClaw exchange with `autoreview --native-submit`. Run, pass and prompt identity are verified before publication.
* The development executable supports streaming capture of a single committed regular file and a content-addressed version probe. CI exercises development Cargo, npm and archive packaging on six native runners and Homebrew installation on the two macOS runners.

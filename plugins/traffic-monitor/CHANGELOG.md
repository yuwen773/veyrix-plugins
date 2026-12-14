# Changelog

## 1.0.0 - 2026-12-14

- Extracted the plugin frontend, Rust Core, Worker and Collector from the
  Veyrix host repository.
- Added a standalone Cargo and npm workspace with locked dependencies.
- Added source metadata, manifest schema, repository verification and Windows
  CI.
- Unified the release version through `plugin.json` and `package.json`.
- Fixed Worker-only package assembly so it no longer requires a Collector.
- Removed the host-specific cache path from migration tests.

This version is a source-split validation baseline. It is not a production
release, and the validation packages use a local test signing key.

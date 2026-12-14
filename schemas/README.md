# Schemas

The JSON Schema files below cover v1. The local v2 preview is checked by the Rust package and catalog verifiers and tools/catalog-common.ps1. V2 adds signed knownApps to the launcher manifest and release. V1 traffic releases retain their existing shape in a v2 catalog.

`manifest-v1.schema.json` describes the signed `manifest.json` embedded in a
Veyrix `.vxp` package.

`catalog-v1.schema.json` describes the detached signed catalog payload. The
PowerShell verifier adds semantic checks that JSON Schema cannot express,
including ordered host and protocol ranges, safe HTTPS package URLs, duplicate
plugin/release detection, catalog channel, lifetime and detached payload
consistency.

`tools/test-host-catalog-conformance.ps1` checks catalog generation and
manifest metadata against the host catalog implementation. The committed
fixture lives under `tools/host-conformance/`.

# Veyrix Official Plugins

This repository is the independent source and release home for Veyrix official
plugins.

The planned public remote is `yuwen773/veyrix-plugins`. This local repository
does not configure a remote or publish artifacts.

## Repository layout

```text
catalog/                  signed stable and beta market catalogs
plugins/traffic-monitor/ first official plugin
plugins/remote-dev-launcher/ supervised and foreground profiles, signed manifest v2
schemas/                  public manifest and catalog schemas
tools/                    verification and release tooling
```

## Boundaries

This repository owns plugin product code, package assembly, signing input and
market catalogs. The Veyrix host repository owns the generic plugin platform,
package verifier, WebView host, IPC transport and public SDK contracts.

Plugin builds must not read from a local Veyrix checkout. Build-time contract
dependencies are pinned to release versions or immutable source revisions.
Until those releases exist, `plugins/traffic-monitor/rust/vendor/` records the
migration snapshot used by the first standalone build.
`SDK_COMPATIBILITY.json` binds that snapshot to SDK `0.1.0` and wire protocol
`1`, while `SOURCE.sha256` records each vendored file.

## Current state

The repository is being bootstrapped from the host worktree on 2026-12-14.
It is not yet a production release source. Production keys, signed catalogs,
GitHub Releases and hosted cross-repository acceptance remain pending.

The traffic monitor local release dry-run has exercised the complete development chain with an
ephemeral P-256 key: frontend and Rust checks, Worker/Collector release builds,
package-content reproduction, final `.vxp` assembly, detached catalog signing,
verification against the fixed host verifier, tamper rejection and provenance.
The temporary private key is deleted and no artifact from this run is a
production release.

## Catalog tools

The market uses detached payload and signature files. Existing commands default
to v1. For the local two-plugin preview use generate-catalog.ps1 with
-CatalogSchemaVersion 2 and a separate output directory. Pass the matching
-PluginMetadataPath for each package. Both packages must use the same test key.
Never replace catalog/stable with v2. Only the enabled supervised launcher runs
schedules and registers a login entry. The foreground profile does neither.

```powershell
./tools/generate-catalog.ps1 `
  -PackagePath ./traffic-monitor-1.0.0-windows-x64.vxp `
  -Name '流量监控' `
  -Summary '查看应用流量和历史异常' `
  -Description '由 Veyrix 官方维护的流量监控插件。' `
  -Sequence 1

./tools/sign-catalog.ps1 `
  -CatalogPath ./catalog/stable/catalog.json `
  -SigningKey <external-private-key.pem> `
  -KeyId <key-id> `
  -OutputDirectory ./catalog/stable

./tools/verify-catalog.ps1 `
  -CatalogPath ./catalog/stable/catalog.json `
  -SignaturePath ./catalog/stable/catalog.sig `
  -ExpectedChannel stable `
  -PublicKeyCoordinatesHex <128-hex-characters> `
  -ExpectedKeyId <key-id>

./tools/refresh-catalog.ps1 `
  -CatalogPath ./catalog/stable/catalog.json `
  -SignaturePath ./catalog/stable/catalog.sig `
  -ExpectedChannel stable `
  -ExpectedKeyId <key-id> `
  -PublicKeyCoordinatesHex <128-hex-characters> `
  -SigningKey <external-private-key.pem>
```

`catalog.json` is the exact signed UTF-8 payload. `catalog.sig` is a compact
JSON envelope whose `payload` must decode to those exact bytes. The signing
domain is `veyrix-plugin/catalog/v1\0`.

Private keys are supplied by path from a release secret or hardware-backed
signing environment. They must never be copied into this repository.

`generate-catalog.ps1` performs structural metadata checks so it can be tested
without the host checkout. A package is not release-eligible until the same
artifact passes `test-host-catalog-conformance.ps1`, which opens it with the
host `VerifiedPackage` implementation and validates its signature and every
declared file.

Run the complete local tooling check with:

```powershell
./tools/test-catalog-tools.ps1
./tools/test-catalog-refresh.ps1
```

When the host checkout is available, build a real fixture `.vxp`, verify it
with the host's package verifier, verify the detached catalog, and confirm that
both catalog-payload tampering and package-content tampering are rejected:

```powershell
./tools/test-host-catalog-conformance.ps1 `
  -HostWorkspace <path-to-veyrix-host-checkout>
```

The repository fixture and runner under `tools/host-conformance/` are copied to
a temporary build directory. The test creates an ephemeral P-256 key, builds
and signs a real fixture package, creates a candidate catalog and signature,
calls the host's `VerifiedPackage::verify` and
`VerifiedCatalog::open_detached`, and validates the package manifest metadata
against the host catalog. It never modifies the host checkout and does not
print the private-key path or public-key coordinates.

`tools/verify-repository.ps1` runs the standalone catalog tooling and refresh
suites. When `VEYRIX_HOST_WORKSPACE` is set, it also runs the host
package/catalog conformance test and compares the vendored IPC/protocol files
with that checkout.
Without a host checkout it still validates the vendored file set against
`rust/vendor/SOURCE.sha256`, checks the SDK and protocol baseline, and exercises
negative cases for crate-version drift, protocol drift, file tampering, missing
files, extra files and non-exact Cargo dependency versions. Once this repository
is hosted, the GitHub Actions workflow will invoke the standalone catalog and
refresh suites and, after building both binaries, run the deterministic
package-content check against an ephemeral test key.

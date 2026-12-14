# Vendored Veyrix plugin contracts

The directories in this folder are a temporary standalone-build snapshot.

| Crate | Version |
| --- | --- |
| `veyrix-plugin-protocol` | `0.1.0` |
| `veyrix-plugin-ipc` | `0.1.0` |

Migration source facts:

| Property | Value |
| --- | --- |
| Host repository | `yuwen773/veyrix` |
| Base commit | `001b059f6b63a0a016f777b6c8345d89701b981f` |
| Extraction date | `2026-12-14` |
| Protocol version | `1` |

The host worktree contained these crates as untracked files at extraction
time. The source commit above identifies the worktree base. The exact vendored
files are recorded in `SOURCE.sha256`; `tools/verify-vendor-snapshot.ps1`
rejects missing, extra or modified contract files and can compare them against
an explicit host checkout during integration work.

`SDK_COMPATIBILITY.json` binds the temporary vendored distribution to SDK
version `0.1.0` and wire protocol `1`. Repository verification cross-checks
that baseline with both crate manifests and the protocol source. Dependencies
use exact SDK version requirements, so a copied crate with a different package
version fails Cargo resolution and repository verification.

This snapshot is not the long-term contract source. Replace these path
dependencies with a pinned release of the Veyrix plugin SDK before publishing
a production plugin. Offline CI may use `cargo vendor` output, but it must
also identify the upstream version or immutable revision. Until that release
exists, `SOURCE.sha256` and `SDK_COMPATIBILITY.json` form the immutable local
snapshot identity used by repository verification.

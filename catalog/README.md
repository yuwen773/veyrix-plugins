# Market catalogs

The official market will publish signed static catalogs at:

```text
catalog/stable/catalog.json
catalog/stable/catalog.sig
catalog/beta/catalog.json
catalog/beta/catalog.sig
```

`catalog.json` is the exact payload covered by the catalog signature.
`catalog.sig` is a compact JSON envelope with `key_id`, standard-base64
`payload` and a 64-byte P-256 P1363 signature encoded as lowercase hex.
Verification must decode the envelope payload and compare it byte-for-byte with
`catalog.json`.

Catalog files are not populated yet. Production keys, Releases and trusted
checkpoints are still pending. Use `tools/generate-catalog.ps1` against a final
`.vxp`, then `tools/sign-catalog.ps1` with an external key. Release automation
must derive package size and SHA-256 from the uploaded GitHub Release asset,
increment the channel sequence, reject rollback and sign the final bytes.

The generator's package checks are structural. Before using its output for a
release, pass the exact package to `tools/test-host-catalog-conformance.ps1`
with a host checkout. That test invokes the host package verifier and rejects
manifest-signature or payload-file tampering.

For an existing channel, the generator reads the prior sequence and releases.
It retains historical releases by default, requires
`-ReplaceExistingVersion` to replace an existing version, and rejects equal or
lower explicit sequence numbers. Mutating a catalog that already has a
signature requires `-ReplaceSignedCatalog`. Generating a changed payload
quarantines the stale signature before writing the new catalog atomically and
removes the quarantine only after the write succeeds. Run
`sign-catalog.ps1` again before publishing. If `-OutputDirectory` is omitted,
the signer writes the detached pair beside the input `catalog.json`.

Use `tools/refresh-catalog.ps1` only to renew an already signed catalog without
changing package releases, URLs, permissions, availability or blocked versions.
The tool first verifies the existing pair, increments `sequence`, renews the
validity window and signs a staged pair. It changes only the three permitted
top-level integer tokens and preserves every other payload byte. The staged
pair is verified before publication, then written as a pair and verified again.
The tool holds an exclusive `.catalog-refresh.lock` file handle for the output
directory, so cooperating refreshes fail closed when their paths resolve to the
same lock file. It also compares the target pair with its pre-refresh snapshot
before writing. An existing output pair must verify under the requested channel
and key ID and its `catalog.json` must be byte-identical to the source payload.
An independent output directory is therefore either empty or an exact copy of
the source pair. This prevents a source `sequence` from replacing unrelated or
newer target content. If verification fails after the pair is published, both
previous files are restored and the restored pair is verified before reporting
rollback success.

```powershell
./tools/refresh-catalog.ps1 `
  -CatalogPath ./catalog/stable/catalog.json `
  -SignaturePath ./catalog/stable/catalog.sig `
  -ExpectedChannel stable `
  -ExpectedKeyId <key-id> `
  -PublicKeyCoordinatesHex <128-hex-characters> `
  -SigningKey <external-private-key.pem>
```

`tools/test-catalog-refresh.ps1` covers sequence advancement, formatted and
compact JSON byte preservation, in-place refresh, corrupt input, wrong channel
and trust material, invalid lifetime, signature rotation, concurrent refresh,
pre-publication change detection, post-publication rollback and post-publication
failure into an empty target. A fault-injection case also proves that a failure
of the tool's post-restore verification is surfaced as a rollback failure. It
rejects an existing target with a higher sequence, different payload, different
channel or different key ID without changing either target file. This is
normal-error rollback, not a replacement for an immutable directory or a
single-commit publication model. The snapshot comparison detects a change
completed before the pre-write check, but it is not a filesystem
compare-and-swap against an uncooperative writer racing between that check and
the final rename.

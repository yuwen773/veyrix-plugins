[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$CatalogPath,

    [Parameter(Mandatory)]
    [string]$SigningKey,

    [Parameter(Mandatory)]
    [ValidatePattern('^[a-z0-9._-]*[a-z0-9]$')]
    [ValidateLength(1, 100)]
    [string]$KeyId,

    [string]$OutputDirectory = ''
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$catalogPath = (Resolve-Path -LiteralPath $CatalogPath).Path
$catalogBytes = [IO.File]::ReadAllBytes($catalogPath)
if ($catalogBytes.Length -eq 0 -or $catalogBytes.Length -gt 256KB) {
    throw 'Catalog payload is empty or exceeds 256 KiB.'
}
$catalog = ConvertFrom-StrictJsonBytes -Bytes $catalogBytes
$channel = [string]$catalog.channel
if ($channel -cnotin @('stable', 'beta')) {
    throw 'Catalog channel must be stable or beta.'
}
$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
Assert-CatalogDocument -Catalog $catalog -ExpectedChannel $channel -NowUnixSeconds $now
if ([string]$catalog.publisher.keyId -cne $KeyId) {
    throw 'Signing key ID does not match catalog publisher.keyId.'
}

try {
    $keyPath = (Resolve-Path -LiteralPath $SigningKey).Path
    $keyPem = Get-Content -LiteralPath $keyPath -Raw
}
catch {
    throw 'Catalog signing key could not be read.'
}
$payloadBase64 = [Convert]::ToBase64String($catalogBytes)
$domain = [Text.Encoding]::UTF8.GetBytes("veyrix-plugin/catalog/v1`0")
$keyBytes = [Text.Encoding]::UTF8.GetBytes($KeyId)
$base64Bytes = [Text.Encoding]::UTF8.GetBytes($payloadBase64)
$signed = [byte[]]::new($domain.Length + $keyBytes.Length + 1 + $base64Bytes.Length)
[Buffer]::BlockCopy($domain, 0, $signed, 0, $domain.Length)
[Buffer]::BlockCopy($keyBytes, 0, $signed, $domain.Length, $keyBytes.Length)
$signed[$domain.Length + $keyBytes.Length] = 0
[Buffer]::BlockCopy(
    $base64Bytes,
    0,
    $signed,
    $domain.Length + $keyBytes.Length + 1,
    $base64Bytes.Length
)

$ecdsa = [Security.Cryptography.ECDsa]::Create()
try {
    try {
        $ecdsa.ImportFromPem($keyPem)
        $isP256 = $ecdsa.KeySize -eq 256 -and
            $ecdsa.ExportParameters($false).Curve.Oid.Value -eq '1.2.840.10045.3.1.7'
    }
    catch {
        throw 'Catalog signing key must be a P-256 ECDSA private key.'
    }
    if (-not $isP256) {
        throw 'Catalog signing key must be a P-256 ECDSA key.'
    }
    $digest = [Security.Cryptography.SHA256]::HashData($signed)
    $signature = $ecdsa.SignHash(
        $digest,
        [Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation
    )
}
finally {
    $ecdsa.Dispose()
}
if ($signature.Length -ne 64) {
    throw 'ECDSA signature did not produce the required 64-byte P1363 form.'
}

$envelope = [ordered]@{
    key_id = $KeyId
    payload = $payloadBase64
    signature = [Convert]::ToHexString($signature).ToLowerInvariant()
}
$envelopeBytes = [Text.UTF8Encoding]::new($false).GetBytes(
    ($envelope | ConvertTo-Json -Compress)
)
if (-not $OutputDirectory) {
    $outputDirectory = Split-Path -Parent $catalogPath
}
else {
    $outputDirectory = [IO.Path]::GetFullPath(
        $OutputDirectory,
        (Split-Path -Parent $catalogPath)
    )
}
Write-AtomicFilePair `
    -FirstPath (Join-Path $outputDirectory 'catalog.json') `
    -FirstBytes $catalogBytes `
    -SecondPath (Join-Path $outputDirectory 'catalog.sig') `
    -SecondBytes $envelopeBytes

[ordered]@{
    status = 'signed'
    channel = $channel
    sequence = [uint64]$catalog.sequence
    payloadBytes = $catalogBytes.Length
    signatureBytes = $signature.Length
    catalogSha256 = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($catalogBytes)
    ).ToLowerInvariant()
    keyId = $KeyId
} | ConvertTo-Json -Compress

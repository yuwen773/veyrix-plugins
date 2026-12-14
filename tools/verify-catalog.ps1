[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$CatalogPath,

    [Parameter(Mandatory)]
    [string]$SignaturePath,

    [Parameter(Mandatory)]
    [ValidateSet('stable', 'beta')]
    [string]$ExpectedChannel,

    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9a-fA-F]{128}$')]
    [string]$PublicKeyCoordinatesHex,

    [string]$ExpectedKeyId = '',
    [uint64]$NowUnixSeconds = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$catalogPath = (Resolve-Path -LiteralPath $CatalogPath).Path
$signaturePath = (Resolve-Path -LiteralPath $SignaturePath).Path
$catalogBytes = [IO.File]::ReadAllBytes($catalogPath)
$envelopeBytes = [IO.File]::ReadAllBytes($signaturePath)
if ($catalogBytes.Length -eq 0 -or $catalogBytes.Length -gt 256KB) {
    throw 'Catalog payload is empty or exceeds 256 KiB.'
}
if ($envelopeBytes.Length -eq 0 -or $envelopeBytes.Length -gt 256KB) {
    throw 'Catalog signature envelope is empty or exceeds 256 KiB.'
}

$catalog = ConvertFrom-StrictJsonBytes -Bytes $catalogBytes
Assert-CatalogDocument -Catalog $catalog -ExpectedChannel $ExpectedChannel -NowUnixSeconds $NowUnixSeconds
$envelope = ConvertFrom-StrictJsonBytes -Bytes $envelopeBytes
Assert-ExactProperties -Object $envelope -Path '$signature' -Names @(
    'key_id'
    'payload'
    'signature'
)
Assert-KeyId -Value ([string]$envelope.key_id) -Name '$signature.key_id'
if ($envelope.key_id -cne $catalog.publisher.keyId) {
    throw 'Signature key_id does not match catalog publisher.keyId.'
}
if ($ExpectedKeyId -and $envelope.key_id -cne $ExpectedKeyId) {
    throw 'Signature key_id does not match the expected trust key.'
}
if ($envelope.signature -isnot [string] -or $envelope.signature -cnotmatch '^[0-9a-f]{128}$') {
    throw 'Signature must be 64 bytes encoded as lowercase hexadecimal.'
}
if ($envelope.payload -isnot [string]) {
    throw 'Signature payload must be a base64 string.'
}
try {
    $signedPayload = [Convert]::FromBase64String($envelope.payload)
}
catch {
    throw 'Signature payload is not valid base64.'
}
if ([Convert]::ToBase64String($signedPayload) -cne $envelope.payload) {
    throw 'Signature payload is not canonical standard base64.'
}
if (-not [Linq.Enumerable]::SequenceEqual(
    [byte[]]$signedPayload,
    [byte[]]$catalogBytes
)) {
    throw 'Signature payload does not match catalog.json byte-for-byte.'
}

$domain = [Text.Encoding]::UTF8.GetBytes("veyrix-plugin/catalog/v1`0")
$keyBytes = [Text.Encoding]::UTF8.GetBytes([string]$envelope.key_id)
$base64Bytes = [Text.Encoding]::UTF8.GetBytes([string]$envelope.payload)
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
$digest = [Security.Cryptography.SHA256]::HashData($signed)
$signature = [Convert]::FromHexString([string]$envelope.signature)
if (-not (Verify-EcdsaP256Signature `
    -CoordinatesHex $PublicKeyCoordinatesHex `
    -Digest $digest `
    -Signature $signature)) {
    throw 'Catalog signature verification failed.'
}

[ordered]@{
    status = 'verified'
    channel = $catalog.channel
    sequence = [uint64]$catalog.sequence
    plugins = @($catalog.plugins).Count
    payloadBytes = $catalogBytes.Length
    catalogSha256 = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($catalogBytes)
    ).ToLowerInvariant()
    keyId = $envelope.key_id
} | ConvertTo-Json -Compress

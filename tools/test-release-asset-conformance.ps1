[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$PackagePath,

    [Parameter(Mandatory)]
    [string]$CatalogPath,

    [Parameter(Mandatory)]
    [string]$SignaturePath,

    [Parameter(Mandatory)]
    [ValidateSet('stable', 'beta')]
    [string]$ExpectedChannel,

    [Parameter(Mandatory)]
    [string]$KeyId,

    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9a-fA-F]{128}$')]
    [string]$PublicKeyCoordinatesHex,

    [string]$HostWorkspace = '',
    [string]$CargoTargetDirectory = ''
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

if (-not $HostWorkspace) {
    $HostWorkspace = $env:VEYRIX_HOST_WORKSPACE
}
if (-not $HostWorkspace) {
    throw 'Pass -HostWorkspace or set VEYRIX_HOST_WORKSPACE.'
}

$hostWorkspacePath = (Resolve-Path -LiteralPath $HostWorkspace).Path
$hostCatalogCrate = Join-Path $hostWorkspacePath 'crates\veyrix-plugin-catalog'
$hostPackageCrate = Join-Path $hostWorkspacePath 'crates\veyrix-plugin-package'
foreach ($required in @(
    (Join-Path $hostCatalogCrate 'Cargo.toml'),
    (Join-Path $hostPackageCrate 'Cargo.toml')
)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Host conformance dependency is missing: $required"
    }
}

$package = (Resolve-Path -LiteralPath $PackagePath).Path
$catalog = (Resolve-Path -LiteralPath $CatalogPath).Path
$signature = (Resolve-Path -LiteralPath $SignaturePath).Path
if ([IO.Path]::GetExtension($package) -cne '.vxp') {
    throw 'PackagePath must point to a .vxp file.'
}
if ($KeyId -cnotmatch '^[a-z0-9._-]*[a-z0-9]$') {
    throw 'KeyId is invalid.'
}

if (-not $CargoTargetDirectory) {
    $CargoTargetDirectory = if (Test-Path -LiteralPath 'D:\Cache') {
        'D:\Cache\veyrix\catalog-conformance-target'
    }
    else {
        Join-Path ([IO.Path]::GetTempPath()) 'veyrix-catalog-conformance-target'
    }
}
New-Item -ItemType Directory -Path $CargoTargetDirectory -Force | Out-Null

$catalogDocument = Read-StrictJson -Path $catalog
if ([string]$catalogDocument.channel -cne $ExpectedChannel) {
    throw 'Catalog channel does not match ExpectedChannel.'
}
if ([string]$catalogDocument.publisher.keyId -cne $KeyId) {
    throw 'Catalog key ID does not match KeyId.'
}
$sequence = [uint64]$catalogDocument.sequence

$conformanceRoot = Join-Path $PSScriptRoot 'host-conformance'
$runnerSource = Join-Path $conformanceRoot 'src\main.rs'
$cargoTemplate = Join-Path $conformanceRoot 'Cargo.toml.template'
foreach ($required in @($runnerSource, $cargoTemplate)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Host conformance harness input is missing: $required"
    }
}

$temporary = Join-Path (
    [IO.Path]::GetTempPath()
) "veyrix-release-conformance-$([Guid]::NewGuid().ToString('N'))"
$previousCargoTargetDirectory = $env:CARGO_TARGET_DIR
$previousRustupHome = $env:RUSTUP_HOME
try {
    $assetRoot = Join-Path $temporary 'assets'
    $harnessRoot = Join-Path $temporary 'host-harness'
    $harnessSource = Join-Path $harnessRoot 'src'
    New-Item -ItemType Directory -Path $assetRoot -Force | Out-Null
    New-Item -ItemType Directory -Path $harnessSource -Force | Out-Null

    $catalogCopy = Join-Path $assetRoot 'catalog.json'
    $signatureCopy = Join-Path $assetRoot 'catalog.sig'
    $packageCopy = Join-Path $assetRoot 'release.vxp'
    Copy-Item -LiteralPath $catalog -Destination $catalogCopy
    Copy-Item -LiteralPath $signature -Destination $signatureCopy
    Copy-Item -LiteralPath $package -Destination $packageCopy

    $hostCatalogPath = $hostCatalogCrate.Replace('\', '/')
    $hostPackagePath = $hostPackageCrate.Replace('\', '/')
    $cargoToml = (Get-Content -LiteralPath $cargoTemplate -Raw).Replace(
        '@CATALOG_CRATE@',
        $hostCatalogPath
    ).Replace('@PACKAGE_CRATE@', $hostPackagePath)
    [IO.File]::WriteAllText(
        (Join-Path $harnessRoot 'Cargo.toml'),
        $cargoToml,
        [Text.UTF8Encoding]::new($false)
    )
    Copy-Item -LiteralPath $runnerSource -Destination (Join-Path $harnessSource 'main.rs')

    $env:VEYRIX_CATALOG_TEST_COORDINATES = $PublicKeyCoordinatesHex.ToLowerInvariant()
    $env:CARGO_TARGET_DIR = $CargoTargetDirectory
    if (-not $env:RUSTUP_HOME -and
        (Test-Path -LiteralPath 'D:\Cache\veyrix\rustup' -PathType Container)) {
        $env:RUSTUP_HOME = 'D:\Cache\veyrix\rustup'
    }

    function Invoke-HostAssetVerification([switch]$RequireLocked) {
        $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        $arguments = @(
            'run'
            '--quiet'
            '--manifest-path'
            (Join-Path $harnessRoot 'Cargo.toml')
            '--offline'
        )
        if ($RequireLocked) {
            $arguments += '--locked'
        }
        $arguments += @(
            '--'
            $catalogCopy
            $signatureCopy
            $packageCopy
            $now
            $KeyId
            $ExpectedChannel
        )
        return & cargo @arguments 2>&1
    }

    $PSNativeCommandUseErrorActionPreference = $false
    $hostOutput = Invoke-HostAssetVerification
    if ($LASTEXITCODE -ne 0) {
        $safeOutput = ($hostOutput | Out-String).Trim().Replace(
            $PublicKeyCoordinatesHex,
            '<redacted-coordinates>'
        )
        throw "Release asset conformance failed: $safeOutput"
    }
    $hostResult = ($hostOutput | Out-String).Trim()
    $resultMatch = [regex]::Match(
        $hostResult,
        '^(stable|beta) ([0-9]+) ([0-9a-f]{64}) package-verified manifest-match files=([0-9]+)$'
    )
    if (-not $resultMatch.Success -or
        $resultMatch.Groups[1].Value -cne $ExpectedChannel -or
        [uint64]$resultMatch.Groups[2].Value -ne $sequence) {
        throw 'Release asset conformance returned an unexpected result.'
    }
    $payloadDigest = $resultMatch.Groups[3].Value
    $fileCount = [int]$resultMatch.Groups[4].Value
    if ($payloadDigest -cne (Get-Sha256Hex -Path $catalogCopy)) {
        throw 'Host catalog payload digest differs from the release catalog bytes.'
    }

    function Assert-RejectedVerification([string]$ExpectedFailure) {
        $output = Invoke-HostAssetVerification -RequireLocked
        if ($LASTEXITCODE -eq 0) {
            throw "Host release verifier accepted an invalid asset case: $ExpectedFailure"
        }
    }

    $originalCatalog = [IO.File]::ReadAllBytes($catalogCopy)
    try {
        [IO.File]::WriteAllBytes($catalogCopy, $originalCatalog + [byte[]](0x20))
        Assert-RejectedVerification 'catalog payload tamper'
    }
    finally {
        [IO.File]::WriteAllBytes($catalogCopy, $originalCatalog)
    }

    $originalSignature = [IO.File]::ReadAllBytes($signatureCopy)
    try {
        $tamperedSignature = [byte[]]$originalSignature.Clone()
        $tamperedSignature[$tamperedSignature.Length - 1] =
            $tamperedSignature[$tamperedSignature.Length - 1] -bxor 0xff
        [IO.File]::WriteAllBytes($signatureCopy, $tamperedSignature)
        Assert-RejectedVerification 'catalog signature tamper'
    }
    finally {
        [IO.File]::WriteAllBytes($signatureCopy, $originalSignature)
    }

    $originalPackage = [IO.File]::ReadAllBytes($packageCopy)
    try {
        $archive = [IO.Compression.ZipFile]::Open(
            $packageCopy,
            [IO.Compression.ZipArchiveMode]::Update
        )
        try {
            $entry = $archive.GetEntry('ui/index.html')
            if ($null -eq $entry -or $entry.Length -lt 1) {
                throw 'Release package lacks a non-empty ui/index.html entry.'
            }
            $entryStream = $entry.Open()
            try {
                $byte = $entryStream.ReadByte()
                $entryStream.Position = 0
                $entryStream.WriteByte([byte]($byte -bxor 0xff))
            }
            finally {
                $entryStream.Dispose()
            }
        }
        finally {
            $archive.Dispose()
        }
        Assert-RejectedVerification 'package content tamper'
    }
    finally {
        [IO.File]::WriteAllBytes($packageCopy, $originalPackage)
    }

    [ordered]@{
        status = 'ok'
        fixtureSource = 'release-assets'
        channel = $ExpectedChannel
        sequence = $sequence
        packageBytes = (Get-Item -LiteralPath $package).Length
        packageSha256 = Get-Sha256Hex -Path $package
        catalogSha256 = Get-Sha256Hex -Path $catalog
        signatureSha256 = Get-Sha256Hex -Path $signature
        payloadDigest = $payloadDigest
        fileCount = $fileCount
        hostDetachedOpen = $true
        hostPackageVerified = $true
        manifestMetadataMatched = $true
        catalogTamperRejected = $true
        signatureTamperRejected = $true
        packageTamperRejected = $true
        signingMaterialRedacted = (
            $hostResult.IndexOf(
                $PublicKeyCoordinatesHex,
                [StringComparison]::OrdinalIgnoreCase
            ) -lt 0
        )
    } | ConvertTo-Json -Compress
}
finally {
    Remove-Item Env:VEYRIX_CATALOG_TEST_COORDINATES -ErrorAction SilentlyContinue
    if ($null -eq $previousCargoTargetDirectory) {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    else {
        $env:CARGO_TARGET_DIR = $previousCargoTargetDirectory
    }
    if ($null -eq $previousRustupHome) {
        Remove-Item Env:RUSTUP_HOME -ErrorAction SilentlyContinue
    }
    else {
        $env:RUSTUP_HOME = $previousRustupHome
    }
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

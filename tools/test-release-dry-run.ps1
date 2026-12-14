[CmdletBinding()]
param(
    [string]$PluginRoot = (
        Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor'
    ),

    [string]$HostWorkspace = '',
    [string]$OutputDirectory = ''
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$pluginRootPath = (Resolve-Path -LiteralPath $PluginRoot).Path
$repositoryRoot = Split-Path -Parent $PSScriptRoot
if (-not $HostWorkspace) {
    $HostWorkspace = $env:VEYRIX_HOST_WORKSPACE
}
if (-not $HostWorkspace) {
    throw 'Pass -HostWorkspace or set VEYRIX_HOST_WORKSPACE.'
}
$hostWorkspacePath = (Resolve-Path -LiteralPath $HostWorkspace).Path

if (-not $OutputDirectory) {
    $stamp = [DateTimeOffset]::UtcNow.ToString('yyyyMMdd-HHmmss')
    $OutputDirectory = if (Test-Path -LiteralPath 'D:\Cache') {
        "D:\Cache\veyrix\plugin-test\release-dry-run-$stamp"
    }
    else {
        Join-Path $env:TEMP "veyrix-release-dry-run-$stamp"
    }
}
$outputRoot = [IO.Path]::GetFullPath($OutputDirectory)
$artifactRoot = Join-Path $outputRoot 'artifacts'
$catalogRoot = Join-Path $outputRoot 'catalog\stable'
New-Item -ItemType Directory -Path $artifactRoot -Force | Out-Null
New-Item -ItemType Directory -Path $catalogRoot -Force | Out-Null

if (-not $env:RC) {
    $knownRc = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\rc.exe'
    if (Test-Path -LiteralPath $knownRc -PathType Leaf) {
        $env:RC = $knownRc
    }
}

$temporaryKey = Join-Path $outputRoot 'dry-run-signing-key.pem'
$ecdsa = [Security.Cryptography.ECDsa]::Create(
    [Security.Cryptography.ECCurve+NamedCurves]::nistP256
)
try {
    [IO.File]::WriteAllText(
        $temporaryKey,
        $ecdsa.ExportPkcs8PrivateKeyPem(),
        [Text.UTF8Encoding]::new($false)
    )
    $public = $ecdsa.ExportParameters($false)
    $coordinates = [Convert]::ToHexString($public.Q.X + $public.Q.Y).ToLowerInvariant()
}
finally {
    $ecdsa.Dispose()
}

try {
    $env:VEYRIX_HOST_WORKSPACE = $hostWorkspacePath

    Push-Location $pluginRootPath
    try {
        & npm.cmd run verify
        if ($LASTEXITCODE -ne 0) {
            throw 'Plugin frontend verification failed.'
        }
        & cargo fmt --check
        if ($LASTEXITCODE -ne 0) {
            throw 'Plugin Rust formatting check failed.'
        }
        & cargo test --locked --offline -- --test-threads=1
        if ($LASTEXITCODE -ne 0) {
            throw 'Plugin Rust tests failed.'
        }
        & cargo clippy --locked --offline --all-targets -- -D warnings
        if ($LASTEXITCODE -ne 0) {
            throw 'Plugin Rust Clippy failed.'
        }

        $repositoryVerification = & (Join-Path $PSScriptRoot 'verify-repository.ps1') `
            -PluginRoot $pluginRootPath | ConvertFrom-Json
        if ($repositoryVerification.status -cne 'ok') {
            throw 'Standalone repository verification failed.'
        }
        $sdkSnapshot = & (Join-Path $PSScriptRoot 'verify-vendor-snapshot.ps1') `
            -PluginRoot $pluginRootPath `
            -HostWorkspace $hostWorkspacePath | ConvertFrom-Json

        & cargo build `
            --release `
            --locked `
            --offline `
            -p veyrix-traffic-worker `
            --bin veyrix-traffic-worker
        if ($LASTEXITCODE -ne 0) {
            throw 'Traffic Worker release build failed.'
        }
        & cargo build `
            --release `
            --locked `
            --offline `
            -p veyrix-traffic-collector `
            --bin veyrix-traffic-collector
        if ($LASTEXITCODE -ne 0) {
            throw 'Traffic Collector release build failed.'
        }
    }
    finally {
        Pop-Location
    }

    $worker = (Resolve-Path -LiteralPath (
        Join-Path $pluginRootPath 'target\release\veyrix-traffic-worker.exe'
    )).Path
    $collector = (Resolve-Path -LiteralPath (
        Join-Path $pluginRootPath 'target\release\veyrix-traffic-collector.exe'
    )).Path

    $reproducibility = & (Join-Path $PSScriptRoot 'test-package-reproducibility.ps1') `
        -PluginRoot $pluginRootPath `
        -Worker $worker `
        -Collector $collector `
        -SigningKey $temporaryKey | ConvertFrom-Json
    if ($reproducibility.status -cne 'ok') {
        throw 'Package content reproducibility failed.'
    }

    $metadata = Get-Content -LiteralPath (
        Join-Path $pluginRootPath 'plugin.json'
    ) -Raw | ConvertFrom-Json
    $version = [string]$metadata.version
    $packagePath = Join-Path $artifactRoot (
        "$([string]$metadata.id)-$version-windows-x64.vxp"
    )
    $packageBuild = & (Join-Path $pluginRootPath 'build-vxp.ps1') `
        -Worker $worker `
        -Collector $collector `
        -SigningKey $temporaryKey `
        -KeyId 'release-dry-run-v1' `
        -MinHost '0.4.0' `
        -MaxHostExclusive '0.5.0' `
        -Output $packagePath | ConvertFrom-Json
    if ($packageBuild.sha256 -cnotmatch '^[0-9a-f]{64}$') {
        throw 'Package build did not return its final SHA-256.'
    }

    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $catalogPath = Join-Path $catalogRoot 'catalog.json'
    & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $packagePath `
        -PluginMetadataPath (Join-Path $pluginRootPath 'plugin.json') `
        -Name '流量监控' `
        -Summary '查看应用流量和历史异常' `
        -Description '由 Veyrix 官方维护的流量监控插件。' `
        -Channel stable `
        -Sequence 1 `
        -IssuedAtUnixSeconds $now `
        -ExpiresAtUnixSeconds ($now + 6 * 24 * 60 * 60) `
        -OutputPath $catalogPath `
        -ReleaseTag 'release-dry-run' `
        -AssetName (Split-Path -Leaf $packagePath) | Out-Null
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $temporaryKey `
        -KeyId 'release-dry-run-v1' `
        -OutputDirectory $catalogRoot | Out-Null
    $catalogVerification = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $catalogRoot 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $coordinates `
        -ExpectedKeyId 'release-dry-run-v1' | ConvertFrom-Json
    if ($catalogVerification.status -cne 'verified') {
        throw 'Signed dry-run catalog verification failed.'
    }

    $assetConformance = & (Join-Path $PSScriptRoot 'test-release-asset-conformance.ps1') `
        -HostWorkspace $hostWorkspacePath `
        -PackagePath $packagePath `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $catalogRoot 'catalog.sig') `
        -ExpectedChannel stable `
        -KeyId 'release-dry-run-v1' `
        -PublicKeyCoordinatesHex $coordinates | ConvertFrom-Json
    if ($assetConformance.status -cne 'ok') {
        throw 'Final release asset conformance failed.'
    }

    $pluginSourceCommit = $null
    $pluginStatus = @(& git -C $repositoryRoot status --porcelain)
    $pluginHead = @(& git -C $repositoryRoot rev-parse --verify HEAD 2>$null)
    if ($LASTEXITCODE -eq 0 -and $pluginHead.Count -eq 1) {
        $pluginSourceCommit = $pluginHead[0].Trim()
    }
    $hostHead = (& git -C $hostWorkspacePath rev-parse HEAD).Trim()
    $hostStatus = @(& git -C $hostWorkspacePath status --porcelain)

    $provenance = [ordered]@{
        schemaVersion = 1
        mode = 'local-dry-run'
        pluginId = [string]$metadata.id
        pluginVersion = $version
        sourceRepository = 'yuwen773/veyrix-plugins'
        sourceCommit = $pluginSourceCommit
        sourceWorktreeDirty = $pluginStatus.Count -gt 0
        hostRepository = 'yuwen773/veyrix'
        hostHeadCommit = $hostHead
        hostWorktreeDirty = $hostStatus.Count -gt 0
        sdkVersion = [string]$sdkSnapshot.sdkVersion
        wireProtocolVersion = [int]$sdkSnapshot.wireProtocolVersion
        sdkAggregateSha256 = [string]$sdkSnapshot.aggregateSha256
        rustcVersion = (& rustc --version).Trim()
        cargoVersion = (& cargo --version).Trim()
        nodeVersion = (& node --version).Trim()
        packageBytes = [uint64]$packageBuild.bytes
        packageSha256 = [string]$packageBuild.sha256
        manifestSha256 = [string]$packageBuild.manifestSha256
        catalogChannel = 'stable'
        catalogSequence = 1
        catalogSha256 = [string]$assetConformance.catalogSha256
        catalogSignatureSha256 = [string]$assetConformance.signatureSha256
        catalogKeyId = 'release-dry-run-v1'
        reproducibilityManifestSha256 = [string]$reproducibility.manifestSha256
        hostPackageVerified = $true
        hostCatalogVerified = $true
        assetConformance = $assetConformance
        generatedAtUnixSeconds = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    }
    $provenancePath = Join-Path $outputRoot 'provenance.json'
    $provenance |
        ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath $provenancePath -Encoding utf8NoBOM

    [ordered]@{
        status = 'ok'
        mode = 'local-dry-run'
        package = $packagePath
        catalog = $catalogPath
        signature = Join-Path $catalogRoot 'catalog.sig'
        provenance = $provenancePath
        packageSha256 = [string]$packageBuild.sha256
        catalogSha256 = [string]$assetConformance.catalogSha256
        sdkVersion = [string]$sdkSnapshot.sdkVersion
        wireProtocolVersion = [int]$sdkSnapshot.wireProtocolVersion
        hostPackageVerified = $true
        hostCatalogVerified = $true
        testSigningMaterialRedacted = $true
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporaryKey) {
        Remove-Item -LiteralPath $temporaryKey -Force
    }
}

[CmdletBinding()]
param(
    [string]$PluginRoot = (Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor')
)

$ErrorActionPreference = 'Stop'

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$metadataPath = Join-Path $PluginRoot 'plugin.json'
$packagePath = Join-Path $PluginRoot 'package.json'
$packageLockPath = Join-Path $PluginRoot 'package-lock.json'
$buildScriptPath = Join-Path $PluginRoot 'build-vxp.ps1'

$metadata = Get-Content -LiteralPath $metadataPath -Raw | ConvertFrom-Json
$package = Get-Content -LiteralPath $packagePath -Raw | ConvertFrom-Json
$packageLock = Get-Content -LiteralPath $packageLockPath -Raw | ConvertFrom-Json -AsHashtable

if ([string]$metadata.version -ne [string]$package.version) {
    throw "Plugin version mismatch: plugin.json=$($metadata.version), package.json=$($package.version)"
}
if ([string]$metadata.version -ne [string]$packageLock.version) {
    throw "Plugin version mismatch: plugin.json=$($metadata.version), package-lock.json=$($packageLock.version)"
}
$packageLockRoot = $packageLock.packages['']
if ([string]$metadata.version -ne [string]$packageLockRoot.version) {
    throw "Plugin version mismatch: plugin.json=$($metadata.version), package-lock root package=$($packageLockRoot.version)"
}
if ([int]$metadata.schemaVersion -ne 1) {
    throw "Unsupported plugin source schema: $($metadata.schemaVersion)"
}
if ([string]$metadata.id -notmatch '^[a-z0-9_-]+(?:\.[a-z0-9_-]+)+$') {
    throw "Invalid plugin ID: $($metadata.id)"
}
if ([int]$metadata.compatibility.minProtocol -lt 1) {
    throw 'Protocol compatibility must start at one or later.'
}
if ([int]$metadata.compatibility.minProtocol -gt [int]$metadata.compatibility.maxProtocol) {
    throw 'Minimum protocol version exceeds maximum protocol version.'
}
if ($metadata.runtime.mode -eq 'background' -and
    'background_run' -notin @($metadata.permissions)) {
    throw 'Background runtime requires the background_run permission.'
}
if ($metadata.runtime.startAtLogin -and
    'background_run' -notin @($metadata.permissions)) {
    throw 'Start-at-login runtime requires the background_run permission.'
}
if (@($metadata.permissions | Where-Object { $_ -eq 'windows_service' }).Count -ne 0) {
    throw 'windows_service is package-build input and must not be declared before Collector assembly.'
}

$tokens = $null
$errors = $null
[Management.Automation.Language.Parser]::ParseFile(
    $buildScriptPath,
    [ref]$tokens,
    [ref]$errors
) | Out-Null
if ($errors.Count -ne 0) {
    throw "build-vxp.ps1 contains $($errors.Count) parser error(s)."
}

$forbidden = Get-ChildItem -LiteralPath $PluginRoot -Recurse -File |
    Where-Object {
        $_.FullName -notmatch '[\\/](node_modules|dist|target)[\\/]' -and
        $_.Name -notin @('package-lock.json', 'Cargo.lock', 'SOURCE.md')
    } |
    Select-String -Pattern 'D:\\Dev\\', 'desktop[\\/]src', 'plugins[\\/]traffic-monitor'

if ($forbidden) {
    $detail = $forbidden | ForEach-Object {
        "$($_.Path):$($_.LineNumber):$($_.Line.Trim())"
    }
    throw "Host-relative path found:`n$($detail -join "`n")"
}

$secretFiles = Get-ChildItem -LiteralPath $repositoryRoot -Recurse -File |
    Where-Object {
        $_.FullName -notmatch '[\\/](\.git|node_modules|dist|target)[\\/]' -and
        $_.Name -match '\.(pem|pfx|p12|key)$'
    }
if ($secretFiles) {
    throw "Private key material is not allowed in the repository: $($secretFiles.FullName -join ', ')"
}
$secretMarkers = Get-ChildItem -LiteralPath $repositoryRoot -Recurse -File |
    Where-Object {
        $_.FullName -notmatch '[\\/](\.git|node_modules|dist|target)[\\/]' -and
        $_.Length -le 1MB
    } |
    Select-String -Pattern '-----BEGIN (?:EC |RSA )?PRIVATE KEY-----'
if ($secretMarkers) {
    throw "Private key marker found: $($secretMarkers.Path -join ', ')"
}

foreach ($schema in @('manifest-v1.schema.json', 'catalog-v1.schema.json')) {
    $schemaPath = Join-Path $repositoryRoot "schemas\$schema"
    Get-Content -LiteralPath $schemaPath -Raw | ConvertFrom-Json | Out-Null
}

$catalogToolResult = & (Join-Path $PSScriptRoot 'test-catalog-tools.ps1') |
    ConvertFrom-Json
if ($catalogToolResult.status -cne 'ok') {
    throw 'Catalog tooling verification did not report success.'
}

$catalogRefreshResult = & (Join-Path $PSScriptRoot 'test-catalog-refresh.ps1') |
    ConvertFrom-Json
if ($catalogRefreshResult.status -cne 'ok' -or
    -not $catalogRefreshResult.immutableBytesPreserved -or
    -not $catalogRefreshResult.atomicRollbackPreservedPreviousFile -or
    -not $catalogRefreshResult.prePublicationChangeDetected -or
    -not $catalogRefreshResult.postPublicationRollbackRestoredPair -or
    -not $catalogRefreshResult.restoredPairVerificationFailureSurfaced -or
    -not $catalogRefreshResult.emptyTargetPostPublicationRollbackClean -or
    -not $catalogRefreshResult.existingHigherSequenceRejected -or
    -not $catalogRefreshResult.existingDifferentPayloadRejected -or
    -not $catalogRefreshResult.existingDifferentChannelRejected -or
    -not $catalogRefreshResult.existingDifferentKeyIdRejected -or
    -not $catalogRefreshResult.compactJsonPreserved -or
    -not $catalogRefreshResult.concurrentRefreshRejected -or
    -not $catalogRefreshResult.successSigningMaterialRedacted -or
    -not $catalogRefreshResult.catalogValidationErrorsRedacted) {
    throw 'Catalog refresh verification did not report success.'
}

$hostConformance = 'skipped-no-host-workspace'
if ($env:VEYRIX_HOST_WORKSPACE) {
    $hostWorkspace = $env:VEYRIX_HOST_WORKSPACE
    $hostResult = & (Join-Path $PSScriptRoot 'test-host-catalog-conformance.ps1') `
        -HostWorkspace $hostWorkspace | ConvertFrom-Json
    if ($hostResult.status -cne 'ok' -or
        -not $hostResult.hostDetachedOpen -or
        -not $hostResult.hostPackageVerified -or
        -not $hostResult.manifestMetadataMatched -or
        -not $hostResult.catalogTamperRejected -or
        -not $hostResult.packageTamperRejected) {
        throw 'Host package and catalog conformance did not report success.'
    }
    $hostConformance = 'ok'
    $vendorSnapshot = & (Join-Path $PSScriptRoot 'verify-vendor-snapshot.ps1') `
        -PluginRoot $PluginRoot `
        -HostWorkspace $hostWorkspace | ConvertFrom-Json
}
else {
    $vendorSnapshot = & (Join-Path $PSScriptRoot 'verify-vendor-snapshot.ps1') `
        -PluginRoot $PluginRoot | ConvertFrom-Json
}
if ($vendorSnapshot.status -cne 'ok') {
    throw 'Vendored contract snapshot verification did not report success.'
}
$vendorNegativeTests = & (Join-Path $PSScriptRoot 'test-vendor-snapshot.ps1') `
    -PluginRoot $PluginRoot | ConvertFrom-Json
if ($vendorNegativeTests.status -cne 'ok' -or
    [int]$vendorNegativeTests.negativeCases -ne 6) {
    throw 'Vendored SDK negative tests did not report success.'
}

[ordered]@{
    pluginId = [string]$metadata.id
    version = [string]$metadata.version
    catalogSchema = 'ok'
    catalogTools = 'ok'
    catalogRefresh = 'ok'
    hostCatalogConformance = $hostConformance
    vendorSnapshot = 'ok'
    vendorNegativeTests = 'ok'
    privateKeyMaterial = 'absent'
    status = 'ok'
} | ConvertTo-Json -Compress

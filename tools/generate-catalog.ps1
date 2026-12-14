[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$PackagePath,

    [Parameter(Mandatory)]
    [ValidateLength(1, 100)]
    [string]$Name,

    [Parameter(Mandatory)]
    [ValidateLength(1, 200)]
    [string]$Summary,

    [Parameter(Mandatory)]
    [ValidateLength(1, 500)]
    [string]$Description,

    [ValidateSet('stable', 'beta')]
    [string]$Channel = 'stable',

    [ValidateSet(1, 2)]
    [int]$CatalogSchemaVersion = 1,
    [uint64]$Sequence = 0,
    [uint64]$IssuedAtUnixSeconds = 0,
    [uint64]$ExpiresAtUnixSeconds = 0,

    [string]$PluginMetadataPath = (
        Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor\plugin.json'
    ),

    [string]$OutputPath = '',
    [string]$Repository = 'yuwen773/veyrix-plugins',
    [string]$ReleaseTag = '',
    [string]$AssetName = '',
    [string]$MinimumVersion = '',

    [AllowEmptyCollection()]
    [string[]]$BlockedVersions = $null,

    [ValidateSet('available', 'delisted')]
    [string]$Availability = 'available',

    [switch]$ReplaceSignedCatalog,
    [switch]$ReplaceExistingVersion
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'catalog-common.ps1')
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

if ($Repository -cnotmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') {
    throw 'Repository must use the owner/name form.'
}

$packagePath = (Resolve-Path -LiteralPath $PackagePath).Path
if ([IO.Path]::GetExtension($packagePath) -cne '.vxp') {
    throw 'PackagePath must point to a .vxp release artifact.'
}
$packageInfo = Get-Item -LiteralPath $packagePath
if ($packageInfo.Length -lt 1 -or $packageInfo.Length -gt $script:CatalogMaxPackageBytes) {
    throw 'Package size is outside the supported range.'
}

$metadata = Read-StrictJson -Path (Resolve-Path -LiteralPath $PluginMetadataPath).Path
$launcher = $metadata.id -ceq 'official.remote-dev-launcher'
$expectedSchema = if ($launcher) { 2 } else { 1 }
if ($metadata.schemaVersion -ne $expectedSchema -or $CatalogSchemaVersion -lt $expectedSchema) {
    throw 'Plugin metadata and catalog schema versions are incompatible.'
}
$pluginId = [string]$metadata.id
$version = [string]$metadata.version
Assert-PluginId -Value $pluginId -Name 'plugin.json id'
Convert-SemVer -Value $version -Name 'plugin.json version' | Out-Null

$archive = [IO.Compression.ZipFile]::OpenRead($packagePath)
try {
    $manifestEntries = @($archive.Entries | Where-Object { $_.FullName -ceq 'manifest.json' })
    $signatureEntries = @($archive.Entries | Where-Object { $_.FullName -ceq 'manifest.sig' })
    if ($manifestEntries.Count -ne 1 -or $signatureEntries.Count -ne 1) {
        throw 'Package must contain exactly one manifest.json and one manifest.sig.'
    }
    if ($manifestEntries[0].Length -lt 1 -or $manifestEntries[0].Length -gt 256KB) {
        throw 'Package manifest is empty or exceeds 256 KiB.'
    }
    $stream = $manifestEntries[0].Open()
    $memory = [IO.MemoryStream]::new()
    try {
        $stream.CopyTo($memory)
        $manifestBytes = $memory.ToArray()
    }
    finally {
        $memory.Dispose()
        $stream.Dispose()
    }
}
finally {
    $archive.Dispose()
}
$manifest = ConvertFrom-StrictJsonBytes -Bytes $manifestBytes
if ([string]$manifest.schemaVersion -ne [string]$expectedSchema -or
    [string]$manifest.id -cne $pluginId -or
    [string]$manifest.version -cne $version -or
    [string]$manifest.publisher.id -cne [string]$metadata.publisher.id -or
    [string]$manifest.publisher.name -cne [string]$metadata.publisher.name) {
    throw 'Package manifest identity does not match plugin.json.'
}
Assert-ExactProperties -Object $manifest.publisher -Path 'manifest.publisher' -Names @(
    'id'
    'name'
    'keyId'
)
Assert-StringValue -Value $manifest.publisher.name -Name 'manifest.publisher.name' -MaximumLength 100
Assert-ExactProperties -Object $manifest.entrypoints -Path 'manifest.entrypoints' -Names @(
    'ui'
    'worker'
    'collector'
)
Assert-KeyId -Value ([string]$manifest.publisher.keyId) -Name 'package manifest publisher.keyId'
Assert-ExactProperties -Object $manifest.compatibility -Path 'manifest.compatibility' -Names @(
    'minHost'
    'maxHostExclusive'
    'minProtocol'
    'maxProtocol'
    'platforms'
)
Assert-ExactProperties -Object $metadata.compatibility -Path 'plugin.json compatibility' -Names @(
    'minProtocol'
    'maxProtocol'
    'platforms'
)
Assert-ArrayValue `
    -Value $metadata.compatibility.platforms `
    -Name 'plugin.json compatibility.platforms'
Assert-ArrayValue `
    -Value $manifest.compatibility.platforms `
    -Name 'manifest.compatibility.platforms'
$sourceMinProtocol = ConvertTo-UnsignedInteger `
    -Value $metadata.compatibility.minProtocol `
    -Name 'plugin.json compatibility.minProtocol' `
    -Minimum 1 `
    -Maximum 65535
$sourceMaxProtocol = ConvertTo-UnsignedInteger `
    -Value $metadata.compatibility.maxProtocol `
    -Name 'plugin.json compatibility.maxProtocol' `
    -Minimum 1 `
    -Maximum 65535
$manifestMinProtocol = ConvertTo-UnsignedInteger `
    -Value $manifest.compatibility.minProtocol `
    -Name 'manifest.compatibility.minProtocol' `
    -Minimum 1 `
    -Maximum 65535
$manifestMaxProtocol = ConvertTo-UnsignedInteger `
    -Value $manifest.compatibility.maxProtocol `
    -Name 'manifest.compatibility.maxProtocol' `
    -Minimum 1 `
    -Maximum 65535
if ($sourceMinProtocol -ne $manifestMinProtocol -or
    $sourceMaxProtocol -ne $manifestMaxProtocol -or
    (ConvertTo-CanonicalJson @($metadata.compatibility.platforms)) -cne
        (ConvertTo-CanonicalJson @($manifest.compatibility.platforms))) {
    throw 'Package manifest compatibility differs from plugin.json.'
}
Assert-ArrayValue -Value $metadata.permissions -Name 'plugin.json permissions' -AllowEmpty
Assert-ArrayValue -Value $manifest.permissions -Name 'manifest.permissions' -AllowEmpty
$sourcePermissions = @($metadata.permissions)
$manifestPermissions = @($manifest.permissions)
if ($launcher) {
    $background = 'background_run' -cin $manifestPermissions
    $mode = if ($background) { 'background' } else { 'on_demand' }
    if ((ConvertTo-CanonicalJson $manifest.knownApps) -cne (ConvertTo-CanonicalJson $metadata.knownApps) -or
        $manifest.runtime.startAtLogin -isnot [bool] -or
        $manifest.runtime.startAtLogin -ne $background -or $manifest.runtime.mode -cne $mode) {
        throw 'Invalid launcher scope or runtime.'
    }
    if (-not $background) {
        $sourcePermissions = @($sourcePermissions | Where-Object { $_ -cne 'background_run' })
    }
}
foreach ($permission in $sourcePermissions) {
    if ($permission -cnotin $manifestPermissions) {
        throw "Package manifest omits source permission '$permission'."
    }
}
$additionalPermissions = @($manifestPermissions | Where-Object { $_ -cnotin $sourcePermissions })
if ($additionalPermissions.Count -gt 0 -and
    ($additionalPermissions.Count -ne 1 -or $additionalPermissions[0] -cne 'windows_service')) {
    throw 'Package manifest contains permissions not declared by plugin.json.'
}
$hasCollectorEntrypoint = $null -ne $manifest.entrypoints.collector
$hasWindowsServicePermission = 'windows_service' -in $manifestPermissions
if ($hasCollectorEntrypoint -ne $hasWindowsServicePermission) {
    throw 'Collector entrypoint and windows_service permission must appear together.'
}

if (-not $OutputPath) {
    $catalogRoot = Join-Path (Split-Path -Parent $PSScriptRoot) 'catalog'
    if ($CatalogSchemaVersion -eq 2) {
        $catalogRoot = Join-Path $catalogRoot 'v2'
    }
    $OutputPath = Join-Path $catalogRoot "$Channel\catalog.json"
}
$outputPath = [IO.Path]::GetFullPath($OutputPath)
$outputDirectory = Split-Path -Parent $outputPath
$existing = $null
$existingPlugins = @()
if (Test-Path -LiteralPath $outputPath -PathType Leaf) {
    $existing = Read-StrictJson -Path $outputPath -MaximumBytes 256KB
    Assert-CatalogDocument `
        -Catalog $existing `
        -ExpectedChannel $Channel `
        -NowUnixSeconds ([DateTimeOffset]::UtcNow.ToUnixTimeSeconds()) `
        -SkipTimeChecks
    if ([string]$existing.publisher.id -cne [string]$manifest.publisher.id -or
        [string]$existing.publisher.keyId -cne [string]$manifest.publisher.keyId) {
        throw 'Existing catalog publisher differs from the package manifest.'
    }
    if ($existing.schemaVersion -ne $CatalogSchemaVersion) { throw 'Refusing to change an existing catalog schema.' }
    $existingPlugins = @($existing.plugins)
    $nextSequence = [uint64]$existing.sequence + 1
    if ($Sequence -eq 0) {
        $Sequence = $nextSequence
    }
    elseif ($Sequence -le [uint64]$existing.sequence) {
        throw 'Sequence must increase the existing catalog sequence.'
    }
}
elseif ($Sequence -eq 0) {
    throw 'Sequence is required when creating the first channel catalog.'
}

if ($IssuedAtUnixSeconds -eq 0) {
    $IssuedAtUnixSeconds = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
}
if ($ExpiresAtUnixSeconds -eq 0) {
    $ExpiresAtUnixSeconds = $IssuedAtUnixSeconds + $script:CatalogMaxLifetimeSeconds
}
if (-not $ReleaseTag) {
    $shortPluginId = $pluginId.Split('.')[-1]
    $ReleaseTag = "$shortPluginId-v$version"
}
if ($ReleaseTag -cnotmatch '^[A-Za-z0-9._-]+$') {
    throw 'ReleaseTag contains unsupported characters.'
}
if (-not $AssetName) {
    $AssetName = [IO.Path]::GetFileName($packagePath)
}
if ($AssetName -cnotmatch '^[A-Za-z0-9._-]+\.vxp$') {
    throw 'AssetName must be a release asset ending in .vxp.'
}
foreach ($repositoryPart in $Repository.Split('/')) {
    if ($repositoryPart -cin @('.', '..')) {
        throw 'Repository must not contain dot path segments.'
    }
}
if ($ReleaseTag -cin @('.', '..') -or $AssetName -cin @('.', '..')) {
    throw 'ReleaseTag and AssetName must not be dot path segments.'
}

$newRelease = [ordered]@{
    version = $version
    availability = $Availability
    compatibility = [ordered]@{
        minHost = [string]$manifest.compatibility.minHost
        maxHostExclusive = [string]$manifest.compatibility.maxHostExclusive
        minProtocol = [int]$manifest.compatibility.minProtocol
        maxProtocol = [int]$manifest.compatibility.maxProtocol
        platforms = @($manifest.compatibility.platforms)
    }
    permissions = @($manifest.permissions)
    packageUrl = "https://github.com/$Repository/releases/download/$ReleaseTag/$AssetName"
    packageBytes = [uint64]$packageInfo.Length
    packageSha256 = Get-Sha256Hex -Path $packagePath
}
if ($launcher) {
    $newRelease.knownApps = @($manifest.knownApps)
}
Assert-HttpsCatalogUrl -Value $newRelease.packageUrl -Name 'release packageUrl'
Assert-CatalogReleaseMatchesManifest `
    -CatalogPublisher ([ordered]@{
        id = [string]$manifest.publisher.id
        keyId = [string]$manifest.publisher.keyId
    }) `
    -Release $newRelease `
    -Manifest $manifest

$existingPlugin = $existingPlugins |
    Where-Object { [string]$_.id -ceq $pluginId } |
    Select-Object -First 1
$otherPlugins = @($existingPlugins | Where-Object { [string]$_.id -cne $pluginId })
$releases = @()
if ($null -ne $existingPlugin) {
    $releases = @($existingPlugin.releases | Where-Object { [string]$_.version -cne $version })
    if (@($existingPlugin.releases).Count -ne $releases.Count -and
        -not $ReplaceExistingVersion) {
        throw "Version $version already exists in catalog. Pass -ReplaceExistingVersion to replace it."
    }
    if (-not $MinimumVersion) {
        $MinimumVersion = [string]$existingPlugin.minimumVersion
    }
    if ($null -eq $BlockedVersions) {
        $BlockedVersions = @($existingPlugin.blockedVersions)
    }
}
$releases = @($releases) + @($newRelease)
if (-not $MinimumVersion) {
    $MinimumVersion = $version
}
if ($null -eq $BlockedVersions) {
    $BlockedVersions = @()
}

$pluginEntry = [ordered]@{
    id = $pluginId
    name = $Name
    summary = $Summary
    description = $Description
    minimumVersion = $MinimumVersion
    blockedVersions = @($BlockedVersions)
    releases = @($releases)
}
$plugins = @($otherPlugins) + @($pluginEntry)
$catalog = [ordered]@{
    schemaVersion = $CatalogSchemaVersion
    channel = $Channel
    sequence = [uint64]$Sequence
    issuedAtUnixSeconds = [uint64]$IssuedAtUnixSeconds
    expiresAtUnixSeconds = [uint64]$ExpiresAtUnixSeconds
    publisher = [ordered]@{
        id = [string]$manifest.publisher.id
        keyId = [string]$manifest.publisher.keyId
    }
    plugins = @($plugins)
}
Assert-CatalogDocument `
    -Catalog ([pscustomobject]$catalog) `
    -ExpectedChannel $Channel `
    -NowUnixSeconds ([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())

$signaturePath = Join-Path $outputDirectory 'catalog.sig'
$signatureExisted = Test-Path -LiteralPath $signaturePath -PathType Leaf
if ($signatureExisted -and -not $ReplaceSignedCatalog) {
    throw 'Existing catalog.sig would become stale. Pass -ReplaceSignedCatalog, then sign the new payload.'
}
$staleSignaturePath = if ($signatureExisted) {
    Join-Path $outputDirectory ".catalog.sig.$([Guid]::NewGuid().ToString('N')).stale"
}
else {
    $null
}
$previousCatalogBytes = if (Test-Path -LiteralPath $outputPath -PathType Leaf) {
    [IO.File]::ReadAllBytes($outputPath)
}
else {
    $null
}
try {
    if ($staleSignaturePath) {
        [IO.File]::Move($signaturePath, $staleSignaturePath)
    }
    Write-AtomicJson -Path $outputPath -Value $catalog
    if ($staleSignaturePath) {
        Remove-Item -LiteralPath $staleSignaturePath -Force
    }
}
catch {
    if ($null -eq $previousCatalogBytes) {
        if (Test-Path -LiteralPath $outputPath) {
            Remove-Item -LiteralPath $outputPath -Force
        }
    }
    else {
        Write-AtomicBytes -Path $outputPath -Bytes $previousCatalogBytes
    }
    if ($staleSignaturePath -and
        (Test-Path -LiteralPath $staleSignaturePath -PathType Leaf) -and
        -not (Test-Path -LiteralPath $signaturePath)) {
        [IO.File]::Move($staleSignaturePath, $signaturePath)
    }
    throw
}

[ordered]@{
    status = 'generated'
    channel = $Channel
    sequence = [uint64]$Sequence
    pluginId = $pluginId
    version = $version
    packageBytes = [uint64]$packageInfo.Length
    packageSha256 = $newRelease.packageSha256
    compatibilitySource = 'package-manifest'
    releaseManifestMatched = $true
    hostPackageVerificationRequired = $true
    catalogPath = $outputPath
    mustSign = $true
} | ConvertTo-Json -Compress

[CmdletBinding()]
param(
    [string]$PluginRoot = (
        Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor'
    ),

    [string]$HostWorkspace = ''
)

$ErrorActionPreference = 'Stop'

$pluginRootPath = (Resolve-Path -LiteralPath $PluginRoot).Path
$vendorRoot = Join-Path $pluginRootPath 'rust\vendor'
$manifestPath = Join-Path $vendorRoot 'SOURCE.sha256'
$compatibilityPath = Join-Path $vendorRoot 'SDK_COMPATIBILITY.json'
if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw 'Vendored contract hash manifest is missing.'
}
if (-not (Test-Path -LiteralPath $compatibilityPath -PathType Leaf)) {
    throw 'Vendored SDK compatibility baseline is missing.'
}

$compatibility = Get-Content -LiteralPath $compatibilityPath -Raw |
    ConvertFrom-Json -AsHashtable
if ([int]$compatibility.schemaVersion -ne 1) {
    throw 'Vendored SDK compatibility baseline has an unsupported schema.'
}
if ([string]$compatibility.sdkVersion -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') {
    throw 'Vendored SDK version is invalid.'
}
if ([string]$compatibility.distribution -cne 'vendored-path') {
    throw 'Vendored SDK distribution mode is invalid.'
}
if ([string]$compatibility.sourceRepository -cne 'yuwen773/veyrix') {
    throw 'Vendored SDK source repository is invalid.'
}
if ([string]$compatibility.hostBaseCommit -notmatch '^[0-9a-f]{40}$') {
    throw 'Vendored SDK host base commit is invalid.'
}
if ([string]$compatibility.sourceState -cne 'uncommitted-host-worktree-snapshot') {
    throw 'Vendored SDK source state is invalid.'
}

$expectedCrates = @('veyrix-plugin-ipc', 'veyrix-plugin-protocol')
$configuredCrates = @($compatibility.crates.Keys | Sort-Object -CaseSensitive)
if (($configuredCrates -join "`n") -cne ($expectedCrates -join "`n")) {
    throw 'Vendored SDK crate set is invalid.'
}
foreach ($crate in $expectedCrates) {
    $configuredVersion = [string]$compatibility.crates[$crate]
    if ($configuredVersion -cne [string]$compatibility.sdkVersion) {
        throw "Vendored SDK crate version differs from the SDK version: $crate"
    }
    $crateManifest = Join-Path $vendorRoot "$crate\Cargo.toml"
    $crateSource = Get-Content -LiteralPath $crateManifest -Raw
    $versionMatch = [regex]::Match($crateSource, '(?m)^version\s*=\s*"([^"]+)"\s*$')
    if (-not $versionMatch.Success -or
        $versionMatch.Groups[1].Value -cne $configuredVersion) {
        throw "Vendored SDK Cargo package version differs from the baseline: $crate"
    }
}

$dependencyChecks = @(
    @{
        Manifest = Join-Path $pluginRootPath 'rust\worker\Cargo.toml'
        Dependencies = @('veyrix-plugin-ipc', 'veyrix-plugin-protocol')
    },
    @{
        Manifest = Join-Path $vendorRoot 'veyrix-plugin-ipc\Cargo.toml'
        Dependencies = @('veyrix-plugin-protocol')
    }
)
foreach ($check in $dependencyChecks) {
    $manifestSource = Get-Content -LiteralPath $check.Manifest -Raw
    foreach ($dependency in $check.Dependencies) {
        $dependencyPattern = (
            '(?m)^{0}\s*=\s*\{{[^}}]*version\s*=\s*"={1}"[^}}]*' +
            'path\s*=\s*"[^"]+"[^}}]*\}}'
        ) -f [regex]::Escape($dependency), [regex]::Escape(
            [string]$compatibility.sdkVersion
        )
        if (-not [regex]::IsMatch($manifestSource, $dependencyPattern)) {
            throw "SDK dependency does not use the exact baseline version: $dependency"
        }
    }
}

$protocolSourcePath = Join-Path $vendorRoot 'veyrix-plugin-protocol\src\lib.rs'
$protocolSource = Get-Content -LiteralPath $protocolSourcePath -Raw
$protocolMatch = [regex]::Match(
    $protocolSource,
    'pub const PROTOCOL_VERSION: u16 = ([0-9]+);'
)
if (-not $protocolMatch.Success) {
    throw 'Vendored SDK wire protocol version is missing from source.'
}
if ([int]$compatibility.wireProtocolVersion -ne
    [int]$protocolMatch.Groups[1].Value) {
    throw 'Vendored SDK wire protocol version differs from source.'
}

$expected = [Collections.Generic.Dictionary[string, string]]::new(
    [StringComparer]::Ordinal
)
foreach ($line in Get-Content -LiteralPath $manifestPath) {
    $match = [regex]::Match($line, '^([0-9a-f]{64})  ([A-Za-z0-9._/-]+)$')
    if (-not $match.Success) {
        throw 'Vendored contract hash manifest contains an invalid line.'
    }
    $hash = $match.Groups[1].Value
    $relative = $match.Groups[2].Value
    if ($relative -match '(^|/)\.\.?(/|$)' -or $relative.Contains('\')) {
        throw "Vendored contract path is unsafe: $relative"
    }
    if ($expected.ContainsKey($relative)) {
        throw "Vendored contract path is duplicated: $relative"
    }
    $expected.Add($relative, $hash)
}
if ($expected.Count -eq 0) {
    throw 'Vendored contract hash manifest is empty.'
}

$actualFiles = Get-ChildItem -LiteralPath $vendorRoot -Recurse -File |
    Where-Object {
        $_.Name -notin @(
            'SDK_COMPATIBILITY.json',
            'SOURCE.md',
            'SOURCE.sha256'
        )
    } |
    ForEach-Object {
        [IO.Path]::GetRelativePath($vendorRoot, $_.FullName).Replace('\', '/')
    }
$actual = [Collections.Generic.HashSet[string]]::new(
    [string[]]@($actualFiles),
    [StringComparer]::Ordinal
)
if (-not $actual.SetEquals([string[]]@($expected.Keys))) {
    $missing = @($expected.Keys | Where-Object { -not $actual.Contains($_) })
    $extra = @($actual | Where-Object { -not $expected.ContainsKey($_) })
    throw "Vendored contract file set differs. Missing: $($missing -join ', '). Extra: $($extra -join ', ')."
}

foreach ($entry in $expected.GetEnumerator()) {
    $path = Join-Path $vendorRoot ($entry.Key.Replace('/', '\'))
    $digest = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($digest -cne $entry.Value) {
        throw "Vendored contract hash mismatch: $($entry.Key)"
    }
}

$normalizedDigestInput = (
    $expected.Keys |
        Sort-Object -CaseSensitive |
        ForEach-Object { "$($expected[$_])  $_`n" }
) -join ''
$digestBytes = [Text.Encoding]::UTF8.GetBytes($normalizedDigestInput)
$aggregateDigest = [Convert]::ToHexString(
    [Security.Cryptography.SHA256]::HashData($digestBytes)
).ToLowerInvariant()

$hostCompared = $false
if ($HostWorkspace) {
    $hostRoot = (Resolve-Path -LiteralPath $HostWorkspace).Path
    $hostCrates = Join-Path $hostRoot 'crates'
    foreach ($entry in $expected.GetEnumerator()) {
        $segments = $entry.Key.Split('/', 2)
        if ($segments.Count -ne 2) {
            throw "Vendored contract path lacks a crate and file component: $($entry.Key)"
        }
        $hostPath = Join-Path (Join-Path $hostCrates $segments[0]) $segments[1].Replace('/', '\')
        if (-not (Test-Path -LiteralPath $hostPath -PathType Leaf)) {
            throw "Host contract file is missing: $($segments[0])/$($segments[1])"
        }
        $hostDigest = (Get-FileHash -LiteralPath $hostPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($hostDigest -cne $entry.Value) {
            throw "Vendored contract differs from host checkout: $($entry.Key)"
        }
    }

    $hostFiles = foreach ($crate in @('veyrix-plugin-ipc', 'veyrix-plugin-protocol')) {
        $crateRoot = Join-Path $hostCrates $crate
        Get-ChildItem -LiteralPath $crateRoot -Recurse -File |
            ForEach-Object {
                "$crate/$([IO.Path]::GetRelativePath($crateRoot, $_.FullName).Replace('\', '/'))"
            }
    }
    $hostSet = [Collections.Generic.HashSet[string]]::new(
        [string[]]@($hostFiles),
        [StringComparer]::Ordinal
    )
    if (-not $hostSet.SetEquals([string[]]@($expected.Keys))) {
        throw 'Vendored contract file set differs from the host checkout.'
    }
    $hostCompared = $true
}

[ordered]@{
    status = 'ok'
    sdkVersion = [string]$compatibility.sdkVersion
    wireProtocolVersion = [int]$compatibility.wireProtocolVersion
    aggregateSha256 = $aggregateDigest
    exactCargoVersions = $true
    files = $expected.Count
    hostCompared = $hostCompared
} | ConvertTo-Json -Compress

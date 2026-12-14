[CmdletBinding()]
param(
    [string]$PluginRoot = (
        Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor'
    )
)

$ErrorActionPreference = 'Stop'

$pluginRootPath = (Resolve-Path -LiteralPath $PluginRoot).Path
$verifyScript = Join-Path $PSScriptRoot 'verify-vendor-snapshot.ps1'
$temporary = Join-Path (
    [IO.Path]::GetTempPath()
) "veyrix-sdk-snapshot-$([Guid]::NewGuid().ToString('N'))"
$baselineRoot = Join-Path $temporary 'baseline'
$baselineRust = Join-Path $baselineRoot 'rust'
New-Item -ItemType Directory -Path $baselineRust -Force | Out-Null
Copy-Item `
    -LiteralPath (Join-Path $pluginRootPath 'rust\vendor') `
    -Destination (Join-Path $baselineRust 'vendor') `
    -Recurse
New-Item `
    -ItemType Directory `
    -Path (Join-Path $baselineRust 'worker') `
    -Force | Out-Null
Copy-Item `
    -LiteralPath (Join-Path $pluginRootPath 'rust\worker\Cargo.toml') `
    -Destination (Join-Path $baselineRust 'worker\Cargo.toml')

function New-SnapshotCase([string]$Name) {
    $caseRoot = Join-Path $temporary $Name
    New-Item -ItemType Directory -Path $caseRoot -Force | Out-Null
    Copy-Item `
        -LiteralPath (Join-Path $baselineRoot 'rust') `
        -Destination (Join-Path $caseRoot 'rust') `
        -Recurse
    return $caseRoot
}

function Invoke-SnapshotVerification([string]$Root) {
    return & $verifyScript -PluginRoot $Root | ConvertFrom-Json
}

function Assert-SnapshotFailure(
    [string]$Root,
    [string]$ExpectedMessage
) {
    try {
        Invoke-SnapshotVerification $Root | Out-Null
    }
    catch {
        if ($_.Exception.Message -notmatch $ExpectedMessage) {
            throw "SDK snapshot failed with an unexpected error: $($_.Exception.Message)"
        }
        return
    }
    throw "SDK snapshot unexpectedly accepted an invalid case matching: $ExpectedMessage"
}

try {
    $baseline = Invoke-SnapshotVerification $baselineRoot
    if ($baseline.status -cne 'ok' -or
        $baseline.sdkVersion -cne '0.1.0' -or
        [int]$baseline.wireProtocolVersion -ne 1 -or
        [string]$baseline.aggregateSha256 -notmatch '^[0-9a-f]{64}$') {
        throw 'SDK snapshot baseline did not report the expected identity.'
    }

    $crateCase = New-SnapshotCase 'crate-version'
    $crateCompatibilityPath = Join-Path $crateCase (
        'rust\vendor\SDK_COMPATIBILITY.json'
    )
    $crateCompatibility = Get-Content -LiteralPath $crateCompatibilityPath -Raw |
        ConvertFrom-Json -AsHashtable
    $crateCompatibility.crates['veyrix-plugin-ipc'] = '0.1.1'
    $crateCompatibility |
        ConvertTo-Json -Depth 5 |
        Set-Content -LiteralPath $crateCompatibilityPath -Encoding utf8NoBOM
    Assert-SnapshotFailure $crateCase 'crate version differs'

    $protocolCase = New-SnapshotCase 'protocol-version'
    $protocolCompatibilityPath = Join-Path $protocolCase (
        'rust\vendor\SDK_COMPATIBILITY.json'
    )
    $protocolCompatibility = Get-Content -LiteralPath $protocolCompatibilityPath -Raw |
        ConvertFrom-Json -AsHashtable
    $protocolCompatibility.wireProtocolVersion = 2
    $protocolCompatibility |
        ConvertTo-Json -Depth 5 |
        Set-Content -LiteralPath $protocolCompatibilityPath -Encoding utf8NoBOM
    Assert-SnapshotFailure $protocolCase 'wire protocol version differs'

    $tamperCase = New-SnapshotCase 'file-tamper'
    Add-Content `
        -LiteralPath (Join-Path $tamperCase 'rust\vendor\veyrix-plugin-protocol\src\lib.rs') `
        -Value '// tampered' `
        -Encoding utf8NoBOM
    Assert-SnapshotFailure $tamperCase 'hash mismatch'

    $extraCase = New-SnapshotCase 'extra-file'
    Set-Content `
        -LiteralPath (Join-Path $extraCase 'rust\vendor\unexpected.txt') `
        -Value 'unexpected' `
        -Encoding utf8NoBOM
    Assert-SnapshotFailure $extraCase 'file set differs'

    $missingCase = New-SnapshotCase 'missing-file'
    Remove-Item -LiteralPath (
        Join-Path $missingCase 'rust\vendor\veyrix-plugin-ipc\src\error.rs'
    ) -Force
    Assert-SnapshotFailure $missingCase 'file set differs'

    $dependencyCase = New-SnapshotCase 'dependency-version'
    $workerManifestPath = Join-Path $dependencyCase 'rust\worker\Cargo.toml'
    $workerManifest = Get-Content -LiteralPath $workerManifestPath -Raw
    $workerManifest = $workerManifest.Replace(
        'version = "=0.1.0"',
        'version = "=0.1.1"'
    )
    Set-Content `
        -LiteralPath $workerManifestPath `
        -Value $workerManifest `
        -Encoding utf8NoBOM
    Assert-SnapshotFailure $dependencyCase 'exact baseline version'

    [ordered]@{
        status = 'ok'
        sdkVersion = [string]$baseline.sdkVersion
        wireProtocolVersion = [int]$baseline.wireProtocolVersion
        aggregateSha256 = [string]$baseline.aggregateSha256
        negativeCases = 6
        crateVersionMismatchRejected = $true
        protocolVersionMismatchRejected = $true
        fileTamperRejected = $true
        extraFileRejected = $true
        missingFileRejected = $true
        exactDependencyVersionRejected = $true
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

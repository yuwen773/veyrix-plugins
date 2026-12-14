[CmdletBinding()]
param(
    [string]$PluginRoot = (
        Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor'
    ),

    [Parameter(Mandatory)]
    [string]$Worker,

    [Parameter(Mandatory)]
    [string]$Collector,

    [Parameter(Mandatory)]
    [string]$SigningKey,

    [string]$KeyId = 'reproducibility-test-v1',
    [string]$MinHost = '0.4.0',
    [string]$MaxHostExclusive = '0.5.0'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$pluginRootPath = (Resolve-Path -LiteralPath $PluginRoot).Path
$buildScript = Join-Path $pluginRootPath 'build-vxp.ps1'
$temporary = Join-Path ([IO.Path]::GetTempPath()) "veyrix-vxp-repro-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $temporary -Force | Out-Null

try {
    $firstPath = Join-Path $temporary 'first.vxp'
    $secondPath = Join-Path $temporary 'second.vxp'
    $common = @{
        Worker = $Worker
        Collector = $Collector
        SigningKey = $SigningKey
        KeyId = $KeyId
        MinHost = $MinHost
        MaxHostExclusive = $MaxHostExclusive
    }
    $first = & $buildScript @common -Output $firstPath | ConvertFrom-Json
    $second = & $buildScript @common -Output $secondPath | ConvertFrom-Json
    if ($first.manifestSha256 -cne $second.manifestSha256) {
        throw 'Two package builds produced different manifest SHA-256 values.'
    }

    $archive = [IO.Compression.ZipFile]::OpenRead($firstPath)
    try {
        $names = @($archive.Entries | ForEach-Object FullName)
        if ($names.Count -lt 5) {
            throw 'Package contains too few entries for a reproducibility check.'
        }
        $sorted = @($names | Sort-Object -CaseSensitive)
        if (($names -join "`n") -cne ($sorted -join "`n")) {
            throw 'Package ZIP entries are not deterministically sorted.'
        }
        $unstable = @(
            $archive.Entries | Where-Object {
                $_.LastWriteTime.DateTime -ne [datetime]::new(1980, 1, 1, 0, 0, 0)
            }
        )
        if ($unstable.Count -ne 0) {
            throw 'Package ZIP entries do not use the fixed 1980-01-01 timestamp.'
        }
    }
    finally {
        $archive.Dispose()
    }

    [ordered]@{
        status = 'ok'
        manifestReproducible = $true
        manifestSha256 = $first.manifestSha256
        entries = $names.Count
        stableEntryOrder = $true
        stableEntryTimestamps = $true
        packageHashesDiffer = $first.sha256 -cne $second.sha256
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

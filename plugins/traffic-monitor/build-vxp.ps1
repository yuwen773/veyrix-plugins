[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Worker,

    [string]$Collector,

    [Parameter(Mandatory)]
    [string]$SigningKey,

    [Parameter(Mandatory)]
    [string]$KeyId,

    [Parameter(Mandatory)]
    [string]$MinHost,

    [string]$MaxHostExclusive = '0.5.0',
    [string]$Version = '',
    [string]$Output = '',
    [switch]$SkipCollector
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.Security.Cryptography

function Convert-SemVerParts([string]$Value) {
    $pattern = '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-((?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*))*))?$'
    $match = [regex]::Match($Value, $pattern)
    if (-not $match.Success) {
        throw "Invalid semantic version: $Value"
    }
    try {
        return [pscustomobject]@{
            Major = [uint64]$match.Groups[1].Value
            Minor = [uint64]$match.Groups[2].Value
            Patch = [uint64]$match.Groups[3].Value
            Prerelease = if ($match.Groups[4].Success) {
                $match.Groups[4].Value.Split('.')
            } else {
                $null
            }
        }
    }
    catch {
        throw "Semantic version component is out of range: $Value"
    }
}

function Compare-SemVer([object]$Left, [object]$Right) {
    foreach ($field in @('Major', 'Minor', 'Patch')) {
        if ($Left.$field -lt $Right.$field) {
            return -1
        }
        if ($Left.$field -gt $Right.$field) {
            return 1
        }
    }
    if ($null -eq $Left.Prerelease -and $null -eq $Right.Prerelease) {
        return 0
    }
    if ($null -eq $Left.Prerelease) {
        return 1
    }
    if ($null -eq $Right.Prerelease) {
        return -1
    }
    $count = [Math]::Min($Left.Prerelease.Count, $Right.Prerelease.Count)
    for ($index = 0; $index -lt $count; $index++) {
        $leftPart = $Left.Prerelease[$index]
        $rightPart = $Right.Prerelease[$index]
        $leftNumber = [uint64]0
        $rightNumber = [uint64]0
        $leftIsNumber = [uint64]::TryParse($leftPart, [ref]$leftNumber)
        $rightIsNumber = [uint64]::TryParse($rightPart, [ref]$rightNumber)
        if ($leftIsNumber -and $rightIsNumber) {
            if ($leftNumber -lt $rightNumber) {
                return -1
            }
            if ($leftNumber -gt $rightNumber) {
                return 1
            }
            continue
        }
        if ($leftIsNumber) {
            return -1
        }
        if ($rightIsNumber) {
            return 1
        }
        $comparison = [string]::CompareOrdinal($leftPart, $rightPart)
        if ($comparison -lt 0) {
            return -1
        }
        if ($comparison -gt 0) {
            return 1
        }
    }
    if ($Left.Prerelease.Count -lt $Right.Prerelease.Count) {
        return -1
    }
    if ($Left.Prerelease.Count -gt $Right.Prerelease.Count) {
        return 1
    }
    return 0
}

$root = $PSScriptRoot
$ui = Join-Path $root 'dist'
$metadataPath = Join-Path $root 'plugin.json'
$metadata = Get-Content -LiteralPath $metadataPath -Raw | ConvertFrom-Json
$packageMetadata = Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json
if (-not $Version) {
    $Version = [string]$metadata.version
}
if ($Version -ne [string]$metadata.version) {
    throw "Requested version $Version does not match plugin.json version $($metadata.version)."
}
if ([string]$packageMetadata.version -ne $Version) {
    throw "package.json version $($packageMetadata.version) does not match plugin.json version $Version."
}
if ($KeyId.Length -gt 100 -or $KeyId -cnotmatch '^[a-z0-9._-]*[a-z0-9]$') {
    throw 'Key ID must contain only lowercase letters, digits, dots, underscores and hyphens, and end with an alphanumeric character.'
}
$versionParts = Convert-SemVerParts $Version
$minimumHostParts = Convert-SemVerParts $MinHost
$maximumHostParts = Convert-SemVerParts $MaxHostExclusive
if ((Compare-SemVer $minimumHostParts $maximumHostParts) -ge 0) {
    throw 'Minimum host version must be lower than the excluded maximum host version.'
}
$workerPath = (Resolve-Path -LiteralPath $Worker).Path
$keyPath = (Resolve-Path -LiteralPath $SigningKey).Path
if (-not (Test-Path -LiteralPath (Join-Path $ui 'index.html') -PathType Leaf)) {
    throw "Plugin UI is not built at $ui. Run npm.cmd run build first."
}
if (-not $Output) {
    $Output = Join-Path $root "traffic-monitor-$Version-windows-x64.vxp"
}
$Output = [IO.Path]::GetFullPath($Output)
$temporary = Join-Path ([IO.Path]::GetTempPath()) "veyrix-vxp-$([Guid]::NewGuid().ToString('N'))"

function Get-Sha256Hex([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $digest = [Security.Cryptography.SHA256]::HashData($stream)
        return [Convert]::ToHexString($digest).ToLowerInvariant()
    }
    finally {
        $stream.Dispose()
    }
}

function Add-FileRecord(
    [Collections.Generic.List[object]]$Records,
    [string]$Source,
    [string]$PackagePath
) {
    if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
        throw "Plugin file is missing: $Source"
    }
    $info = Get-Item -LiteralPath $Source
    $Records.Add([ordered]@{
        path = $PackagePath
        bytes = [uint64]$info.Length
        sha256 = Get-Sha256Hex $Source
    })
}

try {
    New-Item -ItemType Directory -Path $temporary | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $temporary 'ui') | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $temporary 'bin') | Out-Null

    Get-ChildItem -LiteralPath $ui -Recurse -File | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($ui, $_.FullName).Replace('\', '/')
        $target = Join-Path (Join-Path $temporary 'ui') $relative
        New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
        Copy-Item -LiteralPath $_.FullName -Destination $target
    }
    Copy-Item -LiteralPath $workerPath -Destination (Join-Path $temporary 'bin/worker.exe')
    if (-not $SkipCollector) {
        if (-not $Collector) {
            throw 'Collector is required unless -SkipCollector is specified.'
        }
        $collectorPath = (Resolve-Path -LiteralPath $Collector).Path
        Copy-Item -LiteralPath $collectorPath -Destination (Join-Path $temporary 'bin/collector.exe')
    }

    $files = [Collections.Generic.List[object]]::new()
    Get-ChildItem -LiteralPath (Join-Path $temporary 'ui') -Recurse -File | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($temporary, $_.FullName).Replace('\', '/')
        Add-FileRecord $files $_.FullName $relative
    }
    Add-FileRecord $files (Join-Path $temporary 'bin/worker.exe') 'bin/worker.exe'
    if (-not $SkipCollector) {
        Add-FileRecord $files (Join-Path $temporary 'bin/collector.exe') 'bin/collector.exe'
    }
    $files = @($files | Sort-Object { $_.path })

    $entrypoints = [ordered]@{
        ui = 'ui/index.html'
        worker = 'bin/worker.exe'
    }
    $permissions = @($metadata.permissions)
    if (-not $SkipCollector) {
        $entrypoints.collector = 'bin/collector.exe'
        $permissions += 'windows_service'
    }

    $manifest = [ordered]@{
        schemaVersion = 1
        id = [string]$metadata.id
        version = $Version
        publisher = [ordered]@{
            id = [string]$metadata.publisher.id
            name = [string]$metadata.publisher.name
            keyId = $KeyId
        }
        compatibility = [ordered]@{
            minHost = $MinHost
            maxHostExclusive = $MaxHostExclusive
            minProtocol = [int]$metadata.compatibility.minProtocol
            maxProtocol = [int]$metadata.compatibility.maxProtocol
            platforms = @($metadata.compatibility.platforms)
        }
        entrypoints = $entrypoints
        runtime = $metadata.runtime
        permissions = $permissions
        contributes = @($metadata.contributes)
        files = $files
        data = $metadata.data
    }

    $payload = [Text.UTF8Encoding]::new($false, $true).GetBytes(
        ($manifest | ConvertTo-Json -Depth 12)
    )
    $payloadBase64 = [Convert]::ToBase64String($payload)
    $domain = [Text.Encoding]::UTF8.GetBytes("veyrix-plugin/manifest/v1`0")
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
        $ecdsa.ImportFromPem((Get-Content -LiteralPath $keyPath -Raw))
        $curve = $ecdsa.ExportParameters($false).Curve.Oid.Value
        if ($ecdsa.KeySize -ne 256 -or $curve -ne '1.2.840.10045.3.1.7') {
            throw 'Plugin signing key must be a P-256 ECDSA key.'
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

    $envelope = [ordered]@{
        key_id = $KeyId
        payload = $payloadBase64
        signature = [Convert]::ToHexString($signature).ToLowerInvariant()
    }
    $utf8 = [Text.UTF8Encoding]::new($false)
    [IO.File]::WriteAllBytes((Join-Path $temporary 'manifest.json'), $payload)
    [IO.File]::WriteAllText(
        (Join-Path $temporary 'manifest.sig'),
        ($envelope | ConvertTo-Json -Compress),
        $utf8
    )

    $outputDirectory = Split-Path -Parent $Output
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
    if (Test-Path -LiteralPath $Output) {
        Remove-Item -LiteralPath $Output -Force
    }
    $stream = [IO.File]::Open(
        $Output,
        [IO.FileMode]::CreateNew,
        [IO.FileAccess]::ReadWrite,
        [IO.FileShare]::None
    )
    try {
        $archive = [IO.Compression.ZipArchive]::new(
            $stream,
            [IO.Compression.ZipArchiveMode]::Create,
            $false,
            [Text.Encoding]::UTF8
        )
        try {
            $stableEntryTime = [DateTimeOffset]::new(
                1980,
                1,
                1,
                0,
                0,
                0,
                [TimeSpan]::Zero
            )
            $archiveFiles = Get-ChildItem -LiteralPath $temporary -Recurse -File |
                ForEach-Object {
                    [pscustomobject]@{
                        File = $_
                        Relative = [IO.Path]::GetRelativePath($temporary, $_.FullName).Replace('\', '/')
                    }
                } |
                Sort-Object -Property Relative -Culture ([Globalization.CultureInfo]::InvariantCulture)
            foreach ($archiveFile in $archiveFiles) {
                $entry = $archive.CreateEntry(
                    $archiveFile.Relative,
                    [IO.Compression.CompressionLevel]::Optimal
                )
                $entry.LastWriteTime = $stableEntryTime
                $target = $entry.Open()
                try {
                    $source = [IO.File]::OpenRead($archiveFile.File.FullName)
                    try {
                        $source.CopyTo($target)
                    }
                    finally {
                        $source.Dispose()
                    }
                }
                finally {
                    $target.Dispose()
                }
            }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }

    $outputInfo = Get-Item -LiteralPath $Output
    [ordered]@{
        package = $Output
        bytes = $outputInfo.Length
        sha256 = Get-Sha256Hex $Output
        manifestSha256 = Get-Sha256Hex (Join-Path $temporary 'manifest.json')
        keyId = $KeyId
        version = $Version
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

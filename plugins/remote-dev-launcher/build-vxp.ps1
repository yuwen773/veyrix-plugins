[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Worker,

    [Parameter(Mandatory)]
    [string]$WorkerSha256,

    [Parameter(Mandatory)]
    [string]$SigningKey,

    [Parameter(Mandatory)]
    [string]$KeyId,

    [Parameter(Mandatory)]
    [string]$MinHost,

    [string]$MaxHostExclusive = '0.5.0',
    [string]$Version = '0.1.0',
    [ValidateSet('supervised', 'foreground')]
    [string]$LaunchProfile = 'supervised',
    [string]$Output = ''
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.Security.Cryptography

$root = $PSScriptRoot
$ui = Join-Path $root 'ui'
$workerPath = (Resolve-Path -LiteralPath $Worker).Path
$keyPath = (Resolve-Path -LiteralPath $SigningKey).Path
if (-not (Test-Path -LiteralPath (Join-Path $ui 'index.html') -PathType Leaf)) {
    throw "Plugin UI is missing at $ui."
}
if (-not $Output) {
    $Output = Join-Path $root "remote-dev-launcher-$Version-windows-x64.vxp"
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

function Get-PeMachine([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $reader = [IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) {
            throw "Worker is not a PE executable: $Path"
        }
        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        $stream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) {
            throw "Worker has no PE header: $Path"
        }
        return $reader.ReadUInt16()
    }
    finally {
        $stream.Dispose()
    }
}

$profiles = @{
    # Supervised: the host may keep this plugin running in the background and
    # restore it at login.
    supervised = @{
        Mode = 'background'
        StartAtLogin = $true
        Permissions = @('storage_private', 'apps_launch_known', 'background_run')
    }
    # Foreground: plans are stored but no scheduler runs.
    foreground = @{
        Mode = 'on_demand'
        StartAtLogin = $false
        Permissions = @('storage_private', 'apps_launch_known')
    }
}
$profile = $profiles[$LaunchProfile]
if ($WorkerSha256 -notmatch '^[0-9a-fA-F]{64}$') {
    throw 'WorkerSha256 must be a 64-character SHA-256 hex digest.'
}
$actualWorkerSha256 = Get-Sha256Hex $workerPath
if ($actualWorkerSha256 -ne $WorkerSha256.ToLowerInvariant()) {
    throw "Worker SHA-256 does not match WorkerSha256: $actualWorkerSha256"
}
if ((Get-PeMachine $workerPath) -ne 0x8664) {
    throw 'Worker must be built for x86_64-pc-windows-msvc.'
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

    $index = Join-Path $temporary 'ui/index.html'
    $html = [IO.File]::ReadAllText($index)
    if (-not $html.Contains('<body>')) { throw 'Missing launcher runtime marker.' }
    [IO.File]::WriteAllText($index, $html.Replace('<body>', ('<body data-runtime="{0}">' -f $profile.Mode)))

    $files = [Collections.Generic.List[object]]::new()
    Get-ChildItem -LiteralPath (Join-Path $temporary 'ui') -Recurse -File | ForEach-Object {
        $relative = [IO.Path]::GetRelativePath($temporary, $_.FullName).Replace('\', '/')
        Add-FileRecord $files $_.FullName $relative
    }
    Add-FileRecord $files (Join-Path $temporary 'bin/worker.exe') 'bin/worker.exe'
    $files = @($files | Sort-Object { $_.path })

    $manifest = [ordered]@{
        schemaVersion = 2
        id = 'official.remote-dev-launcher'
        version = $Version
        publisher = [ordered]@{
            id = 'official.veyrix'
            name = 'Veyrix'
            keyId = $KeyId
        }
        compatibility = [ordered]@{
            minHost = $MinHost
            maxHostExclusive = $MaxHostExclusive
            minProtocol = 1
            maxProtocol = 1
            platforms = @(
                [ordered]@{
                    os = 'windows'
                    architecture = 'x86_64'
                }
            )
        }
        entrypoints = [ordered]@{
            ui = 'ui/index.html'
            worker = 'bin/worker.exe'
            collector = $null
        }
        runtime = [ordered]@{
            mode = $profile.Mode
            startAtLogin = $profile.StartAtLogin
            idleTimeoutSeconds = $null
        }
        knownApps = @('uu-remote', 't3-code')
        permissions = @($profile.Permissions)
        contributes = @(
            [ordered]@{
                kind = 'navigation'
                id = 'remote-dev'
                label = '远程开发启动器'
                page = 'remote-dev'
            }
        )
        files = $files
        data = [ordered]@{
            format = 1
            migrations = @()
        }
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
        if ($ecdsa.KeySize -ne 256) {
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
            [IO.Compression.ZipArchiveMode]::Create
        )
        try {
            Get-ChildItem -LiteralPath $temporary -Recurse -File | ForEach-Object {
                $relative = [IO.Path]::GetRelativePath($temporary, $_.FullName).Replace('\', '/')
                $entry = $archive.CreateEntry($relative, [IO.Compression.CompressionLevel]::Optimal)
                $sourceStream = [IO.File]::OpenRead($_.FullName)
                try {
                    $destinationStream = $entry.Open()
                    try {
                        $sourceStream.CopyTo($destinationStream)
                    }
                    finally {
                        $destinationStream.Dispose()
                    }
                }
                finally {
                    $sourceStream.Dispose()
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
    Write-Output $Output
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

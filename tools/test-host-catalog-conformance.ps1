[CmdletBinding()]
param(
    [string]$HostWorkspace = '',
    [string]$CargoTargetDirectory = ''
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$conformanceRoot = Join-Path $PSScriptRoot 'host-conformance'
$fixtureRoot = Join-Path $conformanceRoot 'fixtures'
$runnerSource = Join-Path $conformanceRoot 'src\main.rs'
$cargoTemplate = Join-Path $conformanceRoot 'Cargo.toml.template'
foreach ($requiredFixture in @(
    (Join-Path $fixtureRoot 'plugin.json'),
    $runnerSource,
    $cargoTemplate
)) {
    if (-not (Test-Path -LiteralPath $requiredFixture -PathType Leaf)) {
        throw "Host conformance fixture is missing: $requiredFixture"
    }
}

if (-not $HostWorkspace) {
    $HostWorkspace = $env:VEYRIX_HOST_WORKSPACE
}
if (-not $HostWorkspace) {
    throw 'Pass -HostWorkspace or set VEYRIX_HOST_WORKSPACE for host conformance.'
}
$hostWorkspace = (Resolve-Path -LiteralPath $HostWorkspace).Path
$hostCatalogCrate = Join-Path $hostWorkspace 'crates\veyrix-plugin-catalog'
$hostPackageCrate = Join-Path $hostWorkspace 'crates\veyrix-plugin-package'
$hostCatalog = Join-Path $hostCatalogCrate 'Cargo.toml'
$hostPackage = Join-Path $hostPackageCrate 'Cargo.toml'
if (-not (Test-Path -LiteralPath $hostCatalog -PathType Leaf) -or
    -not (Test-Path -LiteralPath $hostPackage -PathType Leaf)) {
    throw 'HostWorkspace does not contain the catalog and package crates.'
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

$temporary = Join-Path ([IO.Path]::GetTempPath()) "veyrix-catalog-host-$([Guid]::NewGuid().ToString('N'))"
$previousCargoTargetDirectory = $env:CARGO_TARGET_DIR
$previousRustupHome = $env:RUSTUP_HOME
try {
    $pluginRoot = Join-Path $temporary 'plugin'
    $output = Join-Path $temporary 'stable'
    New-Item -ItemType Directory -Path $pluginRoot -Force | Out-Null
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $metadataPath = Join-Path $pluginRoot 'plugin.json'
    Copy-Item -LiteralPath (Join-Path $fixtureRoot 'plugin.json') -Destination $metadataPath
    Copy-Item `
        -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor\build-vxp.ps1') `
        -Destination (Join-Path $pluginRoot 'build-vxp.ps1')
    Copy-Item `
        -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'plugins\traffic-monitor\package.json') `
        -Destination (Join-Path $pluginRoot 'package.json')

    $uiRoot = Join-Path $pluginRoot 'dist'
    New-Item -ItemType Directory -Path $uiRoot -Force | Out-Null
    [IO.File]::WriteAllText(
        (Join-Path $uiRoot 'index.html'),
        '<!doctype html><html><body>Veyrix host conformance</body></html>',
        [Text.UTF8Encoding]::new($false)
    )

    $ecdsa = [Security.Cryptography.ECDsa]::Create(
        [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    )
    try {
        $keyPath = Join-Path $temporary 'catalog-host-test.pem'
        [IO.File]::WriteAllText(
            $keyPath,
            $ecdsa.ExportPkcs8PrivateKeyPem(),
            [Text.UTF8Encoding]::new($false)
        )
        $public = $ecdsa.ExportParameters($false)
        $coordinates = [Convert]::ToHexString($public.Q.X + $public.Q.Y).ToLowerInvariant()
    }
    finally {
        $ecdsa.Dispose()
    }

    $packagePath = Join-Path $temporary 'traffic-monitor-1.0.0-windows-x64.vxp'
    $workerPath = Join-Path $temporary 'fixture-worker.exe'
    $collectorPath = Join-Path $temporary 'fixture-collector.exe'
    [IO.File]::WriteAllBytes($workerPath, [byte[]](0x4d, 0x5a, 0x90, 0x00))
    [IO.File]::WriteAllBytes($collectorPath, [byte[]](0x4d, 0x5a, 0x90, 0x00))
    & (Join-Path $pluginRoot 'build-vxp.ps1') `
        -Worker $workerPath `
        -Collector $collectorPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-host-test-v1' `
        -MinHost '0.4.0' `
        -MaxHostExclusive '0.5.0' `
        -Output $packagePath | Out-Null

    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $catalogPath = Join-Path $output 'catalog.json'
    & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $packagePath `
        -PluginMetadataPath $metadataPath `
        -Name '流量监控' `
        -Summary '查看应用流量' `
        -Description '宿主目录 conformance 测试插件。' `
        -Sequence 1 `
        -IssuedAtUnixSeconds $now `
        -ExpiresAtUnixSeconds ($now + 3600) `
        -OutputPath $catalogPath | Out-Null

    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-host-test-v1' `
        -OutputDirectory $output | Out-Null
    & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $output 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $coordinates `
        -ExpectedKeyId 'catalog-host-test-v1' | Out-Null

    $harnessRoot = Join-Path $temporary 'host-harness'
    $harnessSource = Join-Path $harnessRoot 'src'
    New-Item -ItemType Directory -Path $harnessSource -Force | Out-Null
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

    $env:VEYRIX_CATALOG_TEST_COORDINATES = $coordinates
    $env:CARGO_TARGET_DIR = $CargoTargetDirectory
    if (-not $env:RUSTUP_HOME -and
        (Test-Path -LiteralPath 'D:\Cache\veyrix\rustup' -PathType Container)) {
        $env:RUSTUP_HOME = 'D:\Cache\veyrix\rustup'
    }
    $PSNativeCommandUseErrorActionPreference = $false
    $catalogPathFull = [IO.Path]::GetFullPath($catalogPath)
    $signaturePathFull = [IO.Path]::GetFullPath((Join-Path $output 'catalog.sig'))
    $packagePathFull = [IO.Path]::GetFullPath($packagePath)
    $hostOutput = & cargo run `
        --quiet `
        --manifest-path (Join-Path $harnessRoot 'Cargo.toml') `
        --offline `
        -- $catalogPathFull `
        $signaturePathFull `
        $packagePathFull `
        $now `
        'catalog-host-test-v1' `
        'stable' 2>&1
    if ($LASTEXITCODE -ne 0) {
        $safeOutput = ($hostOutput | Out-String).Trim()
        $safeOutput = $safeOutput.Replace($coordinates, '<redacted-coordinates>')
        $safeOutput = $safeOutput.Replace($keyPath, '<redacted-key-path>')
        throw "Host detached catalog conformance failed to compile or verify: $safeOutput"
    }
    $expectedDigest = Get-Sha256Hex -Path $catalogPath
    $hostResult = ($hostOutput | Out-String).Trim()
    if ($hostResult -cne "stable 1 $expectedDigest package-verified manifest-match files=3") {
        throw 'Host package or detached catalog conformance returned an unexpected result.'
    }

    $originalCatalog = [IO.File]::ReadAllBytes($catalogPath)
    try {
        [IO.File]::WriteAllBytes($catalogPath, $originalCatalog + [byte[]](0x20))
        & cargo run `
            --quiet `
            --manifest-path (Join-Path $harnessRoot 'Cargo.toml') `
            --offline `
            --locked `
            -- $catalogPathFull `
            $signaturePathFull `
            $packagePathFull `
            $now `
            'catalog-host-test-v1' `
            'stable' 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) {
            throw 'Host detached catalog verifier accepted a tampered payload.'
        }
    }
    finally {
        [IO.File]::WriteAllBytes($catalogPath, $originalCatalog)
    }

    $originalPackage = [IO.File]::ReadAllBytes($packagePath)
    try {
        $archive = [IO.Compression.ZipFile]::Open($packagePath, [IO.Compression.ZipArchiveMode]::Update)
        try {
            $entry = $archive.GetEntry('ui/index.html')
            if ($null -eq $entry -or $entry.Length -lt 1) {
                throw 'Host conformance package lacks its UI fixture.'
            }
            $entryStream = $entry.Open()
            try {
                $byte = $entryStream.ReadByte()
                if ($byte -lt 0) {
                    throw 'Host conformance package UI fixture is empty.'
                }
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
        & cargo run `
            --quiet `
            --manifest-path (Join-Path $harnessRoot 'Cargo.toml') `
            --offline `
            --locked `
            -- $catalogPathFull `
            $signaturePathFull `
            $packagePathFull `
            $now `
            'catalog-host-test-v1' `
            'stable' 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) {
            throw 'Host package verifier accepted tampered package content.'
        }
    }
    finally {
        [IO.File]::WriteAllBytes($packagePath, $originalPackage)
    }

    [ordered]@{
        status = 'ok'
        hostDetachedOpen = $true
        hostPackageVerified = $true
        sequence = 1
        payloadDigestMatched = $true
        manifestMetadataMatched = $true
        catalogTamperRejected = $true
        packageTamperRejected = $true
        fixtureSource = 'tools/host-conformance'
        signingMaterialRedacted = (
            $hostResult.IndexOf($coordinates, [StringComparison]::Ordinal) -lt 0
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

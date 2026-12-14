[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$temporary = Join-Path ([IO.Path]::GetTempPath()) "veyrix-catalog-tools-$([Guid]::NewGuid().ToString('N'))"
$pluginRoot = Join-Path $temporary 'plugin'
$output = Join-Path $temporary 'stable'

function Assert-Throws {
    param(
        [Parameter(Mandatory)]
        [scriptblock]$Action,

        [Parameter(Mandatory)]
        [string]$Name
    )

    try {
        & $Action
    }
    catch {
        return
    }
    throw "$Name unexpectedly succeeded."
}

function Write-TestBundle {
    param(
        [Parameter(Mandatory)]
        [string]$Root,

        [Parameter(Mandatory)]
        [object]$Metadata,

        [Parameter(Mandatory)]
        [object]$Manifest
    )

    New-Item -ItemType Directory -Path $Root -Force | Out-Null
    $metadataPath = Join-Path $Root 'plugin.json'
    [IO.File]::WriteAllText(
        $metadataPath,
        (($Metadata | ConvertTo-Json -Depth 12) + "`n"),
        [Text.UTF8Encoding]::new($false)
    )
    $manifestBytes = [Text.UTF8Encoding]::new($false).GetBytes(
        ($Manifest | ConvertTo-Json -Depth 12)
    )
    $packagePath = Join-Path $Root "traffic-monitor-$($Manifest.version)-windows-x64.vxp"
    $stream = [IO.File]::Open($packagePath, [IO.FileMode]::CreateNew)
    try {
        $archive = [IO.Compression.ZipArchive]::new(
            $stream,
            [IO.Compression.ZipArchiveMode]::Create,
            $false
        )
        try {
            $entry = $archive.CreateEntry('manifest.json')
            $entryStream = $entry.Open()
            try {
                $entryStream.Write($manifestBytes)
            }
            finally {
                $entryStream.Dispose()
            }
            $entry = $archive.CreateEntry('manifest.sig')
            $entryStream = $entry.Open()
            try {
                $placeholder = [Text.UTF8Encoding]::new($false).GetBytes('{}')
                $entryStream.Write($placeholder)
            }
            finally {
                $entryStream.Dispose()
            }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }
    return [pscustomobject]@{
        MetadataPath = $metadataPath
        PackagePath = $packagePath
        Manifest = $Manifest
    }
}

try {
    New-Item -ItemType Directory -Path $pluginRoot -Force | Out-Null
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $metadata = [ordered]@{
        schemaVersion = 1
        id = 'official.traffic-monitor'
        version = '1.0.0'
        publisher = [ordered]@{
            id = 'official.veyrix'
            name = 'Veyrix'
        }
        compatibility = [ordered]@{
            minProtocol = 1
            maxProtocol = 1
            platforms = @(
                [ordered]@{
                    os = 'windows'
                    architecture = 'x86_64'
                }
            )
        }
        runtime = [ordered]@{
            mode = 'background'
            startAtLogin = $true
            idleTimeoutSeconds = $null
        }
        permissions = @('network_traffic_observe', 'background_run')
        contributes = @()
        data = [ordered]@{
            format = 1
            migrations = @()
        }
    }
    $metadataPath = Join-Path $pluginRoot 'plugin.json'
    [IO.File]::WriteAllText(
        $metadataPath,
        (($metadata | ConvertTo-Json -Depth 12) + "`n"),
        [Text.UTF8Encoding]::new($false)
    )
    $manifest = [ordered]@{
        schemaVersion = 1
        id = 'official.traffic-monitor'
        version = '1.0.0'
        publisher = [ordered]@{
            id = 'official.veyrix'
            name = 'Veyrix'
            keyId = 'catalog-test-v1'
        }
        compatibility = [ordered]@{
            minHost = '0.4.0'
            maxHostExclusive = '0.5.0'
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
            collector = 'bin/collector.exe'
        }
        permissions = @(
            'network_traffic_observe'
            'background_run'
            'windows_service'
        )
    }
    $manifestBytes = [Text.UTF8Encoding]::new($false).GetBytes(
        ($manifest | ConvertTo-Json -Depth 12)
    )
    $packagePath = Join-Path $temporary 'traffic-monitor-1.0.0-windows-x64.vxp'
    $stream = [IO.File]::Open($packagePath, [IO.FileMode]::CreateNew)
    try {
        $archive = [IO.Compression.ZipArchive]::new(
            $stream,
            [IO.Compression.ZipArchiveMode]::Create,
            $false
        )
        try {
            $entry = $archive.CreateEntry('manifest.json')
            $entryStream = $entry.Open()
            try {
                $entryStream.Write($manifestBytes)
            }
            finally {
                $entryStream.Dispose()
            }
            $entry = $archive.CreateEntry('manifest.sig')
            $entryStream = $entry.Open()
            try {
                $placeholder = [Text.UTF8Encoding]::new($false).GetBytes('{}')
                $entryStream.Write($placeholder)
            }
            finally {
                $entryStream.Dispose()
            }
        }
        finally {
            $archive.Dispose()
        }
    }
    finally {
        $stream.Dispose()
    }

    $catalogPath = Join-Path $output 'catalog.json'
    $generated = & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $packagePath `
        -PluginMetadataPath $metadataPath `
        -Name '流量监控' `
        -Summary '查看应用流量' `
        -Description '目录工具测试插件。' `
        -Sequence 1 `
        -OutputPath $catalogPath
    $generatedResult = $generated | ConvertFrom-Json
    if ($generatedResult.status -ne 'generated' -or
        -not $generatedResult.hostPackageVerificationRequired) {
        throw 'Catalog generation did not report success or the host verification gate.'
    }
    $preview = Read-StrictJson -Path $catalogPath
    $preview.plugins[0].id = 'official.remote-dev-launcher'
    $previewRelease = $preview.plugins[0].releases[0]
    $previewRelease.permissions = @('storage_private', 'apps_launch_known')
    $previewRelease | Add-Member -NotePropertyName knownApps -NotePropertyValue @('uu-remote', 't3-code')
    $checkPreview = {
        Assert-CatalogDocument -Catalog $preview -ExpectedChannel stable -NowUnixSeconds ([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())
    }
    Assert-Throws -Name 'Launcher in a v1 catalog' -Action $checkPreview
    $preview.schemaVersion = 2
    & $checkPreview
    $previewRelease.permissions += 'background_run'
    & $checkPreview
    $previewRelease.permissions[2] = 'windows_service'
    Assert-Throws -Name 'Launcher with an unrelated permission' -Action $checkPreview
    $previewRelease.permissions[2] = 'background_run'
    $previewRelease.knownApps += 'unknown'
    Assert-Throws -Name 'Launcher scope expansion' -Action $checkPreview

    $launcher = Read-StrictJson -Path (Join-Path $PSScriptRoot '../plugins/remote-dev-launcher/plugin.json')
    foreach ($profile in 'background', 'on_demand', 'mismatch') {
        $candidate = $manifest | ConvertTo-Json -Depth 12 | ConvertFrom-Json -AsHashtable
        $candidate.schemaVersion = 2
        $candidate.id = $launcher.id
        $candidate.version = $launcher.version
        $candidate.knownApps = $launcher.knownApps
        $candidate.entrypoints.collector = $null
        $candidate.permissions = @('storage_private', 'apps_launch_known')
        if ($profile -ne 'on_demand') { $candidate.permissions += 'background_run' }
        $candidate.runtime = @{
            mode = if ($profile -eq 'background') { 'background' } else { 'on_demand' }
            startAtLogin = $profile -eq 'background'
        }
        $bundle = Write-TestBundle -Root (Join-Path $temporary $profile) -Metadata $launcher -Manifest $candidate
        $generateLauncher = {
            & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
                -PackagePath $bundle.PackagePath -PluginMetadataPath $bundle.MetadataPath `
                -Name 'Launcher' -Summary 'Launcher' -Description 'Launcher' `
                -CatalogSchemaVersion 2 -Sequence 1 -OutputPath (Join-Path $temporary "$profile.json") | Out-Null
        }
        if ($profile -eq 'mismatch') {
            Assert-Throws -Name 'Launcher runtime and permission mismatch' -Action $generateLauncher
        } else {
            & $generateLauncher
        }
    }

    $generatedCatalog = Read-StrictJson -Path $catalogPath
    $generatedRelease = $generatedCatalog.plugins[0].releases[0]
    $packageInfo = Get-Item -LiteralPath $packagePath
    if ([uint64]$generatedRelease.packageBytes -ne [uint64]$packageInfo.Length -or
        [string]$generatedRelease.packageSha256 -cne (Get-Sha256Hex -Path $packagePath) -or
        [string]$generatedRelease.packageUrl -cne
            'https://github.com/yuwen773/veyrix-plugins/releases/download/traffic-monitor-v1.0.0/traffic-monitor-1.0.0-windows-x64.vxp') {
        throw 'Generated package URL, size or SHA-256 does not match the release artifact.'
    }
    $schemaPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'schemas/catalog-v1.schema.json'
    if (-not (Get-Content -LiteralPath $catalogPath -Raw |
        Test-Json -SchemaFile $schemaPath -ErrorAction SilentlyContinue)) {
        throw 'Generated catalog does not satisfy catalog-v1.schema.json.'
    }

    $ecdsa = [Security.Cryptography.ECDsa]::Create(
        [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    )
    try {
        $keyPath = Join-Path $temporary 'catalog-test-key.pem'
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

    $signed = & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-test-v1' `
        -OutputDirectory $output
    if (($signed | ConvertFrom-Json).status -ne 'signed') {
        throw 'Catalog signing did not report success.'
    }
    $verified = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $output 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $coordinates `
        -ExpectedKeyId 'catalog-test-v1'
    $verifiedObject = $verified | ConvertFrom-Json
    if ($verifiedObject.status -ne 'verified' -or $verifiedObject.sequence -ne 1) {
        throw 'Catalog verification did not report the expected catalog.'
    }
    if (($signed + $verified) -match [regex]::Escape($keyPath) -or
        ($signed + $verified) -match [regex]::Escape($coordinates)) {
        throw 'Catalog tool output exposed signing material.'
    }
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-test-v1' | Out-Null
    if (Test-Path -LiteralPath (Join-Path $output 'stable')) {
        throw 'Default signing output created a nested channel directory.'
    }

    $metadata2 = $metadata | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $metadata2.version = '1.0.1'
    $manifest2 = $manifest | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $manifest2.version = '1.0.1'
    $bundle2 = Write-TestBundle `
        -Root (Join-Path $temporary 'plugin-1.0.1') `
        -Metadata $metadata2 `
        -Manifest $manifest2
    $signedBeforeUpdate = [IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    $catalogBeforeUpdate = [IO.File]::ReadAllBytes($catalogPath)
    Assert-Throws -Name 'Signed catalog update without explicit replacement' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $catalogPath | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$catalogBeforeUpdate,
        [byte[]][IO.File]::ReadAllBytes($catalogPath)
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$signedBeforeUpdate,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    )) {
        throw 'Failed catalog generation changed the signed catalog pair.'
    }

    $updated = & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $bundle2.PackagePath `
        -PluginMetadataPath $bundle2.MetadataPath `
        -Name '流量监控' `
        -Summary '查看应用流量' `
        -Description '目录工具测试插件。' `
        -OutputPath $catalogPath `
        -ReplaceSignedCatalog
    if (($updated | ConvertFrom-Json).sequence -ne 2 -or
        (Test-Path -LiteralPath (Join-Path $output 'catalog.sig'))) {
        throw 'Catalog update did not increment the sequence or invalidate the old signature.'
    }
    $updatedCatalog = Read-StrictJson -Path $catalogPath
    if (@($updatedCatalog.plugins[0].releases).Count -ne 2 -or
        @($updatedCatalog.plugins[0].releases.version | Sort-Object) -join ',' -cne
            '1.0.0,1.0.1') {
        throw 'Catalog update did not preserve historical releases.'
    }
    if (Get-ChildItem -LiteralPath $output -Filter '*.stale' -File) {
        throw 'Catalog update left a stale signature backup.'
    }

    $catalogBeforeReject = [IO.File]::ReadAllBytes($catalogPath)
    Assert-Throws -Name 'Duplicate release without explicit replacement' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $catalogPath | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$catalogBeforeReject,
        [byte[]][IO.File]::ReadAllBytes($catalogPath)
    )) {
        throw 'Rejected duplicate release changed the catalog.'
    }

    $replaced = & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $bundle2.PackagePath `
        -PluginMetadataPath $bundle2.MetadataPath `
        -Name '流量监控' `
        -Summary '查看应用流量' `
        -Description '目录工具测试插件。' `
        -OutputPath $catalogPath `
        -ReplaceExistingVersion
    $replacedCatalog = Read-StrictJson -Path $catalogPath
    if (($replaced | ConvertFrom-Json).sequence -ne 3 -or
        @($replacedCatalog.plugins[0].releases).Count -ne 2 -or
        @($replacedCatalog.plugins[0].releases |
            Where-Object { $_.version -ceq '1.0.1' }).Count -ne 1) {
        throw 'Explicit release replacement did not preserve one release per version.'
    }

    Assert-Throws -Name 'Lower explicit sequence' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $catalogPath `
        -Sequence 1 `
        -ReplaceExistingVersion | Out-Null
    }

    $invalidTimePath = Join-Path $temporary 'invalid-time.json'
    Assert-Throws -Name 'Empty catalog time range' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $invalidTimePath `
            -Sequence 1 `
            -IssuedAtUnixSeconds 100 `
            -ExpiresAtUnixSeconds 100 | Out-Null
    }
    if (Test-Path -LiteralPath $invalidTimePath) {
        throw 'Invalid time input left a catalog file.'
    }

    $futureTime = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() + 3600
    Assert-Throws -Name 'Future catalog issue time' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $invalidTimePath `
            -Sequence 1 `
            -IssuedAtUnixSeconds $futureTime `
            -ExpiresAtUnixSeconds ($futureTime + 3600) | Out-Null
    }
    if (Test-Path -LiteralPath $invalidTimePath) {
        throw 'Future issue time left a catalog file.'
    }

    $overlongIssue = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - 10
    Assert-Throws -Name 'Overlong catalog lifetime input' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $invalidTimePath `
            -Sequence 1 `
            -IssuedAtUnixSeconds $overlongIssue `
            -ExpiresAtUnixSeconds ($overlongIssue + 604801) | Out-Null
    }
    if (Test-Path -LiteralPath $invalidTimePath) {
        throw 'Overlong catalog lifetime left a catalog file.'
    }

    Assert-Throws -Name 'Dot-segment release URL input' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $invalidTimePath `
            -Sequence 1 `
            -Repository 'owner/..' | Out-Null
    }
    if (Test-Path -LiteralPath $invalidTimePath) {
        throw 'Invalid release URL input left a catalog file.'
    }

    Assert-Throws -Name 'Missing first sequence' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $invalidTimePath | Out-Null
    }
    if (Test-Path -LiteralPath $invalidTimePath) {
        throw 'Missing first sequence left a catalog file.'
    }

    $mismatchOutput = Join-Path $temporary 'mismatch.json'
    $badPermissionsManifest = $manifest2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $badPermissionsManifest.version = '1.0.2'
    $badPermissionsManifest.permissions = @('network_traffic_observe', 'background_run')
    $badPermissionsBundle = Write-TestBundle `
        -Root (Join-Path $temporary 'bad-permissions') `
        -Metadata $metadata2 `
        -Manifest $badPermissionsManifest
    Assert-Throws -Name 'Collector permission mismatch' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $badPermissionsBundle.PackagePath `
            -PluginMetadataPath $badPermissionsBundle.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $mismatchOutput `
            -Sequence 1 | Out-Null
    }
    if (Test-Path -LiteralPath $mismatchOutput) {
        throw 'Permission mismatch left a catalog file.'
    }

    $badPublisherManifest = $manifest2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $badPublisherManifest.version = '1.0.2'
    $badPublisherManifest.publisher.name = 'Other publisher'
    $badPublisherBundle = Write-TestBundle `
        -Root (Join-Path $temporary 'bad-publisher') `
        -Metadata $metadata2 `
        -Manifest $badPublisherManifest
    Assert-Throws -Name 'Publisher name mismatch' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $badPublisherBundle.PackagePath `
            -PluginMetadataPath $badPublisherBundle.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $mismatchOutput `
            -Sequence 1 | Out-Null
    }
    if (Test-Path -LiteralPath $mismatchOutput) {
        throw 'Publisher name mismatch left a catalog file.'
    }

    $badPlatformMetadata = $metadata2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $badPlatformMetadata.version = '1.0.2'
    $badPlatformMetadata.compatibility.platforms = @(
        [pscustomobject]@{
            os = 'windows'
            architecture = 'aarch64'
        }
    )
    $badPlatformManifest = $manifest2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $badPlatformManifest.version = '1.0.2'
    $badPlatformBundle = Write-TestBundle `
        -Root (Join-Path $temporary 'bad-platform') `
        -Metadata $badPlatformMetadata `
        -Manifest $badPlatformManifest
    Assert-Throws -Name 'Source platform mismatch' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $badPlatformBundle.PackagePath `
            -PluginMetadataPath $badPlatformBundle.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $mismatchOutput `
            -Sequence 1 | Out-Null
    }
    if (Test-Path -LiteralPath $mismatchOutput) {
        throw 'Platform mismatch left a catalog file.'
    }

    $badHostManifest = $manifest2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $badHostManifest.version = '1.0.2'
    $badHostManifest.compatibility.minHost = '0.6.0'
    $badHostManifest.compatibility.maxHostExclusive = '0.5.0'
    $badHostBundle = Write-TestBundle `
        -Root (Join-Path $temporary 'bad-host-range') `
        -Metadata $metadata2 `
        -Manifest $badHostManifest
    Assert-Throws -Name 'Manifest host range mismatch' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $badHostBundle.PackagePath `
            -PluginMetadataPath $badHostBundle.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $mismatchOutput `
            -Sequence 1 | Out-Null
    }
    if (Test-Path -LiteralPath $mismatchOutput) {
        throw 'Invalid host range left a catalog file.'
    }

    $missingHostManifest = $manifest2 | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $missingHostManifest.version = '1.0.2'
    $missingHostManifest.compatibility.PSObject.Properties.Remove('minHost')
    $missingHostBundle = Write-TestBundle `
        -Root (Join-Path $temporary 'missing-host-range') `
        -Metadata $metadata2 `
        -Manifest $missingHostManifest
    Assert-Throws -Name 'Missing manifest host range' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $missingHostBundle.PackagePath `
            -PluginMetadataPath $missingHostBundle.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $mismatchOutput `
            -Sequence 1 | Out-Null
    }
    if (Test-Path -LiteralPath $mismatchOutput) {
        throw 'Missing manifest host range left a catalog file.'
    }

    $invalidKeyPath = Join-Path $temporary 'invalid-key.pem'
    [IO.File]::WriteAllText(
        $invalidKeyPath,
        'not a private key',
        [Text.UTF8Encoding]::new($false)
    )
    $catalogBeforeInvalidSign = [IO.File]::ReadAllBytes($catalogPath)
    Assert-Throws -Name 'Invalid signing key' -Action {
        & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
            -CatalogPath $catalogPath `
            -SigningKey $invalidKeyPath `
            -KeyId 'catalog-test-v1' `
            -OutputDirectory $output | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$catalogBeforeInvalidSign,
        [byte[]][IO.File]::ReadAllBytes($catalogPath)
    ) -or (Test-Path -LiteralPath (Join-Path $output 'catalog.sig'))) {
        throw 'Invalid signing key changed the catalog pair.'
    }

    $signed = & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-test-v1' `
        -OutputDirectory $output
    $verified = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $output 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $coordinates `
        -ExpectedKeyId 'catalog-test-v1'
    if (($verified | ConvertFrom-Json).sequence -ne 3) {
        throw 'Updated catalog did not verify at sequence three.'
    }
    $signedPairCatalog = [IO.File]::ReadAllBytes($catalogPath)
    $signedPairSignature = [IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    Assert-Throws -Name 'Invalid signing key with existing pair' -Action {
        & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
            -CatalogPath $catalogPath `
            -SigningKey $invalidKeyPath `
            -KeyId 'catalog-test-v1' `
            -OutputDirectory $output | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$signedPairCatalog,
        [byte[]][IO.File]::ReadAllBytes($catalogPath)
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$signedPairSignature,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    )) {
        throw 'Failed signing changed an existing catalog pair.'
    }
    Assert-Throws -Name 'Signed version replacement without catalog replacement' -Action {
        & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
            -PackagePath $bundle2.PackagePath `
            -PluginMetadataPath $bundle2.MetadataPath `
            -Name '流量监控' `
            -Summary '查看应用流量' `
            -Description '目录工具测试插件。' `
            -OutputPath $catalogPath `
            -ReplaceExistingVersion | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$signedPairCatalog,
        [byte[]][IO.File]::ReadAllBytes($catalogPath)
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$signedPairSignature,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    )) {
        throw 'Rejected signed replacement changed the catalog pair.'
    }
    $signedReplacement = & (Join-Path $PSScriptRoot 'generate-catalog.ps1') `
        -PackagePath $bundle2.PackagePath `
        -PluginMetadataPath $bundle2.MetadataPath `
        -Name '流量监控' `
        -Summary '查看应用流量' `
        -Description '目录工具测试插件。' `
        -OutputPath $catalogPath `
        -ReplaceExistingVersion `
        -ReplaceSignedCatalog
    if (($signedReplacement | ConvertFrom-Json).sequence -ne 4 -or
        (Test-Path -LiteralPath (Join-Path $output 'catalog.sig'))) {
        throw 'Signed version replacement did not require both explicit operations.'
    }
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $keyPath `
        -KeyId 'catalog-test-v1' `
        -OutputDirectory $output | Out-Null
    & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SignaturePath (Join-Path $output 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $coordinates `
        -ExpectedKeyId 'catalog-test-v1' | Out-Null

    $pairRoot = Join-Path $temporary 'pair-rollback'
    New-Item -ItemType Directory -Path $pairRoot -Force | Out-Null
    $pairFirst = Join-Path $pairRoot 'catalog.json'
    $pairSecondDirectory = Join-Path $pairRoot 'catalog.sig'
    New-Item -ItemType Directory -Path $pairSecondDirectory -Force | Out-Null
    $pairOriginal = [Text.UTF8Encoding]::new($false).GetBytes('original')
    [IO.File]::WriteAllBytes($pairFirst, $pairOriginal)
    Assert-Throws -Name 'Atomic pair rollback' -Action {
        Write-AtomicFilePair `
            -FirstPath $pairFirst `
            -FirstBytes ([Text.UTF8Encoding]::new($false).GetBytes('replacement')) `
            -SecondPath $pairSecondDirectory `
            -SecondBytes ([Text.UTF8Encoding]::new($false).GetBytes('replacement-sig'))
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$pairOriginal,
        [byte[]][IO.File]::ReadAllBytes($pairFirst)
    )) {
        throw 'Atomic pair helper did not restore the first file after failure.'
    }

    $catalogBytes = [IO.File]::ReadAllBytes($catalogPath)
    $signatureBytes = [IO.File]::ReadAllBytes((Join-Path $output 'catalog.sig'))
    try {
        [IO.File]::WriteAllBytes($catalogPath, $catalogBytes + [byte[]](0x20))
        Assert-Throws -Name 'Tampered catalog payload' -Action {
            & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
                -CatalogPath $catalogPath `
                -SignaturePath (Join-Path $output 'catalog.sig') `
                -ExpectedChannel stable `
                -PublicKeyCoordinatesHex $coordinates
        }
    }
    finally {
        [IO.File]::WriteAllBytes($catalogPath, $catalogBytes)
    }

    try {
        $envelope = Read-StrictJson -Path (Join-Path $output 'catalog.sig')
        $signature = [string]$envelope.signature
        $replacement = if ($signature.EndsWith('0')) { '1' } else { '0' }
        $envelope.signature = $signature.Substring(0, $signature.Length - 1) + $replacement
        $tamperedEnvelope = [Text.UTF8Encoding]::new($false).GetBytes(
            ($envelope | ConvertTo-Json -Compress)
        )
        [IO.File]::WriteAllBytes((Join-Path $output 'catalog.sig'), $tamperedEnvelope)
        Assert-Throws -Name 'Tampered catalog signature' -Action {
            & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
                -CatalogPath $catalogPath `
                -SignaturePath (Join-Path $output 'catalog.sig') `
                -ExpectedChannel stable `
                -PublicKeyCoordinatesHex $coordinates
        }
    }
    finally {
        [IO.File]::WriteAllBytes((Join-Path $output 'catalog.sig'), $signatureBytes)
    }

    Assert-Throws -Name 'Wrong catalog channel' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $catalogPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel beta `
            -PublicKeyCoordinatesHex $coordinates
    }

    $expiredCatalog = Read-StrictJson -Path $catalogPath
    $expiredCatalog.issuedAtUnixSeconds = 1
    $expiredCatalog.expiresAtUnixSeconds = 2
    $expiredPath = Join-Path $temporary 'expired.json'
    [IO.File]::WriteAllText(
        $expiredPath,
        ($expiredCatalog | ConvertTo-Json -Depth 20),
        [Text.UTF8Encoding]::new($false)
    )
    Assert-Throws -Name 'Expired catalog' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $expiredPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel stable `
            -PublicKeyCoordinatesHex $coordinates
    }

    $longLivedCatalog = Read-StrictJson -Path $catalogPath
    $longLivedCatalog.expiresAtUnixSeconds =
        [uint64]$longLivedCatalog.issuedAtUnixSeconds + 604801
    $longLivedPath = Join-Path $temporary 'long-lived.json'
    [IO.File]::WriteAllText(
        $longLivedPath,
        ($longLivedCatalog | ConvertTo-Json -Depth 20),
        [Text.UTF8Encoding]::new($false)
    )
    Assert-Throws -Name 'Overlong catalog lifetime' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $longLivedPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel stable `
            -PublicKeyCoordinatesHex $coordinates
    }

    $queryUrlCatalog = Read-StrictJson -Path $catalogPath
    $queryUrlCatalog.plugins[0].releases[0].packageUrl += '?download=1'
    $queryUrlPath = Join-Path $temporary 'query-url.json'
    [IO.File]::WriteAllText(
        $queryUrlPath,
        ($queryUrlCatalog | ConvertTo-Json -Depth 20),
        [Text.UTF8Encoding]::new($false)
    )
    Assert-Throws -Name 'Package URL query' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $queryUrlPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel stable `
            -PublicKeyCoordinatesHex $coordinates
    }

    $duplicatePluginCatalog = Read-StrictJson -Path $catalogPath
    $duplicatePluginCatalog.plugins =
        @($duplicatePluginCatalog.plugins) + @($duplicatePluginCatalog.plugins[0])
    $duplicatePluginPath = Join-Path $temporary 'duplicate-plugin.json'
    [IO.File]::WriteAllText(
        $duplicatePluginPath,
        ($duplicatePluginCatalog | ConvertTo-Json -Depth 20),
        [Text.UTF8Encoding]::new($false)
    )
    Assert-Throws -Name 'Duplicate plugin' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $duplicatePluginPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel stable `
            -PublicKeyCoordinatesHex $coordinates
    }

    $duplicatePropertyPath = Join-Path $temporary 'duplicate-property.json'
    $catalogText = [Text.UTF8Encoding]::new($false, $true).GetString($catalogBytes)
    $duplicatePropertyText = $catalogText.Replace(
        '"channel": "stable",',
        '"channel": "stable", "channel": "stable",'
    )
    if ($duplicatePropertyText -ceq $catalogText) {
        throw 'Could not construct the duplicate-property fixture.'
    }
    [IO.File]::WriteAllText(
        $duplicatePropertyPath,
        $duplicatePropertyText,
        [Text.UTF8Encoding]::new($false)
    )
    Assert-Throws -Name 'Duplicate JSON property' -Action {
        & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $duplicatePropertyPath `
            -SignaturePath (Join-Path $output 'catalog.sig') `
            -ExpectedChannel stable `
            -PublicKeyCoordinatesHex $coordinates
    }

    [ordered]@{
        status = 'ok'
        generated = $true
        packageMetadataDerived = $true
        schemaValidated = $true
        signed = $true
        verified = $true
        payloadTamperRejected = $true
        signatureTamperRejected = $true
        channelMismatchRejected = $true
        expiredRejected = $true
        overlongLifetimeRejected = $true
        queryUrlRejected = $true
        duplicatePluginRejected = $true
        duplicatePropertyRejected = $true
        historyPreserved = $true
        releaseReplacementGuarded = $true
        signedReplacementRequiresBothExplicitOperations = $true
        sequenceGuardRejected = $true
        missingFirstSequenceRejected = $true
        invalidTimeRejectedWithoutWrite = $true
        futureIssueTimeRejected = $true
        overlongLifetimeInputRejectedWithoutWrite = $true
        unsafeReleaseUrlInputRejected = $true
        manifestPermissionMismatchRejected = $true
        publisherNameMismatchRejected = $true
        sourcePlatformMismatchRejected = $true
        manifestHostRangeRejected = $true
        missingManifestHostRangeRejected = $true
        invalidKeyRejectedWithoutWrite = $true
        existingPairPreservedOnSignFailure = $true
        atomicPairRollback = $true
        signingMaterialRedacted = $true
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

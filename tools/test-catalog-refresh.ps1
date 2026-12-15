[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

$temporary = Join-Path ([IO.Path]::GetTempPath()) "veyrix-catalog-refresh-test-$([Guid]::NewGuid().ToString('N'))"
$utf8 = [Text.UTF8Encoding]::new($false)

function Assert-Throws {
    param(
        [Parameter(Mandatory)]
        [scriptblock]$Action,

        [Parameter(Mandatory)]
        [string]$Name,

        [string]$ExpectedPattern = ''
    )

    $script:lastThrownMessage = ''
    try {
        & $Action
    }
    catch {
        $script:lastThrownMessage = $_.Exception.Message
        if ($ExpectedPattern -and
            $_.Exception.Message -notmatch $ExpectedPattern) {
            throw "$Name failed for an unexpected reason: $($_.Exception.Message)"
        }
        return
    }
    throw "$Name unexpectedly succeeded."
}

function Assert-NoSigningMaterial {
    param(
        [string]$Text,

        [Parameter(Mandatory)]
        [string]$SigningKey
    )

    if ($Text -match [regex]::Escape($SigningKey) -or
        $Text -match 'BEGIN (?:EC |RSA )?PRIVATE KEY') {
        throw 'Refresh diagnostics disclosed signing material.'
    }
}

function New-TestSigningMaterial {
    param(
        [Parameter(Mandatory)]
        [string]$Directory,

        [Parameter(Mandatory)]
        [string]$Name
    )

    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    $ecdsa = [Security.Cryptography.ECDsa]::Create(
        [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    )
    try {
        $keyPath = Join-Path $Directory "$Name.pem"
        [IO.File]::WriteAllText(
            $keyPath,
            $ecdsa.ExportPkcs8PrivateKeyPem(),
            $utf8
        )
        $coordinates = Get-EcdsaPublicCoordinatesHex -Ecdsa $ecdsa
    }
    finally {
        $ecdsa.Dispose()
    }
    return [pscustomobject]@{
        KeyPath = $keyPath
        Coordinates = $coordinates
    }
}

function New-TestCatalogPair {
    param(
        [Parameter(Mandatory)]
        [string]$Root,

        [Parameter(Mandatory)]
        [string]$SigningKey,

        [Parameter(Mandatory)]
        [string]$KeyId,

        [uint64]$Sequence = 1,

        [ValidateSet('stable', 'beta')]
        [string]$Channel = 'stable',

        [string]$Description = 'Café / 流量监控 refresh fixture'
    )

    New-Item -ItemType Directory -Path $Root -Force | Out-Null
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $issued = [uint64]($now - 60)
    $expires = [uint64]($now + 3600)
    $catalogText = @"
{
  "schemaVersion":  1,
  "channel":  "$Channel",
  "sequence":   $Sequence,
  "issuedAtUnixSeconds":   $issued,
  "expiresAtUnixSeconds":   $expires,
  "publisher": {
    "id": "official.veyrix",
    "keyId": "$KeyId"
  },
  "plugins": [
    {
      "id": "official.traffic-monitor",
      "name": "流量监控",
      "summary": "查看应用流量",
      "description": "$Description",
      "minimumVersion": "1.0.0",
      "blockedVersions": ["1.0.1"],
      "releases": [
        {
          "version": "1.0.0",
          "availability": "available",
          "compatibility": {
            "minHost": "0.4.0",
            "maxHostExclusive": "0.5.0",
            "minProtocol": 1,
            "maxProtocol": 1,
            "platforms": [{"os": "windows", "architecture": "x86_64"}]
          },
          "permissions": ["network_traffic_observe", "background_run", "windows_service"],
          "packageUrl": "https://github.com/yuwen773/veyrix-plugins/releases/download/traffic-monitor-v1.0.0/traffic-monitor-1.0.0-windows-x64.vxp",
          "packageBytes": 1215951,
          "packageSha256": "9c66b80e942628a18abfed5b8eff252765c3b70a2d05ad0590bc3ef57b472070"
        },
        {
          "version": "0.9.0",
          "availability": "delisted",
          "compatibility": {
            "minHost": "0.4.0",
            "maxHostExclusive": "0.5.0",
            "minProtocol": 1,
            "maxProtocol": 1,
            "platforms": [{"os": "windows", "architecture": "x86_64"}]
          },
          "permissions": ["network_traffic_observe"],
          "packageUrl": "https://github.com/yuwen773/veyrix-plugins/releases/download/traffic-monitor-v0.9.0/traffic-monitor-0.9.0-windows-x64.vxp",
          "packageBytes": 100,
          "packageSha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        }
      ]
    },
    {
      "id": "official.sample",
      "name": "示例插件",
      "summary": "用于目录刷新测试",
      "description": "保留空 release 与空 blocked 列表。",
      "minimumVersion": "1.0.0",
      "blockedVersions": [],
      "releases": []
    }
  ]
}
"@
    $catalogPath = Join-Path $Root 'catalog.json'
    [IO.File]::WriteAllText($catalogPath, $catalogText, $utf8)
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $catalogPath `
        -SigningKey $SigningKey `
        -KeyId $KeyId `
        -OutputDirectory $Root | Out-Null
    return [pscustomobject]@{
        CatalogPath = $catalogPath
        SignaturePath = Join-Path $Root 'catalog.sig'
        CatalogText = $catalogText
    }
}

function Get-ExpectedRefreshedText {
    param(
        [Parameter(Mandatory)]
        [string]$CatalogText,

        [Parameter(Mandatory)]
        [uint64]$Sequence,

        [Parameter(Mandatory)]
        [uint64]$IssuedAtUnixSeconds,

        [Parameter(Mandatory)]
        [uint64]$ExpiresAtUnixSeconds
    )

    $result = [regex]::Replace(
        $CatalogText,
        '(?m)^([ \t]*"sequence"[ \t]*:[ \t]*)[0-9]+(?=[ \t]*,)',
        ('${1}' + [string]$Sequence)
    )
    $result = [regex]::Replace(
        $result,
        '(?m)^([ \t]*"issuedAtUnixSeconds"[ \t]*:[ \t]*)[0-9]+(?=[ \t]*,)',
        ('${1}' + [string]$IssuedAtUnixSeconds)
    )
    $result = [regex]::Replace(
        $result,
        '(?m)^([ \t]*"expiresAtUnixSeconds"[ \t]*:[ \t]*)[0-9]+(?=[ \t]*,)',
        ('${1}' + [string]$ExpiresAtUnixSeconds)
    )
    return $result
}

function Copy-TestPair {
    param(
        [Parameter(Mandatory)]
        [string]$Source,

        [Parameter(Mandatory)]
        [string]$Destination
    )

    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $Source 'catalog.json') -Destination $Destination
    Copy-Item -LiteralPath (Join-Path $Source 'catalog.sig') -Destination $Destination
}

function Copy-RefreshTools {
    param(
        [Parameter(Mandatory)]
        [string]$Destination
    )

    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    foreach ($tool in @(
        'catalog-common.ps1'
        'refresh-catalog.ps1'
        'sign-catalog.ps1'
        'verify-catalog.ps1'
    )) {
        Copy-Item `
            -LiteralPath (Join-Path $PSScriptRoot $tool) `
            -Destination (Join-Path $Destination $tool)
    }
}

function New-OutputSentinels {
    param(
        [Parameter(Mandatory)]
        [string]$Directory
    )

    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    $catalogBytes = $utf8.GetBytes('existing-catalog')
    $signatureBytes = $utf8.GetBytes('existing-signature')
    [IO.File]::WriteAllBytes((Join-Path $Directory 'catalog.json'), $catalogBytes)
    [IO.File]::WriteAllBytes((Join-Path $Directory 'catalog.sig'), $signatureBytes)
    return [pscustomobject]@{
        CatalogBytes = $catalogBytes
        SignatureBytes = $signatureBytes
    }
}

function Assert-OutputSentinels {
    param(
        [Parameter(Mandatory)]
        [string]$Directory,

        [Parameter(Mandatory)]
        [object]$Expected
    )

    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$Expected.CatalogBytes,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $Directory 'catalog.json'))
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$Expected.SignatureBytes,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $Directory 'catalog.sig'))
    )) {
        throw 'A rejected refresh changed the existing output pair.'
    }
}

function Assert-RefreshRejected {
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [object]$Pair,

        [Parameter(Mandatory)]
        [string]$ExpectedChannel,

        [Parameter(Mandatory)]
        [string]$ExpectedKeyId,

        [Parameter(Mandatory)]
        [string]$Coordinates,

        [Parameter(Mandatory)]
        [string]$SigningKey,

        [Parameter(Mandatory)]
        [string]$OutputDirectory,

        [Parameter(Mandatory)]
        [string]$ExpectedPattern,

        [uint64]$IssuedAtUnixSeconds = 0,

        [uint64]$ExpiresAtUnixSeconds = 0
    )

    $sentinels = New-OutputSentinels -Directory $OutputDirectory
    Assert-Throws -Name $Name -ExpectedPattern $ExpectedPattern -Action {
        & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
            -CatalogPath $Pair.CatalogPath `
            -SignaturePath $Pair.SignaturePath `
            -ExpectedChannel $ExpectedChannel `
            -ExpectedKeyId $ExpectedKeyId `
            -PublicKeyCoordinatesHex $Coordinates `
            -SigningKey $SigningKey `
            -OutputDirectory $OutputDirectory `
            -IssuedAtUnixSeconds $IssuedAtUnixSeconds `
            -ExpiresAtUnixSeconds $ExpiresAtUnixSeconds | Out-Null
    }
    Assert-OutputSentinels -Directory $OutputDirectory -Expected $sentinels
    Assert-NoSigningMaterial `
        -Text $script:lastThrownMessage `
        -SigningKey $SigningKey
}

function Assert-ExistingTargetRefreshRejected {
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [object]$Pair,

        [Parameter(Mandatory)]
        [object]$TargetPair,

        [Parameter(Mandatory)]
        [string]$ExpectedChannel,

        [Parameter(Mandatory)]
        [string]$ExpectedKeyId,

        [Parameter(Mandatory)]
        [string]$Coordinates,

        [Parameter(Mandatory)]
        [string]$SigningKey,

        [Parameter(Mandatory)]
        [string]$ExpectedPattern
    )

    $targetCatalogBefore = [IO.File]::ReadAllBytes($TargetPair.CatalogPath)
    $targetSignatureBefore = [IO.File]::ReadAllBytes($TargetPair.SignaturePath)
    Assert-Throws -Name $Name -ExpectedPattern $ExpectedPattern -Action {
        & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
            -CatalogPath $Pair.CatalogPath `
            -SignaturePath $Pair.SignaturePath `
            -ExpectedChannel $ExpectedChannel `
            -ExpectedKeyId $ExpectedKeyId `
            -PublicKeyCoordinatesHex $Coordinates `
            -SigningKey $SigningKey `
            -OutputDirectory (Split-Path -Parent $TargetPair.CatalogPath) |
            Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$targetCatalogBefore,
        [byte[]][IO.File]::ReadAllBytes($TargetPair.CatalogPath)
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$targetSignatureBefore,
        [byte[]][IO.File]::ReadAllBytes($TargetPair.SignaturePath)
    )) {
        throw 'A rejected existing-target refresh changed the target pair.'
    }
    Assert-NoSigningMaterial `
        -Text $script:lastThrownMessage `
        -SigningKey $SigningKey
}

try {
    $sourceRoot = Join-Path $temporary 'source'
    $primary = New-TestSigningMaterial `
        -Directory (Join-Path $temporary 'keys') `
        -Name 'primary'
    $secondary = New-TestSigningMaterial `
        -Directory (Join-Path $temporary 'keys') `
        -Name 'secondary'
    $keyId = 'catalog-refresh-test-v1'
    $pair = New-TestCatalogPair `
        -Root $sourceRoot `
        -SigningKey $primary.KeyPath `
        -KeyId $keyId

    $sourceCatalogBefore = [IO.File]::ReadAllBytes($pair.CatalogPath)
    $sourceSignatureBefore = [IO.File]::ReadAllBytes($pair.SignaturePath)

    $normalOutput = Join-Path $temporary 'normal-output'
    $normalIssued = [uint64][DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $normalExpires = $normalIssued + [uint64](2 * 24 * 60 * 60)
    $normalResult = & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
        -CatalogPath $pair.CatalogPath `
        -SignaturePath $pair.SignaturePath `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -IssuedAtUnixSeconds $normalIssued `
        -ExpiresAtUnixSeconds $normalExpires `
        -OutputDirectory $normalOutput
    $normal = $normalResult | ConvertFrom-Json
    if ($normal.status -cne 'refreshed' -or
        [uint64]$normal.previousSequence -ne 1 -or
        [uint64]$normal.sequence -ne 2 -or
        [uint64]$normal.issuedAtUnixSeconds -ne $normalIssued -or
        [uint64]$normal.expiresAtUnixSeconds -ne $normalExpires -or
        -not $normal.releasesPreserved -or
        -not $normal.immutablePayloadPreserved -or
        -not $normal.atomicPairPublished -or
        -not $normal.finalVerificationPassed) {
        throw 'Normal catalog refresh did not report the expected sequence and preservation fields.'
    }

    $normalCatalogPath = Join-Path $normalOutput 'catalog.json'
    $normalSignaturePath = Join-Path $normalOutput 'catalog.sig'
    $expectedText = Get-ExpectedRefreshedText `
        -CatalogText $pair.CatalogText `
        -Sequence 2 `
        -IssuedAtUnixSeconds $normalIssued `
        -ExpiresAtUnixSeconds $normalExpires
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$utf8.GetBytes($expectedText),
        [byte[]][IO.File]::ReadAllBytes($normalCatalogPath)
    )) {
        throw 'Refresh changed bytes outside the three permitted integer tokens.'
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$sourceCatalogBefore,
        [byte[]][IO.File]::ReadAllBytes($pair.CatalogPath)
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$sourceSignatureBefore,
        [byte[]][IO.File]::ReadAllBytes($pair.SignaturePath)
    )) {
        throw 'Separate-output refresh changed the source pair.'
    }
    if ([Linq.Enumerable]::SequenceEqual(
        [byte[]]$sourceSignatureBefore,
        [byte[]][IO.File]::ReadAllBytes($normalSignaturePath)
    )) {
        throw 'Refresh reused the previous catalog signature.'
    }
    & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $normalCatalogPath `
        -SignaturePath $normalSignaturePath `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -ExpectedKeyId $keyId | Out-Null
    if ($normal.catalogSha256 -cne (Get-Sha256Hex -Path $normalCatalogPath) -or
        $normal.signatureSha256 -cne (Get-Sha256Hex -Path $normalSignaturePath)) {
        throw 'Refresh output hashes do not match the published files.'
    }
    if ($normalResult -match [regex]::Escape($primary.KeyPath) -or
        $normalResult -match 'BEGIN (?:EC |RSA )?PRIVATE KEY') {
        throw 'Refresh output leaked signing material.'
    }

    $inPlaceIssued = [uint64][DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $inPlaceExpires = $inPlaceIssued + [uint64](3 * 24 * 60 * 60)
    $inPlaceResult = & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
        -CatalogPath $normalCatalogPath `
        -SignaturePath $normalSignaturePath `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -IssuedAtUnixSeconds $inPlaceIssued `
        -ExpiresAtUnixSeconds $inPlaceExpires
    $inPlace = $inPlaceResult | ConvertFrom-Json
    $inPlaceExpectedText = Get-ExpectedRefreshedText `
        -CatalogText $expectedText `
        -Sequence 3 `
        -IssuedAtUnixSeconds $inPlaceIssued `
        -ExpiresAtUnixSeconds $inPlaceExpires
    if ([uint64]$inPlace.sequence -ne 3 -or
        -not [Linq.Enumerable]::SequenceEqual(
            [byte[]]$utf8.GetBytes($inPlaceExpectedText),
            [byte[]][IO.File]::ReadAllBytes($normalCatalogPath)
        )) {
        throw 'Default in-place refresh did not preserve immutable payload bytes.'
    }

    $compactRoot = Join-Path $temporary 'compact-source'
    New-Item -ItemType Directory -Path $compactRoot -Force | Out-Null
    $compactCatalog = ConvertFrom-StrictJsonBytes -Bytes $sourceCatalogBefore
    $compactOriginalIssued = [uint64]$compactCatalog.issuedAtUnixSeconds
    $compactOriginalExpires = [uint64]$compactCatalog.expiresAtUnixSeconds
    $compactIssued = [uint64][DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $compactExpires = $compactIssued + [uint64](2 * 24 * 60 * 60)
    $compactCatalog.issuedAtUnixSeconds = $compactIssued
    $compactCatalog.expiresAtUnixSeconds = $compactExpires
    $compactText = $compactCatalog | ConvertTo-Json -Depth 20 -Compress
    $compactCatalogPath = Join-Path $compactRoot 'catalog.json'
    [IO.File]::WriteAllText($compactCatalogPath, $compactText, $utf8)
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $compactCatalogPath `
        -SigningKey $primary.KeyPath `
        -KeyId $keyId `
        -OutputDirectory $compactRoot | Out-Null
    $compactOutput = Join-Path $temporary 'compact-output'
    $compactResult = & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
        -CatalogPath $compactCatalogPath `
        -SignaturePath (Join-Path $compactRoot 'catalog.sig') `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -IssuedAtUnixSeconds $compactIssued `
        -ExpiresAtUnixSeconds $compactExpires `
        -OutputDirectory $compactOutput | ConvertFrom-Json
    $compactExpectedText = $compactText.Replace(
        '"sequence":1',
        '"sequence":2'
    ).Replace(
        "`"issuedAtUnixSeconds`":$compactOriginalIssued",
        "`"issuedAtUnixSeconds`":$compactIssued"
    ).Replace(
        "`"expiresAtUnixSeconds`":$compactOriginalExpires",
        "`"expiresAtUnixSeconds`":$compactExpires"
    )
    if ([uint64]$compactResult.sequence -ne 2 -or
        -not [Linq.Enumerable]::SequenceEqual(
            [byte[]]$utf8.GetBytes($compactExpectedText),
            [byte[]][IO.File]::ReadAllBytes(
                (Join-Path $compactOutput 'catalog.json')
            )
        )) {
        throw 'Compact JSON refresh did not preserve unmodified bytes.'
    }

    $lockedOutput = Join-Path $temporary 'locked-output'
    New-Item -ItemType Directory -Path $lockedOutput -Force | Out-Null
    $lockPath = Join-Path $lockedOutput '.catalog-refresh.lock'
    $lockReady = Join-Path $temporary 'lock-ready'
    $lockRelease = Join-Path $temporary 'lock-release'
    $lockHolder = Start-Job -ScriptBlock {
        param($Path, $ReadyPath, $ReleasePath)
        $stream = [IO.FileStream]::new(
            $Path,
            [IO.FileMode]::CreateNew,
            [IO.FileAccess]::ReadWrite,
            [IO.FileShare]::None,
            1,
            [IO.FileOptions]::DeleteOnClose
        )
        try {
            [IO.File]::WriteAllText($ReadyPath, 'ready')
            while (-not (Test-Path -LiteralPath $ReleasePath)) {
                Start-Sleep -Milliseconds 20
            }
        }
        finally {
            $stream.Dispose()
        }
    } -ArgumentList $lockPath, $lockReady, $lockRelease
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while (-not (Test-Path -LiteralPath $lockReady) -and
            [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 20
        }
        if (-not (Test-Path -LiteralPath $lockReady)) {
            throw 'Concurrent catalog refresh lock holder did not become ready.'
        }
        $lockedAlias = $lockedOutput + [IO.Path]::DirectorySeparatorChar
        Assert-Throws `
            -Name 'Concurrent catalog refresh' `
            -ExpectedPattern 'Another catalog refresh is already using the output directory' `
            -Action {
                & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
                    -CatalogPath $pair.CatalogPath `
                    -SignaturePath $pair.SignaturePath `
                    -ExpectedChannel stable `
                    -ExpectedKeyId $keyId `
                    -PublicKeyCoordinatesHex $primary.Coordinates `
                    -SigningKey $primary.KeyPath `
                    -OutputDirectory $lockedAlias | Out-Null
            }
        if ((Test-Path -LiteralPath (Join-Path $lockedOutput 'catalog.json')) -or
            (Test-Path -LiteralPath (Join-Path $lockedOutput 'catalog.sig'))) {
            throw 'Concurrent catalog refresh wrote output files.'
        }
    }
    finally {
        [IO.File]::WriteAllText($lockRelease, 'release')
        Wait-Job -Job $lockHolder -Timeout 5 | Out-Null
        Remove-Job -Job $lockHolder -Force
    }

    $corruptCatalogRoot = Join-Path $temporary 'corrupt-catalog'
    Copy-TestPair -Source $sourceRoot -Destination $corruptCatalogRoot
    $corruptCatalogPath = Join-Path $corruptCatalogRoot 'catalog.json'
    $corruptCatalog = [IO.File]::ReadAllText($corruptCatalogPath)
    [IO.File]::WriteAllText(
        $corruptCatalogPath,
        $corruptCatalog.Replace('流量监控', '流量监控被篡改'),
        $utf8
    )
    Assert-RefreshRejected `
        -Name 'Corrupt existing catalog' `
        -Pair ([pscustomobject]@{
            CatalogPath = $corruptCatalogPath
            SignaturePath = Join-Path $corruptCatalogRoot 'catalog.sig'
        }) `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-corrupt-catalog') `
        -ExpectedPattern 'Signature payload does not match catalog.json byte-for-byte'

    $corruptSignatureRoot = Join-Path $temporary 'corrupt-signature'
    Copy-TestPair -Source $sourceRoot -Destination $corruptSignatureRoot
    $corruptSignaturePath = Join-Path $corruptSignatureRoot 'catalog.sig'
    $signatureEnvelope = Read-StrictJson -Path $corruptSignaturePath
    $signatureHex = [string]$signatureEnvelope.signature
    $replacement = if ($signatureHex.EndsWith('0')) { '1' } else { '0' }
    $signatureEnvelope.signature =
        $signatureHex.Substring(0, $signatureHex.Length - 1) + $replacement
    [IO.File]::WriteAllBytes(
        $corruptSignaturePath,
        $utf8.GetBytes(($signatureEnvelope | ConvertTo-Json -Compress))
    )
    Assert-RefreshRejected `
        -Name 'Corrupt existing signature' `
        -Pair ([pscustomobject]@{
            CatalogPath = Join-Path $corruptSignatureRoot 'catalog.json'
            SignaturePath = $corruptSignaturePath
        }) `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-corrupt-signature') `
        -ExpectedPattern 'Catalog signature verification failed'

    Assert-RefreshRejected `
        -Name 'Wrong expected channel' `
        -Pair $pair `
        -ExpectedChannel beta `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-channel') `
        -ExpectedPattern 'Catalog channel does not match the expected channel'

    Assert-RefreshRejected `
        -Name 'Wrong expected key ID' `
        -Pair $pair `
        -ExpectedChannel stable `
        -ExpectedKeyId 'catalog-refresh-other-v1' `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-key-id') `
        -ExpectedPattern 'Signature key_id does not match the expected trust key'

    Assert-RefreshRejected `
        -Name 'Wrong trust coordinates' `
        -Pair $pair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $secondary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-coordinates') `
        -ExpectedPattern 'Catalog signature verification failed'

    Assert-RefreshRejected `
        -Name 'Wrong signing key' `
        -Pair $pair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $secondary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-signing-key') `
        -ExpectedPattern 'Catalog signature verification failed'

    $tooLongIssued = [uint64][DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    Assert-RefreshRejected `
        -Name 'Excessive refresh lifetime' `
        -Pair $pair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -OutputDirectory (Join-Path $temporary 'reject-lifetime') `
        -ExpectedPattern 'Catalog lifetime exceeds seven days' `
        -IssuedAtUnixSeconds $tooLongIssued `
        -ExpiresAtUnixSeconds ($tooLongIssued + 604801)

    $higherSequencePair = New-TestCatalogPair `
        -Root (Join-Path $temporary 'existing-higher-sequence') `
        -SigningKey $primary.KeyPath `
        -KeyId $keyId `
        -Sequence 10
    Assert-ExistingTargetRefreshRejected `
        -Name 'Existing target with a higher sequence' `
        -Pair $pair `
        -TargetPair $higherSequencePair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -ExpectedPattern 'Existing output catalog payload must match the source catalog payload'

    $differentPayloadPair = New-TestCatalogPair `
        -Root (Join-Path $temporary 'existing-different-payload') `
        -SigningKey $primary.KeyPath `
        -KeyId $keyId `
        -Description 'A different valid catalog payload'
    Assert-ExistingTargetRefreshRejected `
        -Name 'Existing target with different payload' `
        -Pair $pair `
        -TargetPair $differentPayloadPair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -ExpectedPattern 'Existing output catalog payload must match the source catalog payload'

    $differentChannelPair = New-TestCatalogPair `
        -Root (Join-Path $temporary 'existing-different-channel') `
        -SigningKey $primary.KeyPath `
        -KeyId $keyId `
        -Channel beta
    Assert-ExistingTargetRefreshRejected `
        -Name 'Existing target with a different channel' `
        -Pair $pair `
        -TargetPair $differentChannelPair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -ExpectedPattern 'Catalog channel does not match the expected channel'

    $differentKeyIdPair = New-TestCatalogPair `
        -Root (Join-Path $temporary 'existing-different-key-id') `
        -SigningKey $primary.KeyPath `
        -KeyId 'catalog-refresh-other-v1'
    Assert-ExistingTargetRefreshRejected `
        -Name 'Existing target with a different key ID' `
        -Pair $pair `
        -TargetPair $differentKeyIdPair `
        -ExpectedChannel stable `
        -ExpectedKeyId $keyId `
        -Coordinates $primary.Coordinates `
        -SigningKey $primary.KeyPath `
        -ExpectedPattern 'Signature key_id does not match the expected trust key'

    $collisionOutput = Join-Path $temporary 'collision-output'
    New-Item -ItemType Directory -Path $collisionOutput -Force | Out-Null
    $collisionCatalog = $utf8.GetBytes('rollback-catalog')
    [IO.File]::WriteAllBytes((Join-Path $collisionOutput 'catalog.json'), $collisionCatalog)
    New-Item -ItemType Directory -Path (Join-Path $collisionOutput 'catalog.sig') -Force |
        Out-Null
    Assert-Throws `
        -Name 'Atomic pair rollback after publication collision' `
        -ExpectedPattern 'Output directory must contain both catalog files or neither file' `
        -Action {
        & (Join-Path $PSScriptRoot 'refresh-catalog.ps1') `
            -CatalogPath $pair.CatalogPath `
            -SignaturePath $pair.SignaturePath `
            -ExpectedChannel stable `
            -ExpectedKeyId $keyId `
            -PublicKeyCoordinatesHex $primary.Coordinates `
            -SigningKey $primary.KeyPath `
            -OutputDirectory $collisionOutput | Out-Null
    }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$collisionCatalog,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $collisionOutput 'catalog.json'))
    )) {
        throw 'Atomic pair rollback did not restore the previous catalog file.'
    }

    $preChangeTools = Join-Path $temporary 'pre-change-tools'
    Copy-RefreshTools -Destination $preChangeTools
    $preChangeRefreshPath = Join-Path $preChangeTools 'refresh-catalog.ps1'
    $preChangeRefresh = [IO.File]::ReadAllText($preChangeRefreshPath).Replace("`r`n", "`n")
    $preChangeInjectionPoint = 'Assert-CatalogPairSnapshot `' +
        "`n        -Directory `$outputDirectory"
    if (-not $preChangeRefresh.Contains($preChangeInjectionPoint)) {
        throw 'Could not locate the pre-publication change injection point.'
    }
    $preChangeRefresh = $preChangeRefresh.Replace(
        $preChangeInjectionPoint,
        '$changedCatalog = [IO.File]::ReadAllBytes((Join-Path $outputDirectory ''catalog.json''))' +
            "`n        " +
            '[IO.File]::WriteAllBytes((Join-Path $outputDirectory ''catalog.json''), $changedCatalog + [byte[]](0x20))' +
            "`n        " +
            $preChangeInjectionPoint
    )
    [IO.File]::WriteAllText($preChangeRefreshPath, $preChangeRefresh, $utf8)

    $preChangeOutput = Join-Path $temporary 'pre-publication-change'
    Copy-TestPair -Source $sourceRoot -Destination $preChangeOutput
    $preChangeCatalogBefore = [IO.File]::ReadAllBytes(
        (Join-Path $preChangeOutput 'catalog.json')
    )
    $preChangeSignatureBefore = [IO.File]::ReadAllBytes(
        (Join-Path $preChangeOutput 'catalog.sig')
    )
    Assert-Throws `
        -Name 'Pre-publication target change' `
        -ExpectedPattern 'Output catalog pair changed while refresh was in progress' `
        -Action {
            & $preChangeRefreshPath `
                -CatalogPath $pair.CatalogPath `
                -SignaturePath $pair.SignaturePath `
                -ExpectedChannel stable `
                -ExpectedKeyId $keyId `
                -PublicKeyCoordinatesHex $primary.Coordinates `
                -SigningKey $primary.KeyPath `
                -OutputDirectory $preChangeOutput | Out-Null
        }
    $preChangeCatalogAfter = [IO.File]::ReadAllBytes(
        (Join-Path $preChangeOutput 'catalog.json')
    )
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$preChangeCatalogAfter,
        [byte[]]($preChangeCatalogBefore + [byte[]](0x20))
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$preChangeSignatureBefore,
        [byte[]][IO.File]::ReadAllBytes(
            (Join-Path $preChangeOutput 'catalog.sig')
        )
    )) {
        throw 'Pre-publication target change was overwritten or left a partial pair.'
    }

    $faultTools = Join-Path $temporary 'fault-tools'
    Copy-RefreshTools -Destination $faultTools
    $faultRefreshPath = Join-Path $faultTools 'refresh-catalog.ps1'
    $faultRefresh = [IO.File]::ReadAllText($faultRefreshPath)
    $injectionPoint = '$pairPublished = $true'
    if (-not $faultRefresh.Contains($injectionPoint)) {
        throw 'Could not locate the post-publication fault injection point.'
    }
    $faultRefresh = $faultRefresh.Replace(
        $injectionPoint,
        '$pairPublished = $true' + "`n" +
            '        throw "Injected final verification failure."'
    )
    [IO.File]::WriteAllText($faultRefreshPath, $faultRefresh, $utf8)

    $faultOutput = Join-Path $temporary 'post-publication-rollback'
    Copy-TestPair -Source $sourceRoot -Destination $faultOutput
    $faultCatalogBefore = [IO.File]::ReadAllBytes(
        (Join-Path $faultOutput 'catalog.json')
    )
    $faultSignatureBefore = [IO.File]::ReadAllBytes(
        (Join-Path $faultOutput 'catalog.sig')
    )
    Assert-Throws `
        -Name 'Post-publication verification rollback' `
        -ExpectedPattern 'Catalog refresh failed after publication; the previous output pair was restored' `
        -Action {
            & $faultRefreshPath `
                -CatalogPath $pair.CatalogPath `
                -SignaturePath $pair.SignaturePath `
                -ExpectedChannel stable `
                -ExpectedKeyId $keyId `
                -PublicKeyCoordinatesHex $primary.Coordinates `
                -SigningKey $primary.KeyPath `
                -OutputDirectory $faultOutput | Out-Null
        }
    if (-not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$faultCatalogBefore,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $faultOutput 'catalog.json'))
    ) -or -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$faultSignatureBefore,
        [byte[]][IO.File]::ReadAllBytes((Join-Path $faultOutput 'catalog.sig'))
    )) {
        throw 'Post-publication failure did not restore both previous output files.'
    }
    & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath (Join-Path $faultOutput 'catalog.json') `
        -SignaturePath (Join-Path $faultOutput 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -ExpectedKeyId $keyId | Out-Null

    $restoreVerifyFaultTools = Join-Path $temporary 'restore-verify-fault-tools'
    Copy-RefreshTools -Destination $restoreVerifyFaultTools
    $restoreVerifyFaultRefreshPath =
        Join-Path $restoreVerifyFaultTools 'refresh-catalog.ps1'
    $restoreVerifyFaultRefresh =
        [IO.File]::ReadAllText($restoreVerifyFaultRefreshPath)
    $restoreFaultInjectionPoint = '$pairPublished = $true'
    if (-not $restoreVerifyFaultRefresh.Contains($restoreFaultInjectionPoint)) {
        throw 'Could not locate the restored-pair verification injection point.'
    }
    $restoreVerifyFaultRefresh = $restoreVerifyFaultRefresh.Replace(
        $restoreFaultInjectionPoint,
        '$pairPublished = $true' + "`n" +
            '        [IO.File]::WriteAllText((Join-Path $outputDirectory ''restore-verification-failure.marker''), ''1'')' + "`n" +
            '        throw "Injected post-publication failure."'
    )
    [IO.File]::WriteAllText(
        $restoreVerifyFaultRefreshPath,
        $restoreVerifyFaultRefresh,
        $utf8
    )
    $restoreVerifyFaultVerifierPath =
        Join-Path $restoreVerifyFaultTools 'verify-catalog.ps1'
    $restoreVerifyFaultVerifier =
        [IO.File]::ReadAllText($restoreVerifyFaultVerifierPath)
    $verifierInjectionPoint = '$ErrorActionPreference = ''Stop'''
    if (-not $restoreVerifyFaultVerifier.Contains($verifierInjectionPoint)) {
        throw 'Could not locate the verifier failure injection point.'
    }
    $restoreVerifyFaultVerifier = $restoreVerifyFaultVerifier.Replace(
        $verifierInjectionPoint,
        $verifierInjectionPoint + "`n" +
            'if (Test-Path -LiteralPath (Join-Path (Split-Path -Parent $CatalogPath) ''restore-verification-failure.marker'')) {' + "`n" +
            '    throw ''Injected restored pair verification failure.'' ' + "`n" +
            '}'
    )
    [IO.File]::WriteAllText(
        $restoreVerifyFaultVerifierPath,
        $restoreVerifyFaultVerifier,
        $utf8
    )
    $restoreVerifyFaultOutput =
        Join-Path $temporary 'restore-verification-failure'
    Copy-TestPair -Source $sourceRoot -Destination $restoreVerifyFaultOutput
    Assert-Throws `
        -Name 'Restored pair verification failure' `
        -ExpectedPattern 'Catalog refresh failed after publication and rollback also failed.*Injected restored pair verification failure' `
        -Action {
            & $restoreVerifyFaultRefreshPath `
                -CatalogPath $pair.CatalogPath `
                -SignaturePath $pair.SignaturePath `
                -ExpectedChannel stable `
                -ExpectedKeyId $keyId `
                -PublicKeyCoordinatesHex $primary.Coordinates `
                -SigningKey $primary.KeyPath `
                -OutputDirectory $restoreVerifyFaultOutput | Out-Null
        }
    & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath (Join-Path $restoreVerifyFaultOutput 'catalog.json') `
        -SignaturePath (Join-Path $restoreVerifyFaultOutput 'catalog.sig') `
        -ExpectedChannel stable `
        -PublicKeyCoordinatesHex $primary.Coordinates `
        -ExpectedKeyId $keyId | Out-Null

    $emptyFaultOutput = Join-Path $temporary 'empty-post-publication-rollback'
    Assert-Throws `
        -Name 'Post-publication failure into an empty target' `
        -ExpectedPattern 'Catalog refresh failed after publication; the previous output pair was restored' `
        -Action {
            & $faultRefreshPath `
                -CatalogPath $pair.CatalogPath `
                -SignaturePath $pair.SignaturePath `
                -ExpectedChannel stable `
                -ExpectedKeyId $keyId `
                -PublicKeyCoordinatesHex $primary.Coordinates `
                -SigningKey $primary.KeyPath `
                -OutputDirectory $emptyFaultOutput | Out-Null
        }
    $emptyFaultResidue = @(
        Get-ChildItem -LiteralPath $emptyFaultOutput -Force -ErrorAction Stop
    )
    if ($emptyFaultResidue.Count -ne 0) {
        throw "Post-publication failure left output residue: $($emptyFaultResidue.Name -join ', ')"
    }

    [ordered]@{
        status = 'ok'
        normalRefresh = $true
        sequenceIncremented = $true
        immutableBytesPreserved = $true
        signatureRotated = $true
        defaultInPlaceRefresh = $true
        corruptCatalogRejectedBeforeWrite = $true
        corruptSignatureRejectedBeforeWrite = $true
        wrongChannelRejected = $true
        wrongKeyIdRejected = $true
        wrongTrustCoordinatesRejected = $true
        wrongSigningKeyRejected = $true
        existingHigherSequenceRejected = $true
        existingDifferentPayloadRejected = $true
        existingDifferentChannelRejected = $true
        existingDifferentKeyIdRejected = $true
        invalidLifetimeRejected = $true
        atomicRollbackPreservedPreviousFile = $true
        prePublicationChangeDetected = $true
        postPublicationRollbackRestoredPair = $true
        restoredPairVerificationFailureSurfaced = $true
        emptyTargetPostPublicationRollbackClean = $true
        compactJsonPreserved = $true
        concurrentRefreshRejected = $true
        successSigningMaterialRedacted = $true
        catalogValidationErrorsRedacted = $true
    } | ConvertTo-Json -Compress
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}

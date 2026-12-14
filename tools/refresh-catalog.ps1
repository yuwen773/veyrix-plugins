[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$CatalogPath,

    [Parameter(Mandatory)]
    [string]$SignaturePath,

    [Parameter(Mandatory)]
    [ValidateSet('stable', 'beta')]
    [string]$ExpectedChannel,

    [Parameter(Mandatory)]
    [string]$ExpectedKeyId,

    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9a-fA-F]{128}$')]
    [string]$PublicKeyCoordinatesHex,

    [Parameter(Mandatory)]
    [string]$SigningKey,

    [uint64]$IssuedAtUnixSeconds = 0,
    [uint64]$ExpiresAtUnixSeconds = 0,
    [string]$OutputDirectory = ''
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
. (Join-Path $PSScriptRoot 'catalog-common.ps1')

function Move-PastJsonString {
    param(
        [Parameter(Mandatory)]
        [string]$Text,

        [Parameter(Mandatory)]
        [ref]$Index
    )

    if ($Text[$Index.Value] -cne '"') {
        throw 'JSON string scanner did not start at a quote.'
    }
    $Index.Value++
    while ($Index.Value -lt $Text.Length) {
        if ($Text[$Index.Value] -ceq '\') {
            $Index.Value += 2
            continue
        }
        if ($Text[$Index.Value] -ceq '"') {
            $Index.Value++
            return
        }
        $Index.Value++
    }
    throw 'JSON string scanner reached the end of the document.'
}

function Move-PastJsonValue {
    param(
        [Parameter(Mandatory)]
        [string]$Text,

        [Parameter(Mandatory)]
        [ref]$Index
    )

    while ($Index.Value -lt $Text.Length -and
        [char]::IsWhiteSpace($Text[$Index.Value])) {
        $Index.Value++
    }
    if ($Index.Value -ge $Text.Length) {
        throw 'JSON value scanner reached the end of the document.'
    }

    if ($Text[$Index.Value] -ceq '"') {
        Move-PastJsonString -Text $Text -Index $Index
        return
    }
    if ($Text[$Index.Value] -ceq '{' -or $Text[$Index.Value] -ceq '[') {
        $depth = 0
        while ($Index.Value -lt $Text.Length) {
            if ($Text[$Index.Value] -ceq '"') {
                Move-PastJsonString -Text $Text -Index $Index
                continue
            }
            if ($Text[$Index.Value] -ceq '{' -or $Text[$Index.Value] -ceq '[') {
                $depth++
            }
            elseif ($Text[$Index.Value] -ceq '}' -or $Text[$Index.Value] -ceq ']') {
                $depth--
                if ($depth -eq 0) {
                    $Index.Value++
                    return
                }
            }
            $Index.Value++
        }
        throw 'JSON container scanner reached the end of the document.'
    }

    while ($Index.Value -lt $Text.Length) {
        $character = $Text[$Index.Value]
        if ([char]::IsWhiteSpace($character) -or $character -ceq ',' -or
            $character -ceq '}' -or $character -ceq ']') {
            return
        }
        $Index.Value++
    }
}

function Get-TopLevelIntegerSpans {
    param(
        [Parameter(Mandatory)]
        [string]$Text,

        [Parameter(Mandatory)]
        [string[]]$PropertyNames
    )

    $index = 0
    while ($index -lt $Text.Length -and [char]::IsWhiteSpace($Text[$index])) {
        $index++
    }
    if ($index -ge $Text.Length -or $Text[$index] -cne '{') {
        throw 'Catalog JSON root must be an object.'
    }
    $index++
    $spans = @{}

    while ($true) {
        while ($index -lt $Text.Length -and
            [char]::IsWhiteSpace($Text[$index])) {
            $index++
        }
        if ($index -ge $Text.Length) {
            throw 'Catalog JSON object is incomplete.'
        }
        if ($Text[$index] -ceq '}') {
            break
        }
        if ($Text[$index] -cne '"') {
            throw 'Catalog JSON property name must be a string.'
        }

        $nameStart = $index
        Move-PastJsonString -Text $Text -Index ([ref]$index)
        $nameToken = $Text.Substring($nameStart, $index - $nameStart)
        $name = ConvertFrom-StrictJsonBytes -Bytes (
            [Text.UTF8Encoding]::new($false).GetBytes($nameToken)
        )
        if ($name -isnot [string]) {
            throw 'Catalog JSON property name did not decode to a string.'
        }

        while ($index -lt $Text.Length -and
            [char]::IsWhiteSpace($Text[$index])) {
            $index++
        }
        if ($index -ge $Text.Length -or $Text[$index] -cne ':') {
            throw "Catalog JSON property '$name' is missing a colon."
        }
        $index++
        while ($index -lt $Text.Length -and
            [char]::IsWhiteSpace($Text[$index])) {
            $index++
        }

        $valueStart = $index
        Move-PastJsonValue -Text $Text -Index ([ref]$index)
        $valueEnd = $index
        while ($valueEnd -gt $valueStart -and
            [char]::IsWhiteSpace($Text[$valueEnd - 1])) {
            $valueEnd--
        }
        if ($name -cin $PropertyNames) {
            $valueText = $Text.Substring($valueStart, $valueEnd - $valueStart)
            if ($valueText -cnotmatch '^(0|[1-9][0-9]*)$') {
                throw "Catalog property '$name' must be an unsigned integer token."
            }
            if ($spans.ContainsKey($name)) {
                throw "Catalog property '$name' is duplicated."
            }
            $spans[$name] = [pscustomobject]@{
                Start = $valueStart
                Length = $valueEnd - $valueStart
            }
        }

        while ($index -lt $Text.Length -and
            [char]::IsWhiteSpace($Text[$index])) {
            $index++
        }
        if ($index -lt $Text.Length -and $Text[$index] -ceq ',') {
            $index++
            continue
        }
        if ($index -lt $Text.Length -and $Text[$index] -ceq '}') {
            break
        }
        throw "Catalog JSON property '$name' has invalid object syntax."
    }

    foreach ($name in $PropertyNames) {
        if (-not $spans.ContainsKey($name)) {
            throw "Catalog property '$name' was not found at the JSON root."
        }
    }
    return $spans
}

function Replace-JsonIntegerTokens {
    param(
        [Parameter(Mandatory)]
        [string]$Text,

        [Parameter(Mandatory)]
        [hashtable]$Spans,

        [Parameter(Mandatory)]
        [hashtable]$Values
    )

    $result = $Text
    $orderedSpans = @(
        $Spans.GetEnumerator() |
            Sort-Object { $_.Value.Start } -Descending
    )
    foreach ($entry in $orderedSpans) {
        $replacement = [Convert]::ToString(
            [uint64]$Values[$entry.Key],
            [Globalization.CultureInfo]::InvariantCulture
        )
        $span = $entry.Value
        $result = $result.Substring(0, $span.Start) +
            $replacement +
            $result.Substring($span.Start + $span.Length)
    }
    return $result
}

function Assert-ImmutableCatalogProperties {
    param(
        [Parameter(Mandatory)]
        [object]$Catalog,

        [Parameter(Mandatory)]
        [hashtable]$Expected
    )

    foreach ($entry in $Expected.GetEnumerator()) {
        $updated = $Catalog.PSObject.Properties[$entry.Key]
        if ($null -eq $updated -or
            (ConvertTo-CanonicalJson $updated.Value) -cne $entry.Value) {
            throw "Catalog refresh changed an immutable property: $($entry.Key)"
        }
    }
}

function Get-CatalogPairSnapshot {
    param(
        [Parameter(Mandatory)]
        [string]$Directory
    )

    $catalogPath = Join-Path $Directory 'catalog.json'
    $signaturePath = Join-Path $Directory 'catalog.sig'
    $catalogExists = Test-Path -LiteralPath $catalogPath -PathType Leaf
    $signatureExists = Test-Path -LiteralPath $signaturePath -PathType Leaf
    if ($catalogExists -ne $signatureExists) {
        throw 'Output directory must contain both catalog files or neither file.'
    }
    return [pscustomobject]@{
        CatalogExists = $catalogExists
        CatalogBytes = if ($catalogExists) {
            [IO.File]::ReadAllBytes($catalogPath)
        }
        else {
            $null
        }
        SignatureExists = $signatureExists
        SignatureBytes = if ($signatureExists) {
            [IO.File]::ReadAllBytes($signaturePath)
        }
        else {
            $null
        }
    }
}

function Assert-CatalogPairSnapshot {
    param(
        [Parameter(Mandatory)]
        [string]$Directory,

        [Parameter(Mandatory)]
        [object]$Expected
    )

    $current = Get-CatalogPairSnapshot -Directory $Directory
    if ($current.CatalogExists -ne $Expected.CatalogExists -or
        $current.SignatureExists -ne $Expected.SignatureExists -or
        ($current.CatalogExists -and -not [Linq.Enumerable]::SequenceEqual(
            [byte[]]$Expected.CatalogBytes,
            [byte[]]$current.CatalogBytes
        )) -or
        ($current.SignatureExists -and -not [Linq.Enumerable]::SequenceEqual(
            [byte[]]$Expected.SignatureBytes,
            [byte[]]$current.SignatureBytes
        ))) {
        throw 'Output catalog pair changed while refresh was in progress.'
    }
}

function Restore-CatalogPairSnapshot {
    param(
        [Parameter(Mandatory)]
        [string]$Directory,

        [Parameter(Mandatory)]
        [object]$Snapshot
    )

    $catalogPath = Join-Path $Directory 'catalog.json'
    $signaturePath = Join-Path $Directory 'catalog.sig'
    if ($Snapshot.CatalogExists -and $Snapshot.SignatureExists) {
        Write-AtomicFilePair `
            -FirstPath $catalogPath `
            -FirstBytes $Snapshot.CatalogBytes `
            -SecondPath $signaturePath `
            -SecondBytes $Snapshot.SignatureBytes
        return
    }

    foreach ($path in @($catalogPath, $signaturePath)) {
        if (Test-Path -LiteralPath $path -PathType Leaf) {
            Remove-Item -LiteralPath $path -Force
        }
    }
}

function Assert-CatalogPairSnapshotVerified {
    param(
        [Parameter(Mandatory)]
        [object]$Snapshot,

        [Parameter(Mandatory)]
        [string]$ExpectedChannel,

        [Parameter(Mandatory)]
        [string]$ExpectedKeyId,

        [Parameter(Mandatory)]
        [string]$PublicKeyCoordinatesHex
    )

    if (-not $Snapshot.CatalogExists) {
        return
    }
    $staging = Join-Path (
        [IO.Path]::GetTempPath()
    ) "veyrix-catalog-refresh-output-verify-$([Guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    try {
        $catalogPath = Join-Path $staging 'catalog.json'
        $signaturePath = Join-Path $staging 'catalog.sig'
        [IO.File]::WriteAllBytes($catalogPath, $Snapshot.CatalogBytes)
        [IO.File]::WriteAllBytes($signaturePath, $Snapshot.SignatureBytes)
        $verification = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $catalogPath `
            -SignaturePath $signaturePath `
            -ExpectedChannel $ExpectedChannel `
            -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex `
            -ExpectedKeyId $ExpectedKeyId | ConvertFrom-Json
        if ($verification.status -cne 'verified') {
            throw 'Existing output catalog pair did not verify.'
        }
    }
    finally {
        if (Test-Path -LiteralPath $staging) {
            Remove-Item -LiteralPath $staging -Recurse -Force
        }
    }
}

$catalogPath = (Resolve-Path -LiteralPath $CatalogPath).Path
$signaturePath = (Resolve-Path -LiteralPath $SignaturePath).Path
if (-not $OutputDirectory) {
    $outputDirectory = Split-Path -Parent $catalogPath
}
else {
    $outputDirectory = [IO.Path]::GetFullPath(
        $OutputDirectory,
        (Split-Path -Parent $catalogPath)
    )
}
New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null

$refreshLockPath = Join-Path $outputDirectory '.catalog-refresh.lock'
$refreshLock = $null
try {
    $refreshLock = [IO.FileStream]::new(
        $refreshLockPath,
        [IO.FileMode]::CreateNew,
        [IO.FileAccess]::ReadWrite,
        [IO.FileShare]::None,
        1,
        [IO.FileOptions]::DeleteOnClose
    )
}
catch [IO.IOException] {
    throw 'Another catalog refresh is already using the output directory.'
}
try {
$catalogBytes = [IO.File]::ReadAllBytes($catalogPath)
$signatureBytes = [IO.File]::ReadAllBytes($signaturePath)
$verificationStaging = Join-Path (
    [IO.Path]::GetTempPath()
) "veyrix-catalog-refresh-verify-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $verificationStaging -Force | Out-Null
try {
    $verifiedCatalogPath = Join-Path $verificationStaging 'catalog.json'
    $verifiedSignaturePath = Join-Path $verificationStaging 'catalog.sig'
    [IO.File]::WriteAllBytes($verifiedCatalogPath, $catalogBytes)
    [IO.File]::WriteAllBytes($verifiedSignaturePath, $signatureBytes)
    $oldVerification = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $verifiedCatalogPath `
        -SignaturePath $verifiedSignaturePath `
        -ExpectedChannel $ExpectedChannel `
        -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex `
        -ExpectedKeyId $ExpectedKeyId | ConvertFrom-Json
}
finally {
    if (Test-Path -LiteralPath $verificationStaging) {
        Remove-Item -LiteralPath $verificationStaging -Recurse -Force
    }
}
if ($oldVerification.status -cne 'verified') {
    throw 'Existing catalog pair did not verify before refresh.'
}

$catalog = ConvertFrom-StrictJsonBytes -Bytes $catalogBytes
if ([string]$catalog.channel -cne $ExpectedChannel) {
    throw 'Catalog channel does not match ExpectedChannel.'
}
if ([string]$catalog.publisher.keyId -cne $ExpectedKeyId) {
    throw 'Catalog key ID does not match ExpectedKeyId.'
}
$oldSequence = [uint64]$catalog.sequence
if ($oldSequence -eq [uint64]::MaxValue) {
    throw 'Catalog sequence cannot be incremented.'
}

$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$issued = if ($IssuedAtUnixSeconds -eq 0) {
    [uint64]$now
}
else {
    $IssuedAtUnixSeconds
}
$expires = if ($ExpiresAtUnixSeconds -eq 0) {
    $issued + [uint64](6 * 24 * 60 * 60)
}
else {
    $ExpiresAtUnixSeconds
}

$preservedProperties = @{}
foreach ($property in $catalog.PSObject.Properties) {
    if ($property.Name -notin @(
        'sequence',
        'issuedAtUnixSeconds',
        'expiresAtUnixSeconds'
    )) {
        $preservedProperties[$property.Name] = ConvertTo-CanonicalJson $property.Value
    }
}

$catalog.sequence = $oldSequence + 1
$catalog.issuedAtUnixSeconds = $issued
$catalog.expiresAtUnixSeconds = $expires
Assert-CatalogDocument `
    -Catalog $catalog `
    -ExpectedChannel $ExpectedChannel `
    -NowUnixSeconds $now

Assert-ImmutableCatalogProperties `
    -Catalog $catalog `
    -Expected $preservedProperties

$catalogText = [Text.UTF8Encoding]::new($false, $true).GetString($catalogBytes)
$spans = Get-TopLevelIntegerSpans `
    -Text $catalogText `
    -PropertyNames @(
        'sequence'
        'issuedAtUnixSeconds'
        'expiresAtUnixSeconds'
    )
$refreshedText = Replace-JsonIntegerTokens `
    -Text $catalogText `
    -Spans $spans `
    -Values @{
        sequence = [uint64]$catalog.sequence
        issuedAtUnixSeconds = $issued
        expiresAtUnixSeconds = $expires
    }
$refreshedBytes = [Text.UTF8Encoding]::new($false).GetBytes($refreshedText)
$refreshedCatalog = ConvertFrom-StrictJsonBytes -Bytes $refreshedBytes
Assert-CatalogDocument `
    -Catalog $refreshedCatalog `
    -ExpectedChannel $ExpectedChannel `
    -NowUnixSeconds $now
if ([uint64]$refreshedCatalog.sequence -ne $oldSequence + 1 -or
    [uint64]$refreshedCatalog.issuedAtUnixSeconds -ne $issued -or
    [uint64]$refreshedCatalog.expiresAtUnixSeconds -ne $expires) {
    throw 'Refreshed catalog scalar values do not match the requested refresh.'
}
Assert-ImmutableCatalogProperties `
    -Catalog $refreshedCatalog `
    -Expected $preservedProperties

$staging = Join-Path (
    [IO.Path]::GetTempPath()
) "veyrix-catalog-refresh-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $staging -Force | Out-Null
try {
    $stagedCatalog = Join-Path $staging 'catalog.json'
    [IO.File]::WriteAllBytes($stagedCatalog, $refreshedBytes)
    & (Join-Path $PSScriptRoot 'sign-catalog.ps1') `
        -CatalogPath $stagedCatalog `
        -SigningKey $SigningKey `
        -KeyId $ExpectedKeyId `
        -OutputDirectory $staging | Out-Null
    $newVerification = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
        -CatalogPath $stagedCatalog `
        -SignaturePath (Join-Path $staging 'catalog.sig') `
        -ExpectedChannel $ExpectedChannel `
        -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex `
        -ExpectedKeyId $ExpectedKeyId | ConvertFrom-Json
    if ($newVerification.status -cne 'verified' -or
        [uint64]$newVerification.sequence -ne $oldSequence + 1) {
        throw 'Refreshed catalog did not verify at the next sequence.'
    }

    $outputSnapshot = Get-CatalogPairSnapshot -Directory $outputDirectory
    Assert-CatalogPairSnapshotVerified `
        -Snapshot $outputSnapshot `
        -ExpectedChannel $ExpectedChannel `
        -ExpectedKeyId $ExpectedKeyId `
        -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex
    if ($outputSnapshot.CatalogExists -and -not [Linq.Enumerable]::SequenceEqual(
        [byte[]]$catalogBytes,
        [byte[]]$outputSnapshot.CatalogBytes
    )) {
        throw 'Existing output catalog payload must match the source catalog payload.'
    }

    $stagedBytes = [IO.File]::ReadAllBytes($stagedCatalog)
    $stagedSignature = [IO.File]::ReadAllBytes((Join-Path $staging 'catalog.sig'))
    Assert-CatalogPairSnapshot `
        -Directory $outputDirectory `
        -Expected $outputSnapshot

    $finalCatalog = Join-Path $outputDirectory 'catalog.json'
    $finalSignature = Join-Path $outputDirectory 'catalog.sig'
    $pairPublished = $false
    try {
        Write-AtomicFilePair `
            -FirstPath $finalCatalog `
            -FirstBytes $stagedBytes `
            -SecondPath $finalSignature `
            -SecondBytes $stagedSignature
        $pairPublished = $true

        $finalVerification = & (Join-Path $PSScriptRoot 'verify-catalog.ps1') `
            -CatalogPath $finalCatalog `
            -SignaturePath $finalSignature `
            -ExpectedChannel $ExpectedChannel `
            -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex `
            -ExpectedKeyId $ExpectedKeyId | ConvertFrom-Json
        if ($finalVerification.status -cne 'verified') {
            throw 'Refreshed catalog pair failed verification after publication.'
        }
    }
    catch {
        $originalFailure = $_.Exception.Message
        if ($pairPublished) {
            try {
                Restore-CatalogPairSnapshot `
                    -Directory $outputDirectory `
                    -Snapshot $outputSnapshot
                if ($outputSnapshot.CatalogExists) {
                    $restoredVerification = & (
                        Join-Path $PSScriptRoot 'verify-catalog.ps1'
                    ) `
                        -CatalogPath $finalCatalog `
                        -SignaturePath $finalSignature `
                        -ExpectedChannel $ExpectedChannel `
                        -PublicKeyCoordinatesHex $PublicKeyCoordinatesHex `
                        -ExpectedKeyId $ExpectedKeyId | ConvertFrom-Json
                    if ($restoredVerification.status -cne 'verified') {
                        throw 'Restored catalog pair did not verify.'
                    }
                }
                elseif (
                    (Test-Path -LiteralPath $finalCatalog -PathType Leaf) -or
                    (Test-Path -LiteralPath $finalSignature -PathType Leaf)
                ) {
                    throw 'Failed refresh left a catalog file in a previously empty output directory.'
                }
            }
            catch {
                throw "Catalog refresh failed after publication and rollback also failed. Original failure: $originalFailure. Rollback failure: $($_.Exception.Message)"
            }
            throw "Catalog refresh failed after publication; the previous output pair was restored. Cause: $originalFailure"
        }
        throw
    }

    $result = [ordered]@{
        status = 'refreshed'
        channel = $ExpectedChannel
        previousSequence = $oldSequence
        sequence = [uint64]$catalog.sequence
        issuedAtUnixSeconds = $issued
        expiresAtUnixSeconds = $expires
        catalogSha256 = Get-Sha256Hex -Path $finalCatalog
        signatureSha256 = Get-Sha256Hex -Path $finalSignature
        releasesPreserved = $true
        immutablePayloadPreserved = $true
        atomicPairPublished = $true
        finalVerificationPassed = $true
    }
}
finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}
}
finally {
    if ($null -ne $refreshLock) {
        $refreshLock.Dispose()
        $refreshLock = $null
    }
}
$result | ConvertTo-Json -Compress

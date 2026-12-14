$ErrorActionPreference = 'Stop'

$script:CatalogMaxLifetimeSeconds = 7 * 24 * 60 * 60
$script:CatalogMaxClockSkewSeconds = 5 * 60
$script:CatalogMaxPackageBytes = 512MB
$script:CatalogPermissions = @(
    'storage_private'
    'notifications'
    'network_traffic_observe'
    'background_run'
    'windows_service'
    'apps_launch_known'
)

function ConvertTo-UnsignedInteger {
    param(
        [Parameter(Mandatory)]
        [object]$Value,

        [Parameter(Mandatory)]
        [string]$Name,

        [uint64]$Minimum = 0,
        [uint64]$Maximum = [uint64]::MaxValue
    )

    $integralTypes = @(
        [byte]
        [sbyte]
        [int16]
        [uint16]
        [int32]
        [uint32]
        [int64]
        [uint64]
    )
    if (-not ($integralTypes | Where-Object { $Value -is $_ })) {
        throw "$Name must be an integer."
    }
    try {
        $number = [Convert]::ToUInt64($Value, [Globalization.CultureInfo]::InvariantCulture)
    }
    catch {
        throw "$Name is outside the unsigned integer range."
    }
    if ($number -lt $Minimum -or $number -gt $Maximum) {
        throw "$Name must be between $Minimum and $Maximum."
    }
    return $number
}

function Assert-StringValue {
    param(
        [Parameter(Mandatory)]
        [object]$Value,

        [Parameter(Mandatory)]
        [string]$Name,

        [int]$MinimumLength = 1,
        [int]$MaximumLength = 1000
    )

    if ($Value -isnot [string]) {
        throw "$Name must be a string."
    }
    if ($Value.Length -lt $MinimumLength -or $Value.Length -gt $MaximumLength) {
        throw "$Name length must be between $MinimumLength and $MaximumLength characters."
    }
    if ($Value -match '[\x00-\x1F\x7F]') {
        throw "$Name must not contain control characters."
    }
}

function Assert-ArrayValue {
    param(
        [Parameter(Mandatory)]
        [object]$Value,

        [Parameter(Mandatory)]
        [string]$Name,

        [switch]$AllowEmpty
    )

    if ($Value -is [string] -or $Value -isnot [Collections.IList]) {
        throw "$Name must be an array."
    }
    if (-not $AllowEmpty -and $Value.Count -eq 0) {
        throw "$Name must not be empty."
    }
}

function Assert-ExactProperties {
    param(
        [Parameter(Mandatory)]
        [object]$Object,

        [Parameter(Mandatory)]
        [string[]]$Names,

        [Parameter(Mandatory)]
        [string]$Path
    )

    if ($null -eq $Object) {
        throw "$Path must be an object."
    }
    if ($Object -is [Collections.IDictionary]) {
        $actual = @($Object.Keys | Sort-Object)
    }
    elseif ($Object -is [pscustomobject]) {
        $actual = @($Object.PSObject.Properties.Name | Sort-Object)
    }
    else {
        throw "$Path must be an object."
    }
    $expected = @($Names | Sort-Object)
    if (($actual -join "`n") -cne ($expected -join "`n")) {
        $missing = @($expected | Where-Object { $_ -cnotin $actual })
        $unknown = @($actual | Where-Object { $_ -cnotin $expected })
        throw "$Path properties differ. Missing: $($missing -join ', '). Unknown: $($unknown -join ', ')."
    }
}

function Assert-JsonElementHasNoDuplicateProperties {
    param(
        [Parameter(Mandatory)]
        [Text.Json.JsonElement]$Element,

        [Parameter(Mandatory)]
        [string]$Path
    )

    if ($Element.ValueKind -eq [Text.Json.JsonValueKind]::Object) {
        $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($property in $Element.EnumerateObject()) {
            if (-not $seen.Add($property.Name)) {
                throw "$Path contains duplicate property '$($property.Name)'."
            }
            Assert-JsonElementHasNoDuplicateProperties -Element $property.Value -Path "$Path.$($property.Name)"
        }
    }
    elseif ($Element.ValueKind -eq [Text.Json.JsonValueKind]::Array) {
        $index = 0
        foreach ($item in $Element.EnumerateArray()) {
            Assert-JsonElementHasNoDuplicateProperties -Element $item -Path "$Path[$index]"
            $index++
        }
    }
}

function Read-StrictJson {
    param(
        [Parameter(Mandatory)]
        [string]$Path,

        [int64]$MaximumBytes = 1MB
    )

    $info = Get-Item -LiteralPath $Path
    if (-not $info.PSIsContainer -and $info.Length -gt $MaximumBytes) {
        throw "$Path exceeds the JSON size limit."
    }
    $bytes = [IO.File]::ReadAllBytes($info.FullName)
    return ConvertFrom-StrictJsonBytes -Bytes $bytes
}

function ConvertFrom-StrictJsonBytes {
    param(
        [Parameter(Mandatory)]
        [byte[]]$Bytes
    )

    $options = [Text.Json.JsonDocumentOptions]::new()
    $options.AllowTrailingCommas = $false
    $options.CommentHandling = [Text.Json.JsonCommentHandling]::Disallow
    $memory = [ReadOnlyMemory[byte]]::new($Bytes)
    $document = [Text.Json.JsonDocument]::Parse($memory, $options)
    try {
        Assert-JsonElementHasNoDuplicateProperties -Element $document.RootElement -Path '$'
    }
    finally {
        $document.Dispose()
    }
    $text = [Text.UTF8Encoding]::new($false, $true).GetString($Bytes)
    return $text | ConvertFrom-Json
}

function Write-AtomicBytes {
    param(
        [Parameter(Mandatory)]
        [string]$Path,

        [Parameter(Mandatory)]
        [byte[]]$Bytes
    )

    $fullPath = [IO.Path]::GetFullPath($Path)
    $directory = Split-Path -Parent $fullPath
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
    $temporary = Join-Path $directory ".$([IO.Path]::GetFileName($fullPath)).$([Guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::WriteAllBytes($temporary, $Bytes)
        [IO.File]::Move($temporary, $fullPath, $true)
    }
    finally {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
}

function Write-AtomicJson {
    param(
        [Parameter(Mandatory)]
        [string]$Path,

        [Parameter(Mandatory)]
        [object]$Value
    )

    $json = ($Value | ConvertTo-Json -Depth 20) + "`n"
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json)
    Write-AtomicBytes -Path $Path -Bytes $bytes
}

function Write-AtomicFilePair {
    param(
        [Parameter(Mandatory)]
        [string]$FirstPath,

        [Parameter(Mandatory)]
        [byte[]]$FirstBytes,

        [Parameter(Mandatory)]
        [string]$SecondPath,

        [Parameter(Mandatory)]
        [byte[]]$SecondBytes
    )

    $firstFullPath = [IO.Path]::GetFullPath($FirstPath)
    $secondFullPath = [IO.Path]::GetFullPath($SecondPath)
    if ($firstFullPath -ceq $secondFullPath) {
        throw 'Atomic file pair paths must be different.'
    }
    $firstDirectory = Split-Path -Parent $firstFullPath
    $secondDirectory = Split-Path -Parent $secondFullPath
    New-Item -ItemType Directory -Path $firstDirectory -Force | Out-Null
    New-Item -ItemType Directory -Path $secondDirectory -Force | Out-Null
    $nonce = [Guid]::NewGuid().ToString('N')
    $firstTemporary = Join-Path $firstDirectory ".$([IO.Path]::GetFileName($firstFullPath)).$nonce.tmp"
    $secondTemporary = Join-Path $secondDirectory ".$([IO.Path]::GetFileName($secondFullPath)).$nonce.tmp"
    $firstPrevious = if (Test-Path -LiteralPath $firstFullPath -PathType Leaf) {
        [IO.File]::ReadAllBytes($firstFullPath)
    }
    else {
        $null
    }
    try {
        [IO.File]::WriteAllBytes($firstTemporary, $FirstBytes)
        [IO.File]::WriteAllBytes($secondTemporary, $SecondBytes)
        [IO.File]::Move($firstTemporary, $firstFullPath, $true)
        try {
            [IO.File]::Move($secondTemporary, $secondFullPath, $true)
        }
        catch {
            if ($null -eq $firstPrevious) {
                if (Test-Path -LiteralPath $firstFullPath) {
                    Remove-Item -LiteralPath $firstFullPath -Force
                }
            }
            else {
                Write-AtomicBytes -Path $firstFullPath -Bytes $firstPrevious
            }
            throw
        }
    }
    finally {
        foreach ($temporary in @($firstTemporary, $secondTemporary)) {
            if (Test-Path -LiteralPath $temporary) {
                Remove-Item -LiteralPath $temporary -Force
            }
        }
    }
}

function Get-Sha256Hex {
    param(
        [Parameter(Mandatory)]
        [string]$Path
    )

    $stream = [IO.File]::OpenRead($Path)
    try {
        return [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
    }
    finally {
        $stream.Dispose()
    }
}

function Convert-SemVer {
    param(
        [Parameter(Mandatory)]
        [string]$Value,

        [Parameter(Mandatory)]
        [string]$Name
    )

    $pattern = '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-((?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*))*))?$'
    $match = [regex]::Match($Value, $pattern, [Text.RegularExpressions.RegexOptions]::CultureInvariant)
    if (-not $match.Success) {
        throw "$Name is not a valid semantic version."
    }
    try {
        return [pscustomobject]@{
            Major = [uint64]$match.Groups[1].Value
            Minor = [uint64]$match.Groups[2].Value
            Patch = [uint64]$match.Groups[3].Value
            Prerelease = if ($match.Groups[4].Success) {
                $match.Groups[4].Value.Split('.')
            }
            else {
                $null
            }
        }
    }
    catch {
        throw "$Name contains an out-of-range semantic version component."
    }
}

function Compare-SemVer {
    param(
        [Parameter(Mandatory)]
        [object]$Left,

        [Parameter(Mandatory)]
        [object]$Right
    )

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
        if ($comparison -ne 0) {
            return $comparison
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

function Assert-PluginId {
    param(
        [Parameter(Mandatory)]
        [string]$Value,

        [Parameter(Mandatory)]
        [string]$Name
    )

    if ($Value.Length -gt 64 -or $Value -cnotmatch '^[a-z0-9_-]+(?:\.[a-z0-9_-]+)+$') {
        throw "$Name is not a valid plugin identifier."
    }
}

function Assert-KeyId {
    param(
        [Parameter(Mandatory)]
        [string]$Value,

        [Parameter(Mandatory)]
        [string]$Name
    )

    if ($Value.Length -gt 100 -or $Value -cnotmatch '^[a-z0-9._-]*[a-z0-9]$') {
        throw "$Name is not a valid key identifier."
    }
}

function Assert-HttpsCatalogUrl {
    param(
        [Parameter(Mandatory)]
        [string]$Value,

        [Parameter(Mandatory)]
        [string]$Name
    )

    Assert-StringValue -Value $Value -Name $Name -MaximumLength 2048
    if ([Text.Encoding]::UTF8.GetByteCount($Value) -gt 2048) {
        throw "$Name must not exceed 2048 UTF-8 bytes."
    }
    $uri = $null
    if (-not [Uri]::TryCreate($Value, [UriKind]::Absolute, [ref]$uri)) {
        throw "$Name is not an absolute URL."
    }
    if ($uri.Scheme -cne 'https' -or -not $uri.IsAbsoluteUri) {
        throw "$Name must use HTTPS."
    }
    if ($Value -notmatch '^https://([^/?#]+)/') {
        throw "$Name must include an HTTPS authority and path."
    }
    $authority = $Matches[1]
    if ($authority.Contains('@') -or $authority.Contains(':') -or
        $uri.UserInfo.Length -ne 0 -or
        $uri.Query.Length -ne 0 -or $uri.Fragment.Length -ne 0) {
        throw "$Name must not contain credentials, a port, query or fragment."
    }
    $address = $null
    if ([Net.IPAddress]::TryParse($uri.DnsSafeHost, [ref]$address)) {
        throw "$Name must not use an IP literal."
    }
}

function ConvertTo-CanonicalJson {
    param(
        [Parameter(Mandatory)]
        [object]$Value
    )

    return $Value | ConvertTo-Json -Depth 20 -Compress
}

function Assert-CatalogReleaseMatchesManifest {
    param(
        [Parameter(Mandatory)]
        [object]$CatalogPublisher,

        [Parameter(Mandatory)]
        [object]$Release,

        [Parameter(Mandatory)]
        [object]$Manifest
    )

    if ([string]$CatalogPublisher.id -cne [string]$Manifest.publisher.id -or
        [string]$CatalogPublisher.keyId -cne [string]$Manifest.publisher.keyId -or
        [string]$Release.version -cne [string]$Manifest.version -or
        (ConvertTo-CanonicalJson @($Release.knownApps)) -cne
            (ConvertTo-CanonicalJson @($Manifest.knownApps)) -or
        (ConvertTo-CanonicalJson $Release.compatibility) -cne
            (ConvertTo-CanonicalJson $Manifest.compatibility) -or
        (ConvertTo-CanonicalJson @($Release.permissions)) -cne
            (ConvertTo-CanonicalJson @($Manifest.permissions))) {
        throw 'Catalog publisher or release metadata differs from the package manifest.'
    }
}

function Assert-CatalogDocument {
    param(
        [Parameter(Mandatory)]
        [object]$Catalog,

        [Parameter(Mandatory)]
        [ValidateSet('stable', 'beta')]
        [string]$ExpectedChannel,

        [Parameter(Mandatory)]
        [uint64]$NowUnixSeconds,

        [switch]$SkipTimeChecks
    )

    Assert-ExactProperties -Object $Catalog -Path '$' -Names @(
        'schemaVersion'
        'channel'
        'sequence'
        'issuedAtUnixSeconds'
        'expiresAtUnixSeconds'
        'publisher'
        'plugins'
    )
    $schemaVersion = ConvertTo-UnsignedInteger -Value $Catalog.schemaVersion -Name '$.schemaVersion'
    if ($schemaVersion -notin @(1, 2)) {
        throw 'Unsupported catalog schemaVersion.'
    }
    if ($Catalog.channel -isnot [string] -or $Catalog.channel -cne $ExpectedChannel) {
        throw 'Catalog channel does not match the expected channel.'
    }
    $sequence = ConvertTo-UnsignedInteger -Value $Catalog.sequence -Name '$.sequence' -Minimum 1
    $issued = ConvertTo-UnsignedInteger -Value $Catalog.issuedAtUnixSeconds -Name '$.issuedAtUnixSeconds' -Minimum 1
    $expires = ConvertTo-UnsignedInteger -Value $Catalog.expiresAtUnixSeconds -Name '$.expiresAtUnixSeconds' -Minimum 1
    if ($expires -le $issued) {
        throw 'expiresAtUnixSeconds must be later than issuedAtUnixSeconds.'
    }
    if ($expires - $issued -gt $script:CatalogMaxLifetimeSeconds) {
        throw 'Catalog lifetime exceeds seven days.'
    }
    if (-not $SkipTimeChecks) {
        if ($issued -gt $NowUnixSeconds + $script:CatalogMaxClockSkewSeconds) {
            throw 'Catalog issuedAtUnixSeconds is too far in the future.'
        }
        if ($expires -le $NowUnixSeconds) {
            throw 'Catalog has expired.'
        }
    }

    Assert-ExactProperties -Object $Catalog.publisher -Path '$.publisher' -Names @('id', 'keyId')
    Assert-PluginId -Value ([string]$Catalog.publisher.id) -Name '$.publisher.id'
    Assert-KeyId -Value ([string]$Catalog.publisher.keyId) -Name '$.publisher.keyId'

    Assert-ArrayValue -Value $Catalog.plugins -Name '$.plugins' -AllowEmpty
    $plugins = @($Catalog.plugins)
    if ($plugins.Count -gt 256) {
        throw 'Catalog contains too many plugins.'
    }
    $pluginIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    for ($pluginIndex = 0; $pluginIndex -lt $plugins.Count; $pluginIndex++) {
        $plugin = $plugins[$pluginIndex]
        $pluginPath = "$.plugins[$pluginIndex]"
        Assert-ExactProperties -Object $plugin -Path $pluginPath -Names @(
            'id'
            'name'
            'summary'
            'description'
            'minimumVersion'
            'blockedVersions'
            'releases'
        )
        Assert-StringValue -Value $plugin.id -Name "$pluginPath.id" -MaximumLength 64
        Assert-PluginId -Value ([string]$plugin.id) -Name "$pluginPath.id"
        if (-not $pluginIds.Add($plugin.id)) {
            throw "$pluginPath.id is duplicated."
        }
        Assert-StringValue -Value $plugin.name -Name "$pluginPath.name" -MaximumLength 100
        Assert-StringValue -Value $plugin.summary -Name "$pluginPath.summary" -MaximumLength 200
        Assert-StringValue -Value $plugin.description -Name "$pluginPath.description" -MaximumLength 500
        Convert-SemVer `
            -Value ([string]$plugin.minimumVersion) `
            -Name "$pluginPath.minimumVersion" | Out-Null
        Assert-ArrayValue -Value $plugin.blockedVersions -Name "$pluginPath.blockedVersions" -AllowEmpty
        $blockedVersions = @($plugin.blockedVersions)
        if ($blockedVersions.Count -gt 256) {
            throw "$pluginPath.blockedVersions contains too many versions."
        }
        $blockedSeen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($blockedVersion in $blockedVersions) {
            $blockedText = [string]$blockedVersion
            Convert-SemVer -Value $blockedText -Name "$pluginPath.blockedVersions[]" | Out-Null
            if (-not $blockedSeen.Add($blockedText)) {
                throw "$pluginPath.blockedVersions contains duplicate version $blockedText."
            }
        }
        Assert-ArrayValue -Value $plugin.releases -Name "$pluginPath.releases" -AllowEmpty
        $releases = @($plugin.releases)
        if ($releases.Count -gt 64) {
            throw "$pluginPath.releases contains too many releases."
        }
        $releaseSeen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        for ($releaseIndex = 0; $releaseIndex -lt $releases.Count; $releaseIndex++) {
            $release = $releases[$releaseIndex]
            $releasePath = "$pluginPath.releases[$releaseIndex]"
            $launcher = $plugin.id -ceq 'official.remote-dev-launcher'
            if ($launcher -and $schemaVersion -ne 2) {
                throw 'Launcher requires a v2 catalog.'
            }
            Assert-ExactProperties -Object $release -Path $releasePath -Names @(
                if ($launcher) { 'knownApps' }
                'version'
                'availability'
                'compatibility'
                'permissions'
                'packageUrl'
                'packageBytes'
                'packageSha256'
            )
            $releaseVersion = [string]$release.version
            Convert-SemVer -Value $releaseVersion -Name "$releasePath.version" | Out-Null
            if (-not $releaseSeen.Add($releaseVersion)) {
                throw "$releasePath.version is duplicated."
            }
            if ($release.availability -isnot [string] -or
                $release.availability -cnotin @('available', 'delisted')) {
                throw "$releasePath.availability is invalid."
            }
            Assert-ExactProperties -Object $release.compatibility -Path "$releasePath.compatibility" -Names @(
                'minHost'
                'maxHostExclusive'
                'minProtocol'
                'maxProtocol'
                'platforms'
            )
            $minHost = Convert-SemVer -Value ([string]$release.compatibility.minHost) -Name "$releasePath.compatibility.minHost"
            $maxHost = Convert-SemVer -Value ([string]$release.compatibility.maxHostExclusive) -Name "$releasePath.compatibility.maxHostExclusive"
            if ((Compare-SemVer $minHost $maxHost) -ge 0) {
                throw "$releasePath compatibility host range is empty."
            }
            $minProtocol = ConvertTo-UnsignedInteger `
                -Value $release.compatibility.minProtocol `
                -Name "$releasePath.compatibility.minProtocol" `
                -Minimum 1 `
                -Maximum 65535
            $maxProtocol = ConvertTo-UnsignedInteger `
                -Value $release.compatibility.maxProtocol `
                -Name "$releasePath.compatibility.maxProtocol" `
                -Minimum 1 `
                -Maximum 65535
            if ($maxProtocol -lt $minProtocol) {
                throw "$releasePath compatibility protocol range is invalid."
            }
            Assert-ArrayValue `
                -Value $release.compatibility.platforms `
                -Name "$releasePath.compatibility.platforms"
            $platforms = @($release.compatibility.platforms)
            if ($platforms.Count -eq 0) {
                throw "$releasePath compatibility must list at least one platform."
            }
            $platformSeen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
            foreach ($platform in $platforms) {
                Assert-ExactProperties -Object $platform -Path "$releasePath.compatibility.platforms[]" -Names @(
                    'os'
                    'architecture'
                )
                if ($platform.os -cne 'windows' -or
                    $platform.architecture -cnotin @('x86_64', 'aarch64')) {
                    throw "$releasePath contains an unsupported platform."
                }
                $platformKey = "$($platform.os)/$($platform.architecture)"
                if (-not $platformSeen.Add($platformKey)) {
                    throw "$releasePath contains duplicate platform $platformKey."
                }
            }
            Assert-ArrayValue -Value $release.permissions -Name "$releasePath.permissions" -AllowEmpty
            $permissions = @($release.permissions)
            if ($launcher) {
                Assert-ArrayValue -Value $release.knownApps -Name "$releasePath.knownApps"
                if ((ConvertTo-CanonicalJson $release.knownApps) -cne '["uu-remote","t3-code"]' -or
                    $permissions.Count -ne (2 + [int]('background_run' -cin $permissions)) -or
                    'storage_private' -cnotin $permissions -or
                    'apps_launch_known' -cnotin $permissions) {
                    throw 'Invalid launcher permissions or application scope.'
                }
            } elseif ('apps_launch_known' -cin $permissions) {
                throw 'Application launch permission is not available to this plugin.'
            }
            $permissionSeen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
            foreach ($permission in $permissions) {
                if ($permission -isnot [string] -or $permission -cnotin $script:CatalogPermissions) {
                    throw "$releasePath contains an unsupported permission."
                }
                if (-not $permissionSeen.Add($permission)) {
                    throw "$releasePath contains duplicate permission $permission."
                }
            }
            Assert-HttpsCatalogUrl -Value ([string]$release.packageUrl) -Name "$releasePath.packageUrl"
            ConvertTo-UnsignedInteger `
                -Value $release.packageBytes `
                -Name "$releasePath.packageBytes" `
                -Minimum 1 `
                -Maximum $script:CatalogMaxPackageBytes | Out-Null
            if ([string]$release.packageSha256 -cnotmatch '^[0-9a-fA-F]{64}$') {
                throw "$releasePath.packageSha256 must be 64 hexadecimal characters."
            }
        }
    }
}

function Get-EcdsaPublicCoordinatesHex {
    param(
        [Parameter(Mandatory)]
        [Security.Cryptography.ECDsa]$Ecdsa
    )

    $parameters = $Ecdsa.ExportParameters($false)
    if ($null -eq $parameters.Q.X -or $null -eq $parameters.Q.Y -or
        $parameters.Q.X.Length -ne 32 -or $parameters.Q.Y.Length -ne 32) {
        throw 'ECDSA public key is not a P-256 coordinate pair.'
    }
    return [Convert]::ToHexString($parameters.Q.X + $parameters.Q.Y).ToLowerInvariant()
}

function Verify-EcdsaP256Signature {
    param(
        [Parameter(Mandatory)]
        [string]$CoordinatesHex,

        [Parameter(Mandatory)]
        [byte[]]$Digest,

        [Parameter(Mandatory)]
        [byte[]]$Signature
    )

    if ($CoordinatesHex -cnotmatch '^[0-9a-fA-F]{128}$') {
        throw 'Public key coordinates must be 128 hexadecimal characters.'
    }
    $coordinates = [Convert]::FromHexString($CoordinatesHex)
    $parameters = [Security.Cryptography.ECParameters]::new()
    $parameters.Curve = [Security.Cryptography.ECCurve+NamedCurves]::nistP256
    $x = [byte[]]::new(32)
    $y = [byte[]]::new(32)
    [Buffer]::BlockCopy($coordinates, 0, $x, 0, 32)
    [Buffer]::BlockCopy($coordinates, 32, $y, 0, 32)
    $point = [Security.Cryptography.ECPoint]::new()
    $point.X = $x
    $point.Y = $y
    $parameters.Q = $point
    $ecdsa = [Security.Cryptography.ECDsa]::Create()
    try {
        $ecdsa.ImportParameters($parameters)
        return $ecdsa.VerifyHash(
            $Digest,
            $Signature,
            [Security.Cryptography.DSASignatureFormat]::IeeeP1363FixedFieldConcatenation
        )
    }
    finally {
        $ecdsa.Dispose()
    }
}

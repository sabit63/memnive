param(
  [string]$Version,
  [string]$ReleaseDirectory,
  [string]$HomeDirectory = $env:USERPROFILE,
  [switch]$Local,
  [switch]$DryRun,
  [switch]$Yes,
  [switch]$Json,
  [Alias('h')][switch]$Help,
  [string]$LocalCheckout
)
& {
param(
  [hashtable]$BoundParameters,
  [bool]$IsIex,
  [string]$ScriptRoot
)
$OriginalSecurityProtocol = [Net.ServicePointManager]::SecurityProtocol
$State = @{ ExitCode = 70 }
try {
$ErrorActionPreference = 'Stop'
# Handle native failures through LASTEXITCODE even if a PowerShell 7 caller opted into errors.
$PSNativeCommandUseErrorActionPreference = $false
if ($Help) {
  Write-Output 'install.ps1 [-Local | -Version <version>] [-ReleaseDirectory <asset directory>] [-HomeDirectory <absolute home>] [-DryRun | -Yes] [-Json]'
  Write-Output 'Remote installs default to the latest stable release. Local assets require -Version.'
  Write-Output 'Release directories are checked against their SHA256SUMS and manifest hashes; trust their contents.'
  Write-Output '-Local builds this checkout and installs it in the same place as a release.'
  $State.ExitCode = 0
} else {
  $Repository = '@MEMNIVE_RELEASE_REPOSITORY@'
  $Stage = $null
  function Fail([string]$Message, [int]$Code = 70) {
    $State.ExitCode = $Code
    throw $Message
  }
  function Progress([string]$Message) { if (!$Json) { [Console]::Error.WriteLine($Message) } }
  function NormalizeVersion([string]$Value) {
    $Value = $Value -creplace '^v', ''
    if ($Value -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?\z') { Fail 'Invalid release version; use X.Y.Z or vX.Y.Z.' 64 }
    return $Value
  }
  function Open-HttpsResponse([uri]$Uri, [string]$Method) {
    if ($Uri.Scheme -cne 'https') { Fail 'Release downloads must use HTTPS.' }
    $Request = [Net.HttpWebRequest]::Create($Uri)
    $Request.Method = $Method
    $Request.AllowAutoRedirect = $false
    $Request.Timeout = 30000
    $Request.ReadWriteTimeout = 30000
    $Request.UserAgent = 'memnive-installer'
    try { return $Request.GetResponse() }
    catch [Net.WebException] {
      if ($_.Exception.Response) { return $_.Exception.Response }
      throw
    }
  }
  function Resolve-Latest {
    $Uri = [uri]"https://github.com/$Repository/releases/latest"
    $Response = Open-HttpsResponse $Uri 'HEAD'
    try {
      if ([int]$Response.StatusCode -lt 300 -or [int]$Response.StatusCode -ge 400) { Fail 'Could not resolve the latest release; retry or specify -Version.' }
      $Location = $Response.Headers['Location']
    } finally { $Response.Dispose() }
    if (!$Location) { Fail 'Could not resolve the latest release; retry or specify -Version.' }
    try { $Target = [uri]::new($Uri, $Location) } catch { Fail 'Invalid latest release redirect.' 64 }
    $Expected = "https://github.com/$Repository/releases/tag/"
    if ($Target.Scheme -cne 'https' -or $Target.Host -cne 'github.com' -or !$Target.AbsoluteUri.StartsWith($Expected, [StringComparison]::Ordinal)) { Fail 'Invalid latest release redirect.' 64 }
    $Tag = $Target.AbsoluteUri.Substring($Expected.Length)
    if ($Tag.Contains('/') -or $Tag.Contains('?') -or $Tag.Contains('#')) { Fail 'Invalid latest release tag.' 64 }
    if (!$Tag.StartsWith('v', [StringComparison]::Ordinal)) { Fail 'Invalid release tag; expected vX.Y.Z.' 64 }
    return NormalizeVersion $Tag
  }
  function Check-Asset([string]$Path, [long]$Limit) {
    $Item = Get-Item -LiteralPath $Path -Force
    if ($Item -isnot [IO.FileInfo] -or ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
      Fail "Release asset must be a regular file: $Path"
    }
    if ($Item.Length -gt $Limit) { Fail "Release asset exceeds the size limit: $Path" }
  }
  function Fetch([string]$Name) {
    $Destination = Join-Path $Stage $Name
    $Limit = if ($Name -eq 'SHA256SUMS') { 1MB } else { 256MB }
    if ($ReleaseDirectory) {
      $Source = Join-Path $ReleaseDirectory $Name
      Check-Asset $Source $Limit
      Copy-Item -LiteralPath $Source -Destination $Destination
      Check-Asset $Destination $Limit
    }
    else {
      $Uri = [uri]"https://github.com/$Repository/releases/download/v$Version/$Name"
      for ($Hop = 0; $Hop -le 10; $Hop++) {
        $Response = Open-HttpsResponse $Uri 'GET'
        try {
          $Status = [int]$Response.StatusCode
          if ($Status -ge 300 -and $Status -lt 400) {
            $Location = $Response.Headers['Location']
            if (!$Location -or $Hop -eq 10) { Fail "Could not download release asset: $Name." }
            $Next = [uri]::new($Uri, $Location)
            if ($Next.Scheme -cne 'https') { Fail 'Release downloads must use HTTPS.' }
            $Uri = $Next
            continue
          }
          if ($Status -lt 200 -or $Status -ge 300) { Fail "Could not download release asset: $Name (HTTP $Status)." }
          if ($Response.ContentLength -gt $Limit) { Fail "Release asset exceeds the size limit: $Name" }
          $InputStream = $Response.GetResponseStream()
          $Output = [IO.File]::Create($Destination)
          try {
            $Buffer = New-Object byte[] 65536
            $Size = 0L
            $Deadline = [DateTime]::UtcNow.AddMinutes(5)
            while (($Read = $InputStream.Read($Buffer, 0, $Buffer.Length)) -gt 0) {
              if ([DateTime]::UtcNow -gt $Deadline) { Fail "Download timed out: $Name" }
              $Size += $Read
              if ($Size -gt $Limit) { Fail "Release asset exceeds the size limit: $Name" }
              $Output.Write($Buffer, 0, $Read)
            }
          } finally { $InputStream.Dispose(); $Output.Dispose() }
          return
        } finally { $Response.Dispose() }
      }
    }
  }
  function Digest([string]$Name) {
    $Stream = [IO.File]::OpenRead((Join-Path $Stage $Name))
    $Sha = [Security.Cryptography.SHA256]::Create()
    try { [BitConverter]::ToString($Sha.ComputeHash($Stream)).Replace('-', '').ToLowerInvariant() }
    finally { $Sha.Dispose(); $Stream.Dispose() }
  }
  try {
    if (!$HomeDirectory -or ![IO.Path]::IsPathRooted($HomeDirectory)) { Fail "USERPROFILE or HomeDirectory must be absolute: $HomeDirectory" 64 }
    if ($LocalCheckout -and !$ReleaseDirectory) { Fail '-LocalCheckout requires -ReleaseDirectory.' 64 }
    if ($Local) {
      if ($BoundParameters.ContainsKey('Version') -or $BoundParameters.ContainsKey('ReleaseDirectory')) { Fail '-Local cannot be combined with -Version or -ReleaseDirectory.' 64 }
      if (!(Test-Path -LiteralPath (Join-Path $ScriptRoot 'package.json') -PathType Leaf) -or !(Test-Path -LiteralPath (Join-Path $ScriptRoot 'crates/memnive/Cargo.toml') -PathType Leaf)) { Fail '-Local requires install.ps1 from a Memnive checkout.' 64 }
      if ($DryRun) {
        if ($Json) { Write-Output '{"status":"ok","data":{"outcome":"planned","source":"local"}}' }
        else { Write-Output "Build $ScriptRoot and install it in the same place as a release." }
        $State.ExitCode = 0
      } else {
        foreach ($Tool in @('node', 'pnpm', 'cargo')) {
          if (!(Get-Command $Tool -ErrorAction SilentlyContinue)) { Fail "$Tool is required for -Local." }
        }
        Progress 'Building the local checkout...'
        $Arguments = @((Join-Path $ScriptRoot 'scripts/install-local.mjs'))
        if ($BoundParameters.ContainsKey('HomeDirectory')) { $Arguments += @('-HomeDirectory', $HomeDirectory) }
        if ($Yes -or ($IsIex -and !$DryRun)) { $Arguments += '-Yes' }
        if ($Json) { $Arguments += '-Json' }
        # ./install.ps1 -Local runs in this PowerShell, so the command works here
        # without a new terminal. The installer adds it to the user PATH for others.
        $PathBefore = $env:Path
        $Installed = $false
        try {
          if (!$BoundParameters.ContainsKey('HomeDirectory') -and $env:LOCALAPPDATA) {
            $Bin = Join-Path $env:LOCALAPPDATA 'Memnive\bin'
            $env:Path = (@($Bin) + @($env:Path -split ';' | Where-Object { $_ -ne $Bin })) -join ';'
          }
          # Preserve the exit status even when Windows PowerShell 5 wraps stderr.
          $ErrorActionPreference = 'Continue'
          $global:LASTEXITCODE = 70
          & node @Arguments
          $State.ExitCode = $LASTEXITCODE
          $Installed = $State.ExitCode -eq 0
        } finally {
          # A failed or interrupted build leaves this session as it was.
          if (!$Installed) { $env:Path = $PathBefore }
        }
      }
    } else {
      if ($ReleaseDirectory -and !$Version) { Fail '-Version is required with -ReleaseDirectory.' 64 }
      if ($BoundParameters.ContainsKey('Version')) { $Version = NormalizeVersion $Version }
      if (!$Repository -or $Repository.Contains('@')) { Fail 'Use a released installer with a configured repository.' 78 }
      if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { Fail 'Only Windows x64 is supported.' 78 }
      if (!$ReleaseDirectory) {
        $TlsProtocols = [Net.SecurityProtocolType]::Tls12
        if ([Enum]::GetNames([Net.SecurityProtocolType]) -contains 'Tls13') { $TlsProtocols = $TlsProtocols -bor [Net.SecurityProtocolType]::Tls13 }
        [Net.ServicePointManager]::SecurityProtocol = $TlsProtocols
      }
      if (!$Version) {
        Progress 'Resolving the latest stable release...'
        $Version = Resolve-Latest
      }
      Progress "Downloading Memnive $Version (win32-x64)..."
      $Stage = Join-Path ([IO.Path]::GetTempPath()) ('memnive-binary-' + [Guid]::NewGuid().ToString('N'))
      $null = New-Item -ItemType Directory -Path $Stage
      Fetch 'SHA256SUMS'
      Progress 'Verifying release checksums...'
      $Binary = "memnive-$Version-win32-x64.exe"
      $Sums = Get-Content -LiteralPath (Join-Path $Stage 'SHA256SUMS')
      $Asset = "memnive-$Version-win32-x64.tar.gz"
      Fetch $Asset
      $MatchesForAsset = @($Sums | Where-Object { ($_ -split '\s+', 2)[1] -eq $Asset })
      if ($MatchesForAsset.Count -ne 1 -or (Digest $Asset) -ne ($MatchesForAsset[0] -split '\s+', 2)[0]) { Fail "Checksum failed: $Asset" 78 }
      $Tar = Join-Path $env:SystemRoot 'System32\tar.exe'
      if (!(Test-Path -LiteralPath $Tar -PathType Leaf)) { Fail 'tar.exe is required to extract the release archive.' }
      & $Tar -xzf (Join-Path $Stage $Asset) -C $Stage
      if ($LASTEXITCODE -ne 0) { Fail "Could not extract release archive: $Asset" }
      Progress 'Verifying and activating the runtime (preserving settings and memory)...'
      $Arguments = @('__install-runtime', '--release', $Stage, '--repository', $Repository)
      if ($LocalCheckout) { $Arguments += @('--local-checkout', $LocalCheckout) }
      if ($BoundParameters.ContainsKey('HomeDirectory')) { $Arguments += @('--home', $HomeDirectory) }
      if ($DryRun) { $Arguments += '--dry-run' }
      if ($Yes) { $Arguments += '--yes' }
      if ($IsIex -and !$DryRun -and !$Yes) { $Arguments += '--yes' }
      if ($Json) { $Arguments += '--json' }
      # Preserve the exit status even when Windows PowerShell 5 wraps stderr.
      $ErrorActionPreference = 'Continue'
      $global:LASTEXITCODE = 70
      $AddBinToPath = $IsIex -and !$DryRun -and !$BoundParameters.ContainsKey('HomeDirectory') -and $env:LOCALAPPDATA
      if ($AddBinToPath) {
        $PathBefore = $env:Path
        $Installed = $false
        $Bin = Join-Path $env:LOCALAPPDATA 'Memnive\bin'
        try {
          $env:Path = (@($Bin) + @($env:Path -split ';' | Where-Object { $_ -ine $Bin })) -join ';'
          & (Join-Path $Stage $Binary) @Arguments
          $State.ExitCode = $LASTEXITCODE
          $Installed = $State.ExitCode -eq 0
        } finally {
          if (!$Installed) { $env:Path = $PathBefore }
        }
      } else {
        & (Join-Path $Stage $Binary) @Arguments
        $State.ExitCode = $LASTEXITCODE
      }
    }
  } catch {
    [Console]::Error.WriteLine("memnive installer: $($_.Exception.Message)")
  } finally {
    if ($Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue }
  }
}
} finally {
  [Net.ServicePointManager]::SecurityProtocol = $OriginalSecurityProtocol
}
$global:LASTEXITCODE = $State.ExitCode
if (!$IsIex) { exit $State.ExitCode }
if ($State.ExitCode -ne 0) { throw "memnive installer failed with exit code $($State.ExitCode)" }
} ([hashtable]::new($PSBoundParameters)) ([string]::IsNullOrEmpty($PSCommandPath)) $PSScriptRoot

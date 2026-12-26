# Remote installs require GitHub CLI (gh) signed in with gh auth login.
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
$ErrorActionPreference = 'Stop'
# Handle native failures through LASTEXITCODE even if a PowerShell 7 caller opted into errors.
$PSNativeCommandUseErrorActionPreference = $false
if ($Help) {
  Write-Output 'install.ps1 [-Local | -Version <version>] [-ReleaseDirectory <asset directory>] [-HomeDirectory <absolute home>] [-DryRun | -Yes] [-Json]'
  Write-Output 'Remote installs default to the latest stable release. Local assets require -Version.'
  Write-Output 'Remote installs require GitHub CLI (gh) signed in with gh auth login.'
  Write-Output 'Release directories are checked against their SHA256SUMS and manifest hashes; trust their contents.'
  Write-Output '-Local builds this checkout and installs it in the same place as a release.'
  exit 0
}
$Repository = '@MEMNIVE_RELEASE_REPOSITORY@'
$InstallerExitCode = 70
$Stage = $null
function Fail([string]$Message, [int]$Code = 70) {
  $script:InstallerExitCode = $Code
  throw $Message
}
function Progress([string]$Message) { if (!$Json) { [Console]::Error.WriteLine($Message) } }
function NormalizeVersion([string]$Value) {
  $Value = $Value -creplace '^v', ''
  if ($Value -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?\z') { Fail 'Invalid release version; use X.Y.Z or vX.Y.Z.' 64 }
  return $Value
}
function Invoke-Gh {
  $previousPrompt = $env:GH_PROMPT_DISABLED
  $previousNotifier = $env:GH_NO_UPDATE_NOTIFIER
  try {
    $env:GH_PROMPT_DISABLED = '1'
    $env:GH_NO_UPDATE_NOTIFIER = '1'
    # An empty pipeline gives the child EOF even when the installer has interactive stdin.
    @() | & $GhPath @args
  } finally {
    $env:GH_PROMPT_DISABLED = $previousPrompt
    $env:GH_NO_UPDATE_NOTIFIER = $previousNotifier
  }
}
function Fetch([string]$Name) {
  $Destination = Join-Path $Stage $Name
  if ($ReleaseDirectory) { Copy-Item -LiteralPath (Join-Path $ReleaseDirectory $Name) -Destination $Destination }
  else {
    Invoke-Gh release download "v$Version" --repo "github.com/$Repository" --pattern $Name --output $Destination
    if ($LASTEXITCODE -ne 0) { Fail "Could not download release asset: $Name; check the version and network, then retry." }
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
    if ($PSBoundParameters.ContainsKey('Version') -or $PSBoundParameters.ContainsKey('ReleaseDirectory')) { Fail '-Local cannot be combined with -Version or -ReleaseDirectory.' 64 }
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'package.json') -PathType Leaf) -or !(Test-Path -LiteralPath (Join-Path $PSScriptRoot 'crates/memnive/Cargo.toml') -PathType Leaf)) { Fail '-Local requires install.ps1 from a Memnive checkout.' 64 }
    if ($DryRun) {
      if ($Json) { Write-Output '{"status":"ok","data":{"outcome":"planned","source":"local"}}' }
      else { Write-Output "Build $PSScriptRoot and install it in the same place as a release." }
      exit 0
    }
    foreach ($Tool in @('node', 'pnpm', 'cargo')) {
      if (!(Get-Command $Tool -ErrorAction SilentlyContinue)) { Fail "$Tool is required for -Local." }
    }
    Progress 'Building the local checkout...'
    $Arguments = @((Join-Path $PSScriptRoot 'scripts/install-local.mjs'))
    if ($PSBoundParameters.ContainsKey('HomeDirectory')) { $Arguments += @('-HomeDirectory', $HomeDirectory) }
    if ($Yes) { $Arguments += '-Yes' }
    if ($Json) { $Arguments += '-Json' }
    # ./install.ps1 -Local runs in this PowerShell, so the command works here
    # without a new terminal. The installer adds it to the user PATH for others.
    $PathBefore = $env:Path
    $Installed = $false
    try {
      if (!$PSBoundParameters.ContainsKey('HomeDirectory') -and $env:LOCALAPPDATA) {
        $Bin = Join-Path $env:LOCALAPPDATA 'Memnive\bin'
        $env:Path = (@($Bin) + @($env:Path -split ';' | Where-Object { $_ -ne $Bin })) -join ';'
      }
      # Preserve the exit status even when Windows PowerShell 5 wraps stderr.
      $ErrorActionPreference = 'Continue'
      $global:LASTEXITCODE = 70
      & node @Arguments
      $Installed = $LASTEXITCODE -eq 0
    } finally {
      # A failed or interrupted build leaves this session as it was.
      if (!$Installed) { $env:Path = $PathBefore }
    }
    exit $LASTEXITCODE
  }
  if ($ReleaseDirectory -and !$Version) { Fail '-Version is required with -ReleaseDirectory.' 64 }
  if ($PSBoundParameters.ContainsKey('Version')) { $Version = NormalizeVersion $Version }
  if (!$Repository -or $Repository.Contains('@')) { Fail 'Use a released installer with a configured repository.' 78 }
  if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { Fail 'Only Windows x64 is supported.' 78 }
  if (!$ReleaseDirectory) {
    $GhPath = (Get-Command gh.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Path
    if (!$GhPath) { Fail 'gh is required for remote installs; install gh and run gh auth login, or use -ReleaseDirectory with -Version' }
  }
  if (!$Version) {
    Progress 'Resolving the latest stable release...'
    $Tag = @(Invoke-Gh release view --repo "github.com/$Repository" --json tagName --jq .tagName)
    if ($LASTEXITCODE -ne 0) { Fail 'Could not resolve the latest release; retry or specify -Version.' }
    if ($Tag.Count -ne 1 -or !$Tag[0].StartsWith('v', [StringComparison]::Ordinal)) { Fail 'Invalid release tag; expected vX.Y.Z.' 64 }
    $Version = NormalizeVersion $Tag[0]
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
  if ($PSBoundParameters.ContainsKey('HomeDirectory')) { $Arguments += @('--home', $HomeDirectory) }
  if ($DryRun) { $Arguments += '--dry-run' }
  if ($Yes) { $Arguments += '--yes' }
  if ($Json) { $Arguments += '--json' }
  # Preserve the exit status even when Windows PowerShell 5 wraps stderr.
  $ErrorActionPreference = 'Continue'
  $global:LASTEXITCODE = 70
  & (Join-Path $Stage $Binary) @Arguments
  $InstallerExitCode = $LASTEXITCODE
} catch {
  [Console]::Error.WriteLine("memnive installer: $($_.Exception.Message)")
} finally {
  if ($Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue }
}
exit $InstallerExitCode

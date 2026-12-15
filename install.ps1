# comb installer for Windows (PowerShell 5.1+).
#   irm https://raw.githubusercontent.com/seanchenxi/comb/main/install.ps1 | iex
# Options (environment variables):
#   COMB_VERSION      tag to install, e.g. v0.1.0 (default: latest release)
#   COMB_INSTALL_DIR  where to put comb.exe (default: %LOCALAPPDATA%\comb\bin)
#   COMB_REPO         GitHub repository owner/name (default below)
#   COMB_DOWNLOAD_URL base URL holding the release files (mirror, tests)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$repo = if ($env:COMB_REPO) { $env:COMB_REPO } else { 'seanchenxi/comb' }
$version = if ($env:COMB_VERSION) { $env:COMB_VERSION } else { 'latest' }
$installDir = if ($env:COMB_INSTALL_DIR) { $env:COMB_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'comb\bin' }

$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
switch ($arch) {
  'AMD64' { $target = 'x86_64-pc-windows-msvc' }
  'ARM64' { $target = 'aarch64-pc-windows-msvc' }
  default { throw "comb install: unsupported architecture $arch" }
}
$asset = "comb-$target.zip"
$base = if ($version -eq 'latest') { "https://github.com/$repo/releases/latest/download" } else { "https://github.com/$repo/releases/download/$version" }
if ($env:COMB_DOWNLOAD_URL) { $base = $env:COMB_DOWNLOAD_URL }

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("comb-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
  Write-Host "Downloading $asset ($version) from $repo..."
  Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile (Join-Path $tmp $asset)
  Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile (Join-Path $tmp "$asset.sha256")
  $expected = ((Get-Content (Join-Path $tmp "$asset.sha256") -Raw).Trim() -split '\s+')[0].ToLower()
  $actual = (Get-FileHash (Join-Path $tmp $asset) -Algorithm SHA256).Hash.ToLower()
  if ($expected -ne $actual) { throw "comb install: checksum mismatch for $asset" }

  Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath (Join-Path $tmp 'x') -Force
  New-Item -ItemType Directory -Force $installDir | Out-Null
  Copy-Item (Join-Path $tmp 'x\comb.exe') (Join-Path $installDir 'comb.exe') -Force
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (-not (($userPath -split ';') -contains $installDir)) {
  [Environment]::SetEnvironmentVariable('Path', (($userPath.TrimEnd(';'), $installDir) -join ';').TrimStart(';'), 'User')
  $env:Path = "$env:Path;$installDir"
  Write-Host "Added $installDir to your user PATH (open a new terminal to use it everywhere)."
}
Write-Host "comb installed: $(Join-Path $installDir 'comb.exe')"
if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Write-Host 'Note: comb needs git; install it before use.' }

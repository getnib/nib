$ErrorActionPreference = "Stop"

$repo = "getnib/nib"
$installDir = if ($env:NIB_INSTALL_DIR) { $env:NIB_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\nib\bin" }
$version = if ($env:NIB_VERSION) { $env:NIB_VERSION } else { "latest" }
$arch = if ($env:PROCESSOR_ARCHITECTURE) { $env:PROCESSOR_ARCHITECTURE.ToUpperInvariant() } else { "AMD64" }
$target = if ($arch -eq "ARM64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }

if ($version -eq "latest") {
  $baseUrl = "https://github.com/$repo/releases/latest/download"
} else {
  $tag = if ($version.StartsWith("v")) { $version } else { "v$version" }
  $baseUrl = "https://github.com/$repo/releases/download/$tag"
}

$new = $null
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("nib-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

try {
  $sumsPath = Join-Path $tmp "SHA256SUMS.txt"
  Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing

  $line = Get-Content $sumsPath | Where-Object { $_ -match "$target\.zip$" } | Select-Object -First 1
  if (-not $line) {
    if (Get-Command cargo -ErrorAction SilentlyContinue) {
      Write-Host "Prebuilt binary not yet published for $target; installing from source via cargo..."
      cargo install --git "https://github.com/$repo" --locked
      return
    }
    throw "No prebuilt release archive for $target yet. Install with: cargo install --git https://github.com/$repo --locked"
  }

  $parts = $line.Trim() -split "\s+"
  $expected = $parts[0].ToLowerInvariant()
  $asset = $parts[1]
  $zipPath = Join-Path $tmp $asset

  Write-Host "Downloading $asset..."
  Invoke-WebRequest -Uri "$baseUrl/$asset" -OutFile $zipPath -UseBasicParsing

  $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $expected) {
    throw "Checksum mismatch for $asset (expected $expected, got $actual)"
  }

  $extractDir = Join-Path $tmp "extract"
  Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

  New-Item -ItemType Directory -Force -Path $installDir | Out-Null
  $dest = Join-Path $installDir "nib.exe"
  # Try the new binary beside the old one; the old one is replaced only when the new one runs.
  $new = Join-Path $installDir "nib-new-$PID.exe"
  Copy-Item (Join-Path $extractDir "nib.exe") $new -Force
  $ver = $null
  try { $ver = & $new --version } catch { Write-Host "  $_" }
  if (-not $ver -or $LASTEXITCODE -ne 0) {
    throw "The downloaded nib does not run on this system; nothing was replaced. Build from source instead: cargo install --git https://github.com/$repo --locked"
  }
  Move-Item $new $dest -Force

  $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
  $paths = if ($userPath) { $userPath -split ";" } else { @() }
  if ($paths -notcontains $installDir) {
    $newPath = if ($userPath) { "$userPath;$installDir" } else { $installDir }
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    $env:Path = "$env:Path;$installDir"
    Write-Host "Added $installDir to user PATH (open a new terminal if nib is not found)"
  }

  Write-Host "Installed $ver to $dest"
} finally {
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
  if ($new) { Remove-Item -Force -ErrorAction SilentlyContinue $new }
}

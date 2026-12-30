# Looney TV for Windows: installer. Started by "Install Looney TV.cmd" (double-click that, not this file).
#   -Root      where the app goes            (default C:\LooneyTV)
#   -Data      where settings are kept       (default %LOCALAPPDATA%\LooneyTV)
#   -Quiet     ask nothing, make no shortcuts (used for testing)
param(
  [string]$Root = 'C:\LooneyTV',
  [string]$Data = "$env:LOCALAPPDATA\LooneyTV",
  [switch]$Quiet
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$from = Join-Path $PSScriptRoot 'app'

function Say($text, $color = 'Gray') { Write-Host "  $text" -ForegroundColor $color }

try {
  Write-Host ''
  Write-Host '  LOONEY TV - setup' -ForegroundColor White
  Write-Host ''

  if (-not (Test-Path "$from\LooneyTV.exe")) {
    throw "The app files are missing. Download Looney-TV-Windows.zip from the Releases page, right-click it, choose Extract All, then run this again from the extracted folder."
  }
  $exe = Join-Path $Root 'LooneyTV.exe'
  if (Get-Process LooneyTV -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }) {
    throw 'Looney TV is open. Close it, then run this again.'
  }

  # Keep the previous version, so a bad update can be undone
  if (Test-Path $exe) {
    Copy-Item $exe "$Root\LooneyTV.previous.exe" -Force
    Say 'Found an older version. Updating it (your settings are kept).'
  }

  Say '1 of 3  Copying the app...'
  New-Item -ItemType Directory -Force $Root, $Data | Out-Null
  Copy-Item "$from\*" $Root -Recurse -Force

  Say '2 of 3  Your profile name...'
  $profiles = Join-Path $Data 'profiles.json'
  if (-not $Quiet -and -not (Test-Path $profiles)) {
    Write-Host ''
    Say 'Netflix, Hulu and others ask "Who''s watching?". Looney TV can pick you.' 'White'
    Say 'This is only saved on this PC. Press Enter to skip.'
    $main = (Read-Host '  Your profile name').Trim()
    if ($main) {
      $names = [ordered]@{ default = $main }
      $hulu = (Read-Host '  Different name on Hulu? (Enter = the same)').Trim()
      if ($hulu) { $names.hulu = $hulu }
      [IO.File]::WriteAllText($profiles, ($names | ConvertTo-Json), (New-Object Text.UTF8Encoding $false))
    }
    Write-Host ''
  }

  Say '3 of 3  Adding shortcuts...'
  if (-not $Quiet) {
    $shell = New-Object -ComObject WScript.Shell
    foreach ($folder in [Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('Programs')) {
      $s = $shell.CreateShortcut((Join-Path $folder 'Looney TV.lnk'))
      $s.TargetPath = $exe; $s.WorkingDirectory = $Root; $s.IconLocation = "$exe,0"; $s.Description = 'Looney TV'
      $s.Save()
    }
  }

  Write-Host ''
  Say 'Done! Double-click "Looney TV" on your desktop.' 'Green'
  exit 0
}
catch {
  Write-Host ''
  Say "Setup stopped: $($_.Exception.Message)" 'Yellow'
  exit 1
}

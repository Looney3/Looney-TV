# close our own app windows politely (WM_CLOSE), never kill other things
Get-Process LooneyTV,mpv -ErrorAction SilentlyContinue | Where-Object { $_.Path -like 'C:\LooneyTV\*' } | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Start-Sleep 2
Get-Process LooneyTV,mpv -ErrorAction SilentlyContinue | Where-Object { $_.Path -like 'C:\LooneyTV\*' } | Stop-Process -Force

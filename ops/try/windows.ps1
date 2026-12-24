$bin = "$env:LOCALAPPDATA\Programs\nib\bin"; $env:Path = "$bin;$env:Path"
"PowerShell $($PSVersionTable.PSVersion)"
$env:NIB_VERSION = "0.3.11"; irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex; Remove-Item Env:NIB_VERSION
nib -n w "FIRST"; nib wake -n w --in 30m --reason later
"#### does nib run?"; Get-Process nib -ErrorAction SilentlyContinue | Out-String
"#### update while a wake waits"
try { irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex } catch { "ERROR: $_" }
"file still there: $(Test-Path $bin\nib.exe)"; nib --version; nib wake -n w
"#### clear, then nothing runs"; nib wake -n w --clear; Start-Sleep 2; Get-Process nib -ErrorAction SilentlyContinue | Out-String
"#### keep, update, see"
Copy-Item "$env:LOCALAPPDATA\Programs\nib\bin\nib.exe" "$env:LOCALAPPDATA\Programs\nib\bin\nib-old.exe"
try { irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex } catch { "ERROR: $_" }
nib --version; nib -n w "second"; Get-Content C:\calls.log | Select-Object -Last 1
"#### find an agent's number"
$p = Start-Process nib -ArgumentList '-n','busy','"RUN<<ping -n 300 127.0.0.1>>"' -PassThru -WindowStyle Hidden; Start-Sleep 6
"-- as in the text"
Get-Content .nib\agents.jsonl, $HOME\.nib\agents.jsonl -ErrorAction SilentlyContinue | Select-String '"name":"busy"' | Out-String -Width 900
"-- running ones"
Get-Content .nib\agents.jsonl, $HOME\.nib\agents.jsonl -ErrorAction SilentlyContinue | Select-String '"status":"running"' | Out-String -Width 900
$id = (Get-Content .nib\agents.jsonl | ConvertFrom-Json | Where-Object { $_.name -eq "busy" } | Select-Object -Last 1).pid
taskkill /PID $id /T /F; nib wake -n busy --clear
"#### go back"; Start-Sleep 2; Get-Process nib -ErrorAction SilentlyContinue | Out-String
Move-Item "$env:LOCALAPPDATA\Programs\nib\bin\nib-old.exe" "$env:LOCALAPPDATA\Programs\nib\bin\nib.exe" -Force
nib --version; nib -n w "third"; Get-Content C:\calls.log | Select-Object -Last 1

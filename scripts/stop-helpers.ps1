# Stops leftover hidden PowerShell helpers started by PC System Monitoring.
# They are recognised by the helper function name inside their encoded command line.
$ErrorActionPreference = 'SilentlyContinue'

Get-CimInstance Win32_Process -Filter "Name = 'powershell.exe'" | ForEach-Object {
    if ($_.CommandLine -match '-EncodedCommand\s+(\S+)') {
        try {
            $text = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))
            if ($text -match 'function Load-Names') {
                Stop-Process -Id $_.ProcessId -Force
            }
        } catch { }
    }
}

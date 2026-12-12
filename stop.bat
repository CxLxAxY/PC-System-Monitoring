@echo off
rem PC System Monitoring - stop every running instance and its hidden helper processes.
rem Usage: stop.bat            (prints a message when done)
rem        stop.bat quiet      (no output, used by run.bat)
setlocal

taskkill /F /T /IM pc-system-monitoring.exe >nul 2>&1
rem Older builds were called gpu-monitor.exe
taskkill /F /T /IM gpu-monitor.exe >nul 2>&1

rem Remove leftover hidden PowerShell helpers (orphans from older builds)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\stop-helpers.ps1" >nul 2>&1

if /I not "%~1"=="quiet" echo PC System Monitoring has been stopped.
endlocal

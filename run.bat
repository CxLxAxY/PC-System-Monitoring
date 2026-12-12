@echo off
rem PC System Monitoring - stop any old instance (it would lock the .exe), then build and run.
setlocal
cd /d "%~dp0"
call "%~dp0stop.bat" quiet
cargo run --release
endlocal

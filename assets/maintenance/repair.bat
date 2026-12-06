@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0maintenance.ps1" -Operation repair-online
set "result=%errorlevel%"
pause >nul
exit /b %result%

@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0maintenance.ps1" -Operation update-online
set "result=%errorlevel%"
pause
exit /b %result%

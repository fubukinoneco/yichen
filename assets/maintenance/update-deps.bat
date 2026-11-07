@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0maintenance.ps1" -Operation update-deps
set "result=%errorlevel%"
pause
exit /b %result%

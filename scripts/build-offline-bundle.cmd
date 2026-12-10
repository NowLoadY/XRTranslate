@echo off
setlocal
powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-offline-bundle.ps1" %*
exit /b %ERRORLEVEL%

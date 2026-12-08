@echo off
setlocal
powershell -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0build_offline_bundle.ps1" %*
exit /b %ERRORLEVEL%

@echo off
setlocal
title Burmalda AFK Bench ETW Runner
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0run-virage-etw.ps1" %*
set "RC=%errorlevel%"
if not "%RC%"=="0" (
    echo.
    echo [!] Exited with code %RC%.
    pause
)
exit /b %RC%

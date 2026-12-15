@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0analyze-etw.ps1" %*

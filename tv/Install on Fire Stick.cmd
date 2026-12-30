@echo off
title Looney TV setup - Fire Stick
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-on-tv.ps1" -Device firestick
echo.
pause

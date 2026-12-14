@echo off
rem Vice Link dedicated server setup for Windows: double-click it. It asks a few questions, writes
rem the settings, opens the firewall and makes a task that starts the server with Windows.
rem Safe to run again: existing settings and data are kept.
rem "Setup-ViceLink-Server.cmd -DryRun" only shows what it would do.
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Setup-ViceLink-Server.ps1" %*
echo.
pause

@echo off
setlocal
set "MODESTY_DESKTOP_DIR=%~dp0"
if exist "%~dp0..\target\release\modesty-desktop.exe" (
  start "" /B "%~dp0..\target\release\modesty-desktop.exe" %*
) else (
  start "" /B modesty-desktop.exe %*
)

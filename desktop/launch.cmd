@echo off
setlocal
cd /d "%~dp0"
if exist "node_modules\.bin\electron.cmd" (
  start "" /B "node_modules\.bin\electron.cmd" .
) else (
  start "" /B npx electron .
)

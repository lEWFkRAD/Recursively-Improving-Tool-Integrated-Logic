@echo off
cd /d "%~dp0"
"%~dp0node_modules\.bin\electron.cmd" --enable-transparent-visuals "%~dp0hologram-main.js" %*

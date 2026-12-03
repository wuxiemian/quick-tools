@echo off
setlocal
pushd "%~dp0"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1"
set "result=%ERRORLEVEL%"
popd
echo.
if not "%result%"=="0" (
    echo QuickTools installation failed. Exit code: %result%.
) else (
    echo QuickTools installation completed.
)
pause
exit /b %result%

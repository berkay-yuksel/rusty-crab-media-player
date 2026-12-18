@echo off
rem Rusty Crab Media Player - builds the app and the Windows installer
rem Output: installer\RustyCrab-<version>-Windows-x64-Setup.exe
cd /d "%~dp0"

echo [1/2] Building the app (cargo build --release)...
cargo build --release
if errorlevel 1 (
  echo.
  echo Build failed. Check the error above.
  pause
  exit /b 1
)

rem Find the Inno Setup compiler (ISCC.exe): PATH first, then the usual
rem install folders, whatever the version ("Inno Setup 6", "Inno Setup 7", ...)
set "ISCC="
for /f "delims=" %%i in ('where ISCC.exe 2^>nul') do if not defined ISCC set "ISCC=%%i"
for /d %%d in ("%ProgramFiles(x86)%\Inno Setup*" "%ProgramFiles%\Inno Setup*" "%LOCALAPPDATA%\Programs\Inno Setup*") do (
  if not defined ISCC if exist "%%~d\ISCC.exe" set "ISCC=%%~d\ISCC.exe"
)
if not defined ISCC (
  echo.
  echo Inno Setup was not found.
  echo Download and install it from https://jrsoftware.org/isdl.php
  echo then run this file again.
  pause
  exit /b 1
)

rem Version: the first  version = "x.y.z"  line in Cargo.toml
set "APPVER="
for /f "tokens=2 delims==" %%v in ('findstr /b /c:"version" Cargo.toml') do if not defined APPVER set "APPVER=%%~v"
set "APPVER=%APPVER: =%"
set "APPVER=%APPVER:"=%"

echo [2/2] Creating the installer (version %APPVER%)...
"%ISCC%" /DAppVer=%APPVER% installer.iss
if errorlevel 1 (
  echo.
  echo Creating the installer failed. Check the error above.
  pause
  exit /b 1
)

echo.
echo Done: installer\RustyCrab-%APPVER%-Windows-x64-Setup.exe
explorer installer
pause

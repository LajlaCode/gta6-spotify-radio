@echo off
rem Builds vi_radio.asi on Windows. Needs Rust (https://rustup.rs) with the MSVC build tools it offers to install.
cd /d "%~dp0asi" || exit /b 1
cargo build --release --locked || (pause & exit /b 1)
copy /y target\release\vi_radio.dll "%~dp0vi_radio.asi" >nul
if not exist "%~dp0vi_radio.toml" copy /y "%~dp0vi_radio.toml.example" "%~dp0vi_radio.toml" >nul
echo.
echo Built: %~dp0vi_radio.asi  (copy it and icon_rgba.bin / vi_radio.toml into your mod loader's folder)
pause

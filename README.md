# Lumen

A small, fast screenshot and screen recording tool for Windows 11, written in Rust.

- **PrtScn**: drag to capture. A notification opens the text recognised in it.
- **Hold PrtScn**: record the screen. Press it again, or click the dot, to stop.
- Recording goes through the graphics card (Windows.Graphics.Capture and the hardware encoder), with H.264 or HEVC.
- The Lumen window lists screenshots and videos, deletes to the Recycle Bin and holds the settings.

## Build

Needs Rust and the Visual Studio C++ build tools.

    cargo build --release

Run `target\release\sniptext.exe` under a file name containing "setup" (for example `LumenSetup.exe`) to install.

Made by Arxhsz.

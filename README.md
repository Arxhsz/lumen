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

## Sound

Videos carry what the PC plays and the microphone, mixed. Choose Off, PC, Mic or Both in Settings.

## Sharing

The share button on a screenshot or video encrypts it on this PC (AES-256-GCM, new key each time) and uploads it to the public `lumen-share` repository of the account `gh` is signed in to. The key is only in the link. Links last 1 hour, 1 day or 7 days; expired ones are removed while Lumen is running. The page that opens them is in `share-page/`.

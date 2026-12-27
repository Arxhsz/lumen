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

The share button on a screenshot or video makes a link that works for **1 hour**. The file is encrypted on your PC (AES-256-GCM, a new key each time) before it is uploaded, and the key is only in the link. Videos up to 400 MB go up as they are, in pieces; bigger ones are made smaller first.

Everyone shares through their **own** GitHub account. One-time setup:

1. Install [GitHub CLI](https://cli.github.com).
2. Run `gh auth login` and sign in.
3. Press share. Lumen asks before creating a public `lumen-share` repository on your account, turns on GitHub Pages for it, and gives you the link. The first time takes a minute or two.

Others can see when you share and how big the file is, not what it is. Expired clips are removed while Lumen is running; the page refuses them on time either way. After "Stop all links", links can keep loading for about 5 minutes because of GitHub's cache. GitHub is not a file host, so keep sharing modest.

## Build

    cargo build --release

Copy `target/release/sniptext.exe` to `LumenSetup.exe` and run it to install.

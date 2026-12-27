# Lumen

A small, fast screenshot and screen recording tool for Windows 11, written in Rust.

- **PrtScn**: drag to capture. A notification opens the text recognised in it.
- **Hold PrtScn**: record the screen. Press it again, or click the dot, to stop.
- Recording goes through the graphics card (Windows.Graphics.Capture and the hardware encoder), with H.264 or HEVC.
- The Lumen window lists screenshots and videos, deletes to the Recycle Bin and holds the settings.

## Build

Needs Rust and the Visual Studio C++ build tools.

    cargo build --release

Run `target\release\lumen.exe` under a file name containing "setup" (for example `LumenSetup.exe`) to install.

Made by Arxhsz.

## Sound

Videos carry what the PC plays and the microphone, mixed. Choose Off, PC, Mic or Both in Settings.

## Screenshots

PrtScn: drag a box. Shift + PrtScn: the whole screen, without any overlay.
Ctrl + PrtScn: copy the text in a box. Click a screenshot to **Crop** it.

## Clipping

Turn on **Always-on clipping** under *Settings > Clipping*. Lumen keeps the last 3
minutes of the screen and sound in memory (nothing is written to disk) and the
clip key (F8 unless you change it; you can have up to three) saves it.

- **Let me choose**: a window opens to trim from 5 seconds to 3 minutes.
- **Save right away**: the chosen length is saved at once.
- **Auto clip kills (beta, off by default)**: reads kill messages on screen in
  popular shooters and a few other games. Add games and phrases with *Kill words and games*. It only
  looks at the picture; it does not touch the game. It will miss kills that show
  no matching text.

The clip records the window you are using. The clip window plays the chosen
part, with a playhead you can drag, and lets you keep the PC sound, the
microphone, both or neither. Closing it without saving keeps the whole clip.
Kill clips are always 30 seconds and are marked **Kill**.

Clips are listed under *Clips*, where they can be trimmed again, renamed, given
a nickname, and shared like videos. They use the frame rate, codec and bitrate
from *General*. At 32 Mbps the last 3 minutes can take about 750 MB of memory
while a game is busy; a lower bitrate takes less.

## Sharing

The share button on a screenshot or video makes a link that works for **4 minutes**. The file is encrypted on your PC (AES-256-GCM, a new key each time) before it is uploaded, and the key is only in the link. Videos up to 400 MB go up as they are, in pieces; bigger ones are made smaller first.

Everyone shares through their **own** GitHub account. One-time setup:

1. Install [GitHub CLI](https://cli.github.com).
2. Run `gh auth login` and sign in.
3. Press share. Lumen asks before creating a public `lumen-share` repository on your account, turns on GitHub Pages for it, and gives you the link. The first time takes a minute or two.

Others can see when you share and how big the file is, not what it is. Expired clips are removed while Lumen is running; the page refuses them on time either way. After "Stop all links", links can keep loading for about 5 minutes because of GitHub's cache. GitHub is not a file host, so keep sharing modest.

## Build

    cargo build --release

Copy `target/release/lumen.exe` to `LumenSetup.exe` and run it to install.

## More

- **Watch inside Lumen:** click a video or clip to play it, with full screen (F), space to pause and the arrow keys to jump.
- **Live lists:** new screenshots, videos and clips appear while the page is open.
- **Clipping indicator:** a small logo shows while clipping is on. Clicks pass through it, and it is left out of recordings.
- **Search:** find screenshots by the words in them or their names. Turn on **Find objects** (Settings, then More) to also search for things, like "car" or "city". A small model built into Lumen does it on your PC, run by Windows itself; it gives its memory back after a minute of rest.
- **Sounds, tooltips and a key for Clips:** soft sounds you can turn off, button names on hover, and your own shortcut that opens Lumen on Clips.
- **Quit Lumen** (tray menu) closes everything and stops clipping.
- **Installer:** offers Install, Update or Reinstall, a start-at-sign-in switch, and Uninstall.

Pictures in the tutorial come from free games; see [CREDITS.md](CREDITS.md).

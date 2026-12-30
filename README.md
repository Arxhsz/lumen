<div align="center">

<img src="logo.png" alt="Lumen logo" width="96">

# Lumen

**Screenshots, copyable text, screen recording and clipping for Windows.**

![Rust](https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white)
![Windows 11](https://img.shields.io/badge/Windows_11-000000?style=for-the-badge)
![No account to capture](https://img.shields.io/badge/No_account_to_capture-000000?style=for-the-badge)

[Screenshots](#screenshots) &nbsp;|&nbsp; [Recording](#recording) &nbsp;|&nbsp; [Clipping](#clipping) &nbsp;|&nbsp; [Search](#search) &nbsp;|&nbsp; [Sharing](#sharing) &nbsp;|&nbsp; [Keys](#keys) &nbsp;|&nbsp; [Install](#install)

<img src="tutorial/screenshots.png" alt="The Screenshots page" width="760">

</div>

---

The first time the app opens, a short welcome with the logo shows while it loads.

## Screenshots

Screenshots are saved in `Pictures\Lumen`, videos in `Videos\Lumen` and clips in `Videos\Lumen Clips`.

Press **PrtScn** and drag a box. The picture is saved and copied, and its text can be copied from the same window.

<img src="tutorial/words.png" alt="A screenshot with its text ready to copy" width="640">

- Copy all of the text, or only what you highlight.
- Crop, copy the picture, show the file, or take another.
- Give any screenshot, video or clip a nickname, or rename the file, with the usual selecting, copy, paste and arrow keys.

## Recording

**Hold PrtScn** to record the screen. Press it again, or click the white stop button, to finish.

<img src="tutorial/videos.png" alt="The Videos page" width="640">

- Uses the graphics card (Windows.Graphics.Capture and the hardware encoder), with H.264 or HEVC.
- Records what the PC plays, the microphone, both, or neither.
- Watch, trim, rename and delete inside Lumen. **Delete** removes the file under the mouse or the selection (press twice), **Page Up** and **Page Down** scroll, **Esc** drops a selection.
- Saving a trim asks: as a new one, or over the original (which goes to the Recycle Bin). *Settings, Recording* can make it always do one of the two.

## Clipping

Turn on **Always-on clipping** under *Settings > Clipping*. Lumen keeps the last 3 minutes of screen and sound in a small rolling folder on disk, and the clip key (F8 to begin with, up to three keys) saves it.

<img src="tutorial/setup.png" alt="Clipping settings" width="640">

<img src="tutorial/trim.png" alt="The clip window" width="480">

- A notification appears as soon as you press the key.
- Clicking the logo in the top right corner does the same as the key.
- **Let me choose:** a window opens at once to keep from 5 seconds to 3 minutes.
- **Save right away:** your chosen length is saved at once.
- **Auto clip kills (beta, off by default):** reads kill messages on screen in about 70 games. Lines saying someone else got the kill, or that you died, do not count. It only looks at the picture and never touches the game, so it misses kills that show no matching text. Add games and phrases under *Kill words and games*.
- Lumen's own chimes are left out of what you record. A microphone can still pick them up from speakers.
- Click the corner logo to save a clip, or drag it wherever you like.
- A faint logo in the corner glints, together with the one in the app, while clipping is really recording. If it stops glinting, clipping has stopped. The corner logo never appears in your recordings.
- Keeping them on disk saves memory but writes while clipping is on: up to about 14 GB an hour at 32 Mbps with a busy screen. A lower bitrate writes less. The files are removed as they age and when clipping stops.

<img src="tutorial/clips.png" alt="The Clips page" width="640">

## Search

Find screenshots by their names or the words in them. Turn on **Find objects** (*Settings > More*) to also search for things, like "car" or "city". A small model built into Lumen does it on your PC, using the processor, so no graphics card is needed. New screenshots are read quietly in the background as they are saved, and large folders cost little memory.

## Sharing

The share button makes a link that works for **4 minutes**. The cross on the upload card stops it. Heavy videos are sent as a lighter copy (1080p, 8 Mbps), which uploads several times faster; the copy is deleted afterwards. The file is encrypted on your PC (AES-256-GCM, a new key each time) before it is uploaded, and the key is only in the link.

Everyone shares through their **own** GitHub account. Set it up once:

1. Install [GitHub CLI](https://cli.github.com).
2. In Lumen, open *Settings > More* and press **Sign in** beside GitHub.
3. Press share. A card shows the progress until the link is ready. Lumen asks before creating a public `lumen-share` repository on your account, then gives you the link. The first time takes a minute or two.

*Settings > Links* lists your last nine shares and when you made them. It keeps file names and times only, never the links. A long error on the share card has a **Show more** button.

Others can see when you share and how big the file is, not what it is. Videos up to 400 MB go up as they are; bigger ones are made smaller first. Expired links are refused on time, and the files are removed while Lumen is running. After **Stop all links**, a link can keep loading for about 5 minutes because of GitHub's cache. GitHub is not a file host, so keep sharing modest.

## Quiet

While Windows is in Do Not Disturb, presenting, or running a full screen game, Lumen shows no popups, apart from the progress card of a share you started. Screenshots are still saved and copied. Turn this off with *Follow Do Not Disturb* under *Settings > More*, where the interface sounds have their own switch too.

## Keys

| Key | What it does |
|---|---|
| PrtScn | Screenshot of a box |
| Shift + PrtScn | Screenshot of the whole screen |
| Ctrl + PrtScn | Copy the text in a box |
| Hold PrtScn | Start recording; press again to stop |
| F8 | Save a clip (changeable) |

You can also set a key that opens your clips, under *Settings > Clipping*.

## Install

1. Build it (below).
2. Copy `target/release/lumen.exe` to `LumenSetup.exe` and open it.

The installer offers Install, Update or Reinstall, a start-at-sign-in switch, and Uninstall, which puts the Snipping Tool key back.

## Auto kill clips

Lumen reads the screen in games Windows knows about (and the ones listed) and saves a 30 second clip when a kill message appears. It cannot see kills that are shown only as icons.

- **Shared list:** [`database/kills.json`](database/kills.json), with a section for each game, is downloaded every hour. [`database/kills.txt`](database/kills.txt) is the plain copy older versions read.
- **Learning:** when you save a clip yourself and a new kill message was on screen three separate times, it is added to your words. Change them under *Settings, Clipping, Kill words*.
- **Sharing:** *Share* next to Kill words opens a GitHub issue with only the learned phrases and game names, for you to send or close. Approved ones join the shared list.
- Screen text is read on your PC and thrown away. Nothing from your screen is uploaded.

## Starting over

Under *Settings, General*, next to *Start over*:

- **Factory reset:** settings go back to new and clips are removed. Screenshots and videos stay.
- **Wipe all media:** removes every screenshot, video and clip. Settings stay.

Both ask first, and files go to the Recycle Bin.

## External drives and NAS

Save folders can be on an external drive, a disk image or a network share. Videos and clips are written on the PC first, then moved across. If the folder cannot be reached they stay on the PC and move when it is back.

## Which screen is clipped

By default clipping follows the window you are using. *Settings, Clipping, Screen to clip* can hold it to one screen instead; screens are numbered left to right.

## Voice commands

Switch on *Settings, Clipping, Voice commands*, then talk to it:

| Say "Lumen", then | What happens |
| --- | --- |
| clip that, clip this, clip it, save that, make a clip | Saves a clip of your chosen length, with clipping on |
| record, start recording, record my screen | Starts recording the screen |
| stop recording, stop, end recording, finish recording | Stops it |
| screenshot, take a screenshot, take a picture, capture the screen | Saves the whole screen |
| copy text, copy the text, grab the text | Drag a box and its text is copied |
| share clip, share that, send the clip | Shares the newest clip and copies its link |
| share video, share my video, share recording | Shares the last recording and copies its link |
| share screenshot, share my screenshot, share the picture | Shares the last screenshot and copies its link |

"Hey Lumen" and "Okay Lumen" work too.

You can also say "Lumen" alone, wait for the chime and the corner logo to light up, then say the command within 6 seconds. Nothing happens without "Lumen" first.

It uses the speech recognition built into Windows, so it needs the English (US) speech pack. It runs on your PC, and nothing you say is kept or sent. While it is on, your microphone is in use and Windows shows its microphone mark. Very similar words can set it off now and then.

## Microphone

*Settings, Clipping, Microphone* picks which one videos and clips record: click to step through them. The bar moves when you talk, and turns red if it is muted. A clip saved while it is muted tells you. The slider beside it sets how loud your mic is in videos and clips, from 0% to 200%; your Windows setting is left alone, and clipping carries on while you change it.

## What's new

After an update Lumen shows what changed. Every version is listed in [CHANGELOG.md](CHANGELOG.md), and in the app under *Settings, General, What's new*.

## Performance overlay

*Settings, Overlay* puts FPS, frame time, 1% low, processor, graphics card and memory on screen, each with a small graph. Drag it where you like and pin it; pinned, clicks go through it. Pick what it shows. It is off until you switch it on.

**Make it yours** with *Customize*, on a live preview. Drag a number wherever you want it, click it to change just that one, and pull its white corner to resize it. *Simple* has colour, size and background; *Advanced* adds any colour, names, details and graphs, corners, spacing, shadow and fonts. Start from *Full panel*, *One line* or *Just a number*, save designs of your own (every preset, the templates too, can be removed), and press *Undo* if a change was a mistake.

<img src="tutorial/overlay.png" alt="The overlay settings" width="640">

<img src="tutorial/customize.png" alt="Changing the panel by hand" width="640">

- It reads whichever game is in front: one Lumen knows, or anything full screen. With *Only in games* off, any window.
- It does not put anything inside the game. FPS is what the game itself draws, even above your monitor's refresh rate, as reported by Windows. That needs your Windows account to be in the *Performance Log Users* group, which most are not to begin with: *Settings, Overlay, Allow* adds you (Windows asks for an administrator once; sign out and back in after). Members can also let the programs they run record Windows' activity traces; uninstalling Lumen takes you out again if Lumen added you. Without it, and for games Windows cannot report on, the panel counts what reaches the screen and says *on screen*.
- It is never in your recordings, and cannot draw over old-style exclusive full screen.

## Updates

The version is shown beside the name in the app. Lumen checks the GitHub releases when it starts and every 30 seconds, and asks before updating. **Automatic updates** (Settings, General) installs a new version by itself while you are away from the PC. The download is checked against the SHA-256 published with the release.

To publish a release, run `release.ps1`, tag it `vX.Y.Z`, attach the two files from `dist\`, and mark it latest.

## Build

Needs [Rust](https://rustup.rs) and the [Visual Studio C++ build tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/).

```
cargo build --release
```

The app is written in Rust. The page that opens a shared link is HTML and JavaScript, because it runs in a browser.

---

<div align="center">

Made by [Arxhsz](https://github.com/Arxhsz) &nbsp;|&nbsp; Pictures use art from free games: [credits](CREDITS.md)

</div>

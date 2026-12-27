//! Plays a video inside the Lumen window. The window draws the controls; this
//! holds the picture and the sound.
use crate::trim::Streams;
use std::time::Instant;
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const SECOND: i64 = 10_000_000;

pub struct Viewer {
    pub path: String,
    pub name: String,
    pub head: i64,
    pub length: i64,
    pub playing: bool,
    pub failed: bool,
    starting: bool,
    since: Instant, // when playing last began
    player: Option<IMFPMediaPlayer>,
    screen: HWND, // the child window the picture goes in
}

impl Viewer {
    pub fn open(parent: HWND, path: &str, name: String) -> Result<Viewer> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            // A plain static window lets clicks through to Lumen.
            const BLACK: u32 = 0x4;
            let screen = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_CHILD | WINDOW_STYLE(BLACK), 0, 0, 16, 9, Some(parent), None, None, None,
            )?;
            let mut viewer = Viewer {
                path: path.to_string(),
                name,
                head: 0,
                length: 0,
                playing: false,
                failed: false,
                starting: true,
                since: Instant::now(),
                player: None,
                screen,
            };
            viewer.failed = viewer.load().is_err();
            viewer.starting = !viewer.failed;
            Ok(viewer)
        }
    }

    fn load(&mut self) -> Result<()> {
        unsafe {
            let mut player = None;
            MFPCreateMediaPlayer(PCWSTR::null(), false, MFP_OPTION_NONE, None, Some(self.screen), Some(&mut player))?;
            let player = player.ok_or(E_FAIL)?;
            let mut item = None;
            player.CreateMediaItemFromURL(&HSTRING::from(&self.path), true, 0, Some(&mut item))?;
            let item = item.ok_or(E_FAIL)?;
            // Clips keep separate tracks; play the one with everything in it.
            let found = Streams::of(&MFCreateSourceReaderFromURL(&HSTRING::from(&self.path), None)?);
            let heard = found.heard(None);
            for track in [found.mix, found.pc, found.mic].into_iter().flatten() {
                item.SetStreamSelection(track, Some(track) == heard)?;
            }
            player.SetMediaItem(&item)?;
            self.player = Some(player);
            Ok(())
        }
    }

    pub fn place(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.screen, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
            if let Some(player) = &self.player {
                let _ = player.UpdateVideo();
            }
        }
    }

    pub fn toggle(&mut self) {
        let Some(player) = &self.player else { return };
        unsafe {
            if self.playing {
                self.playing = player.Pause().is_err();
            } else {
                if self.head >= self.length - SECOND / 5 {
                    self.head = 0;
                }
                let _ = player.SetPosition(&MFP_POSITIONTYPE_100NS, &PROPVARIANT::from(self.head));
                self.playing = player.Play().is_ok();
                self.since = Instant::now();
            }
        }
    }

    /// `part` of the way through, from 0 to 1.
    pub fn seek(&mut self, part: f32) {
        let Some(player) = &self.player else { return };
        self.head = (part.clamp(0.0, 1.0) as f64 * self.length as f64) as i64;
        unsafe {
            let _ = player.SetPosition(&MFP_POSITIONTYPE_100NS, &PROPVARIANT::from(self.head));
        }
    }

    /// Starts once the file is ready and follows along. True to draw again.
    pub fn poll(&mut self) -> bool {
        let Some(player) = self.player.clone() else { return false };
        unsafe {
            if self.starting {
                let length = player.GetDuration(&MFP_POSITIONTYPE_100NS).ok().and_then(|d| i64::try_from(&d).ok());
                if let Some(length) = length {
                    if player.Play().is_ok() {
                        (self.length, self.starting, self.playing) = (length, false, true);
                        self.since = Instant::now();
                        let _ = ShowWindow(self.screen, SW_SHOWNA);
                        return true;
                    }
                }
            } else if self.playing {
                // Play takes a moment; until then it still reads as stopped.
                let settled = self.since.elapsed().as_millis() > 700;
                if settled && player.GetState().is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_STOPPED) {
                    (self.playing, self.head) = (false, self.length);
                    return true;
                }
                let at = player.GetPosition(&MFP_POSITIONTYPE_100NS).ok().and_then(|p| i64::try_from(&p).ok());
                if let Some(at) = at.filter(|at| (at - self.head).abs() >= SECOND / 12) {
                    self.head = at;
                    return true;
                }
            }
        }
        false
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        unsafe {
            if let Some(player) = self.player.take() {
                let _ = player.Shutdown();
            }
            let _ = DestroyWindow(self.screen);
            let _ = MFShutdown();
        }
    }
}

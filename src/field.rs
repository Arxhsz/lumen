//! One line of text that edits the way people expect: a caret, a selection,
//! the arrow keys, and cut, copy and paste.
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

const LONGEST: usize = 60;

pub struct Field {
    text: Vec<char>,
    pub cursor: usize,
    pub anchor: usize, // the other end of the selection
    pub limit: usize,
}

impl Field {
    /// Starts with everything selected, so typing replaces it.
    pub fn new(text: &str) -> Field {
        let text: Vec<char> = text.chars().take(LONGEST).collect();
        Field { cursor: text.len(), anchor: 0, limit: LONGEST, text }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn until(&self, end: usize) -> String {
        self.text[..end.min(self.text.len())].iter().collect()
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn selection(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }

    /// Puts the caret at `at`; with `extend` the selection stretches to it.
    pub fn place(&mut self, at: usize, extend: bool) {
        self.cursor = at.min(self.text.len());
        if !extend {
            self.anchor = self.cursor;
        }
    }

    fn replace(&mut self, with: impl Iterator<Item = char>) {
        let (from, to) = self.selection();
        self.text.drain(from..to);
        let mut at = from;
        for c in with.filter(|c| !c.is_control()) {
            if self.text.len() >= self.limit {
                break;
            }
            self.text.insert(at, c);
            at += 1;
        }
        self.place(at, false);
    }

    /// Where Ctrl with an arrow lands: the start of the next word that way.
    fn word(&self, back: bool) -> usize {
        let gap = |i: usize| !self.text[i].is_alphanumeric();
        let mut at = self.cursor;
        if back {
            while at > 0 && gap(at - 1) {
                at -= 1;
            }
            while at > 0 && !gap(at - 1) {
                at -= 1;
            }
        } else {
            while at < self.text.len() && !gap(at) {
                at += 1;
            }
            while at < self.text.len() && gap(at) {
                at += 1;
            }
        }
        at
    }

    /// A typed character, Backspace included.
    pub fn typed(&mut self, code: u32) {
        let (from, to) = self.selection();
        match code {
            8 | 127 => {
                if from == to {
                    // Ctrl+Backspace arrives as 127 and takes a whole word.
                    self.anchor = if code == 127 { self.word(true) } else { self.cursor.saturating_sub(1) };
                }
                self.replace(std::iter::empty());
            }
            code => {
                if let Some(c) = char::from_u32(code).filter(|c| !c.is_control()) {
                    self.replace(std::iter::once(c));
                }
            }
        }
    }

    /// A key that is not a character: moving, deleting and the clipboard.
    pub fn key(&mut self, window: HWND, key: u32, control: bool, shift: bool) {
        let (from, to) = self.selection();
        let end = self.text.len();
        match key {
            // Left and right. Without Shift a selection collapses to that side.
            0x25 if from != to && !shift && !control => self.place(from, false),
            0x27 if from != to && !shift && !control => self.place(to, false),
            0x25 => self.place(if control { self.word(true) } else { self.cursor.saturating_sub(1) }, shift),
            0x27 => self.place(if control { self.word(false) } else { self.cursor + 1 }, shift),
            0x24 | 0x26 => self.place(0, shift),   // Home, up
            0x23 | 0x28 => self.place(end, shift), // End, down
            0x2E => {
                // Delete
                if from == to {
                    self.anchor = if control { self.word(false) } else { (self.cursor + 1).min(end) };
                }
                self.replace(std::iter::empty());
            }
            0x41 if control => (self.anchor, self.cursor) = (0, end),
            0x43 | 0x58 if control && from != to => {
                let chosen: String = self.text[from..to].iter().collect();
                if crate::image::copy_text(window, &chosen).is_ok() && key == 0x58 {
                    self.replace(std::iter::empty());
                }
            }
            0x56 if control => {
                if let Some(text) = pasted(window) {
                    self.replace(text.chars());
                }
            }
            _ => {}
        }
    }
}

/// The words on the clipboard, if any.
fn pasted(window: HWND) -> Option<String> {
    const UNICODE_TEXT: u32 = 13;
    unsafe {
        OpenClipboard(Some(window)).ok()?;
        let text = GetClipboardData(UNICODE_TEXT).ok().and_then(|data| {
            let memory = HGLOBAL(data.0);
            let start = GlobalLock(memory) as *const u16;
            if start.is_null() {
                return None;
            }
            let room = std::slice::from_raw_parts(start, GlobalSize(memory) / 2);
            let length = room.iter().position(|&c| c == 0).unwrap_or(room.len()).min(500);
            let text = String::from_utf16_lossy(&room[..length]);
            let _ = GlobalUnlock(memory);
            Some(text)
        });
        let _ = CloseClipboard();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selecting() {
        let window = HWND::default();
        let mut field = Field::new("red car");
        field.key(window, 0x41, true, false); // Ctrl+A
        assert_eq!(field.selection(), (0, 7));
        field.typed('a' as u32); // typing replaces it
        assert_eq!(field.text(), "a");
        let mut field = Field::new("red car");
        field.place(7, false);
        field.key(window, 0x25, false, true); // Shift+Left
        field.key(window, 0x25, true, true); // Ctrl+Shift+Left
        assert_eq!(field.selection(), (4, 7));
        field.typed(8);
        assert_eq!(field.text(), "red ");
    }
}

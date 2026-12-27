//! The captured picture: save it, copy it, read its text.
use windows::core::{Result, GUID, HSTRING, PWSTR};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{E_FAIL, GENERIC_WRITE, HANDLE, HWND};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;

/// BGRA pixels, top row first, fully opaque.
#[derive(Clone)]
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Where Windows keeps one of the user's folders.
pub fn known_folder(id: &GUID) -> Result<String> {
    unsafe {
        let raw: PWSTR = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let path = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as _));
        Ok(path)
    }
}

/// Pictures\Screenshots\Screenshot <date> <time>.png
pub fn new_path() -> Result<String> {
    let folder = crate::config::load()?.pictures;
    unsafe {
        std::fs::create_dir_all(&folder).map_err(|_| windows::core::Error::from(E_FAIL))?;
        let t = GetLocalTime();
        let name = format!(
            "{folder}\\Screenshot {:04}-{:02}-{:02} {:02}.{:02}.{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        // Two in the same second must not write over each other.
        Ok((1..)
            .map(|n| if n == 1 { format!("{name}.png") } else { format!("{name} ({n}).png") })
            .find(|path| !std::path::Path::new(path).exists())
            .unwrap_or_default())
    }
}

fn wic() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

impl Shot {
    /// A saved screenshot, back in memory.
    pub fn load(path: &str) -> Result<Shot> {
        unsafe {
            let factory = wic()?;
            let decoder = factory.CreateDecoderFromFilename(
                &HSTRING::from(path), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand,
            )?;
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(&decoder.GetFrame(0)?, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (mut width, mut height) = (0, 0);
            converter.GetSize(&mut width, &mut height)?;
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            converter.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
            Ok(Shot { width, height, pixels })
        }
    }

    /// A picture built into the program.
    pub fn decode(data: &[u8]) -> Result<Shot> {
        unsafe {
            let factory = wic()?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(data)?;
            let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            let converter = factory.CreateFormatConverter()?;
            converter.Initialize(&decoder.GetFrame(0)?, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (mut width, mut height) = (0, 0);
            converter.GetSize(&mut width, &mut height)?;
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            converter.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
            Ok(Shot { width, height, pixels })
        }
    }

    /// Saves a new screenshot at the size chosen in the settings.
    pub fn save_chosen(&self, path: &str) -> Result<()> {
        let limit = crate::config::load().map_or(0, |s| s.shot_size);
        let (width, height) = (self.width, self.height);
        if limit == 0 || width.min(height) <= limit {
            return self.save_png(path);
        }
        let (small_w, small_h) = crate::config::fit((width, height), limit);
        let mut pixels = vec![0u8; small_w as usize * small_h as usize * 4];
        unsafe {
            let factory = wic()?;
            let source = factory.CreateBitmapFromMemory(width, height, &GUID_WICPixelFormat32bppBGRA, width * 4, &self.pixels)?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, small_w, small_h, WICBitmapInterpolationModeHighQualityCubic)?;
            scaler.CopyPixels(std::ptr::null(), small_w * 4, &mut pixels)?;
        }
        Shot { width: small_w, height: small_h, pixels }.save_png(path)
    }

    pub fn save_png(&self, path: &str) -> Result<()> {
        unsafe {
            let factory = wic()?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            let mut options = None;
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let frame = frame.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            frame.Initialize(None)?;
            frame.SetSize(self.width, self.height)?;
            let mut format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format)?;
            frame.WritePixels(self.height, self.width * 4, &self.pixels)?;
            frame.Commit()?;
            encoder.Commit()
        }
    }

    /// Enlarged copy with a margin: small text reads much better that way.
    fn for_reading(&self, max: u32) -> Result<(u32, u32, Vec<u8>)> {
        let scale = (max as f32 / self.width.max(self.height) as f32).min(3.0);
        let width = ((self.width as f32 * scale) as u32).max(1);
        let height = ((self.height as f32 * scale) as u32).max(1);
        let mut scaled = vec![0u8; (width * height * 4) as usize];
        unsafe {
            let factory = wic()?;
            let source = factory.CreateBitmapFromMemory(
                self.width, self.height, &GUID_WICPixelFormat32bppBGRA, self.width * 4, &self.pixels,
            )?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, width, height, WICBitmapInterpolationModeHighQualityCubic)?;
            scaler.CopyPixels(std::ptr::null(), width * 4, &mut scaled)?;
        }
        let pad = if width.max(height) + 40 > max { 0 } else { 20 };
        let (full_width, full_height) = (width + 2 * pad, height + 2 * pad);
        let mut full = self.pixels[..4].repeat((full_width * full_height) as usize);
        for row in 0..height {
            let from = (row * width * 4) as usize;
            let to = (((row + pad) * full_width + pad) * 4) as usize;
            let length = (width * 4) as usize;
            full[to..to + length].copy_from_slice(&scaled[from..from + length]);
        }
        Ok((full_width, full_height, full))
    }

    /// Text found in the picture, one line per line. Empty if there is none.
    pub fn read_text(&self) -> Result<String> {
        self.read_text_within(u32::MAX)
    }

    /// As `read_text`, but never enlarged past `most` pixels: whole screens
    /// read well as they are, and enlarging them costs much more.
    pub fn read_text_within(&self, most: u32) -> Result<String> {
        let mut lines = Vec::new();
        for line in self.recognise(most)?.Lines()? {
            lines.push(line.Text()?.to_string());
        }
        Ok(lines.join("\r\n"))
    }

    /// The text with words that sit side by side on one row kept together. The
    /// reader alone splits words of different colours into separate lines.
    pub fn read_rows(&self) -> Result<String> {
        let mut words = Vec::new();
        for line in self.recognise(self.width.max(self.height) + 40)?.Lines()? {
            for word in line.Words()? {
                words.push((word.BoundingRect()?, word.Text()?.to_string()));
            }
        }
        words.sort_by(|a, b| a.0.X.total_cmp(&b.0.X));
        // Each row: where its last word ends, that word's middle, and its text.
        let mut rows: Vec<(f32, f32, String)> = Vec::new();
        for (at, word) in words {
            let (middle, end) = (at.Y + at.Height / 2.0, at.X + at.Width);
            match rows.iter_mut().find(|r| (r.1 - middle).abs() < at.Height * 0.6 && at.X - r.0 < at.Height * 2.0) {
                Some(row) => (row.0, row.1, row.2) = (end, middle, format!("{} {word}", row.2)),
                None => rows.push((end, middle, word)),
            }
        }
        rows.sort_by(|a, b| a.1.total_cmp(&b.1));
        Ok(rows.into_iter().map(|r| r.2).collect::<Vec<_>>().join("\r\n"))
    }

    fn recognise(&self, most: u32) -> Result<OcrResult> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from("en-US"))?))?;
        let (width, height, pixels) = self.for_reading(OcrEngine::MaxImageDimension()?.min(most))?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(&pixels)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?, BitmapPixelFormat::Bgra8, width as i32, height as i32,
        )?;
        engine.RecognizeAsync(&bitmap)?.get()
    }

    pub fn copy(&self, owner: HWND) -> Result<()> {
        // A clipboard bitmap is stored bottom row first.
        let header = [40u32, self.width, self.height, 1 | (32 << 16), 0, self.width * self.height * 4, 0, 0, 0, 0];
        let mut data: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
        for row in self.pixels.chunks_exact(self.width as usize * 4).rev() {
            data.extend_from_slice(row);
        }
        set_clipboard(owner, CF_DIB, &data)
    }
}

pub fn copy_text(owner: HWND, text: &str) -> Result<()> {
    let data: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set_clipboard(owner, CF_UNICODETEXT, &data)
}

fn set_clipboard(owner: HWND, format: u32, data: &[u8]) -> Result<()> {
    unsafe {
        // Another program may be holding the clipboard for a moment.
        let mut opened = OpenClipboard(Some(owner));
        for _ in 0..10 {
            if opened.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            opened = OpenClipboard(Some(owner));
        }
        opened?;
        let result = (|| {
            EmptyClipboard()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
            let target = GlobalLock(memory);
            if target.is_null() {
                return Err(E_FAIL.into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), target.cast(), data.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(format, Some(HANDLE(memory.0))).map(|_| ())
        })();
        let _ = CloseClipboard();
        result
    }
}

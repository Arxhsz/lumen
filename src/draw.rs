//! A 32-bit bitmap that both GDI and Direct2D can draw on.
use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
    SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows_numerics::{Matrix3x2, Vector2};

pub struct Dib {
    pub dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

impl Dib {
    pub fn new(width: i32, height: i32) -> Result<Dib> {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width.max(1),
                    biHeight: -height.max(1), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            if bits.is_null() {
                return Err(E_FAIL.into());
            }
            let previous = SelectObject(dc, bitmap.into());
            Ok(Dib { dc, bitmap, previous, bits: bits.cast(), width: width.max(1), height: height.max(1) })
        }
    }

    /// The pixels as BGRA rows, top first.
    pub fn pixels(&mut self) -> &mut [u8] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.width * self.height * 4) as usize)
        }
    }

    pub fn bounds(&self) -> RECT {
        RECT { left: 0, top: 0, right: self.width, bottom: self.height }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Gives a window its title and taskbar icons at exactly the sizes Windows draws.
pub fn set_icons(window: HWND) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        for (kind, x, y) in [(ICON_SMALL, SM_CXSMICON, SM_CYSMICON), (ICON_BIG, SM_CXICON, SM_CYICON)] {
            if let Ok(icon) = LoadImageW(Some(instance.into()), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(x), GetSystemMetrics(y), LR_DEFAULTCOLOR) {
                SendMessageW(window, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

pub fn rect(x: f32, y: f32, width: f32, height: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + width, bottom: y + height }
}

pub fn rounded(area: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: area, radiusX: radius, radiusY: radius }
}

pub fn rgba(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.0,
        g: ((rgb >> 8) & 255) as f32 / 255.0,
        b: (rgb & 255) as f32 / 255.0,
        a: alpha,
    }
}

pub struct Painter {
    pub target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
}

impl Painter {
    /// `alpha` keeps transparency (Mica window, toast); otherwise the bitmap is opaque.
    pub fn new(alpha: bool) -> Result<Painter> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: if alpha { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE },
                },
                dpiX: 96.0, // all sizes are physical pixels
                dpiY: 96.0,
                ..Default::default()
            };
            let target = factory.CreateDCRenderTarget(&properties)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Painter { target, write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? })
        }
    }

    /// Starts drawing into `area` of the bitmap, keeping bitmap coordinates.
    pub fn begin(&self, dib: &Dib, area: &RECT) -> Result<()> {
        unsafe {
            self.target.BindDC(dib.dc, area)?;
            self.target.BeginDraw();
            self.target.SetTransform(&Matrix3x2::translation(-area.left as f32, -area.top as f32));
        }
        Ok(())
    }

    pub fn end(&self) -> Result<()> {
        unsafe { self.target.EndDraw(None, None) }
    }

    pub fn brush(&self, rgb: u32, alpha: f32) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.target.CreateSolidColorBrush(&rgba(rgb, alpha), None) }
    }

    pub fn fill(&self, area: D2D_RECT_F, radius: f32, rgb: u32, alpha: f32) -> Result<()> {
        let brush = self.brush(rgb, alpha)?;
        unsafe { self.target.FillRoundedRectangle(&rounded(area, radius), &brush) };
        Ok(())
    }

    pub fn font(&self, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
        self.font_named(w!("Bahnschrift"), size, bold)
    }

    /// Windows 11's built-in icon set.
    pub fn icons(&self, size: f32) -> Result<IDWriteTextFormat> {
        self.font_named(w!("Segoe Fluent Icons"), size, false)
    }

    fn font_named(&self, family: PCWSTR, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
        unsafe {
            let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
            let format = self.write.CreateTextFormat(
                family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"),
            )?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(format)
        }
    }

    /// Draws BGRA pixels inside `area`. `cover` fills it and trims the excess;
    /// otherwise the whole picture fits inside.
    pub fn picture(&self, pixels: &[u8], width: u32, height: u32, area: D2D_RECT_F, cover: bool) -> Result<()> {
        let size = D2D_SIZE_U { width, height };
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let (room_w, room_h) = (area.right - area.left, area.bottom - area.top);
        let (w, h) = (width as f32, height as f32);
        let (mut place, mut part) = (area, rect(0.0, 0.0, w, h));
        if cover {
            let scale = (room_w / w).max(room_h / h);
            let (seen_w, seen_h) = (room_w / scale, room_h / scale);
            part = rect((w - seen_w) / 2.0, (h - seen_h) / 2.0, seen_w, seen_h);
        } else {
            let scale = (room_w / w).min(room_h / h).min(1.0);
            place = rect(area.left + (room_w - w * scale) / 2.0, area.top + (room_h - h * scale) / 2.0, w * scale, h * scale);
        }
        unsafe {
            // Fails only for pictures larger than the graphics card allows.
            if let Ok(bitmap) = self.target.CreateBitmap(size, Some(pixels.as_ptr().cast()), width * 4, &properties) {
                self.target.DrawBitmap(&bitmap, Some(&place), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&part));
            }
        }
        Ok(())
    }

    /// Nothing is drawn outside `area` until `unclip`.
    pub fn clip(&self, area: D2D_RECT_F) {
        unsafe { self.target.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED) }
    }

    pub fn unclip(&self) {
        unsafe { self.target.PopAxisAlignedClip() }
    }

    /// The logo: a four-pointed spark of light, with a small second one when
    /// there is room for it. Same drawing as logo.py.
    pub fn logo(&self, x: f32, y: f32, size: f32) -> Result<()> {
        if size < 28.0 {
            return self.spark(x + size * 0.5, y + size * 0.5, size * 0.54);
        }
        self.spark(x + size * 0.42, y + size * 0.58, size * 0.44)?;
        self.spark(x + size * 0.82, y + size * 0.18, size * 0.2)
    }

    fn spark(&self, cx: f32, cy: f32, r: f32) -> Result<()> {
        let pinch = r * 0.16;
        let point = |x: f32, y: f32| Vector2 { X: cx + x, Y: cy + y };
        let brush = self.brush(0xFFFFFF, 1.0)?;
        unsafe {
            let shape = self.target.GetFactory()?.CreatePathGeometry()?;
            let sink = shape.Open()?;
            sink.BeginFigure(point(0.0, -r), D2D1_FIGURE_BEGIN_FILLED);
            for (px, py, x, y) in [(pinch, -pinch, r, 0.0), (pinch, pinch, 0.0, r), (-pinch, pinch, -r, 0.0), (-pinch, -pinch, 0.0, -r)] {
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: point(px, py), point2: point(x, y) });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.target.FillGeometry(&shape, &brush, None);
        }
        Ok(())
    }

    pub fn text(&self, text: &str, area: D2D_RECT_F, format: &IDWriteTextFormat, center: bool, rgb: u32, alpha: f32) -> Result<()> {
        let brush = self.brush(rgb, alpha)?;
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            format.SetTextAlignment(if center { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
            let draw = |at: &D2D_RECT_F| {
                self.target.DrawText(&text, format, at, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL)
            };
            draw(&area);
            if text.first().is_some_and(|c| (0xE000..0xF900).contains(c)) {
                let step = format.GetFontSize() * 0.035;
                for (x, y) in [(step, 0.0), (0.0, step)] {
                    draw(&rect(area.left + x, area.top + y, area.right - area.left, area.bottom - area.top));
                }
            }
        }
        Ok(())
    }
}

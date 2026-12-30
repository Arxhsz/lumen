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

    /// A box with rounded corners. Corners are held to about a quarter of the
    /// shorter side, so buttons and switches stay square rather than pill-shaped.
    pub fn fill(&self, area: D2D_RECT_F, radius: f32, rgb: u32, alpha: f32) -> Result<()> {
        let radius = radius.min((area.right - area.left).min(area.bottom - area.top) * 0.26);
        self.round(area, radius, rgb, alpha)
    }

    /// As `fill`, with any corner asked for: for dots and circles.
    pub fn round(&self, area: D2D_RECT_F, radius: f32, rgb: u32, alpha: f32) -> Result<()> {
        let brush = self.brush(rgb, alpha)?;
        unsafe { self.target.FillRoundedRectangle(&rounded(area, radius), &brush) };
        Ok(())
    }

    pub fn font(&self, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
        // Windows 11's own type, in the cut made for the size.
        let family = if size >= 17.0 { w!("Segoe UI Variable Display") } else { w!("Segoe UI Variable Text") };
        self.font_named(family, size, bold)
    }

    /// A choice of type for the performance panel: clean, code or digital.
    pub fn font_in(&self, family: u8, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
        match family {
            1 => self.font_named(w!("Consolas"), size, bold),
            2 => self.font_named(w!("Bahnschrift"), size, bold),
            _ => self.font(size, bold),
        }
    }

    /// The size to draw icons at; `text` draws the symbols themselves.
    pub fn icons(&self, size: f32) -> Result<IDWriteTextFormat> {
        self.font_named(w!("Segoe Fluent Icons"), size, false)
    }

    fn font_named(&self, family: PCWSTR, size: f32, bold: bool) -> Result<IDWriteTextFormat> {
        unsafe {
            // Medium, not regular: thin strokes get lost on see-through glass.
            let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_MEDIUM };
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

    /// The snipping box's radiant light, round a box with rounded corners.
    pub fn halo(&self, area: D2D_RECT_F, scale: f32, time: f32, strength: f32) -> Result<()> {
        let reach = 26.0 * scale;
        let place = rect(
            (area.left - reach).floor(),
            (area.top - reach).floor(),
            (area.right - area.left + 2.0 * reach).ceil(),
            (area.bottom - area.top + 2.0 * reach).ceil(),
        );
        let (width, height) = ((place.right - place.left) as u32, (place.bottom - place.top) as u32);
        let (cx, cy) = ((area.left + area.right) / 2.0, (area.top + area.bottom) / 2.0);
        let radius = (area.bottom - area.top) * 0.26;
        let flat = ((area.right - area.left) / 2.0 - radius).max(0.0);
        let tall = ((area.bottom - area.top) / 2.0 - radius).max(0.0);
        // The same drifting waves of brightness as the dragged box.
        const STEPS: usize = 256;
        let breathe = 1.0 + 0.07 * (time * 1.7).sin();
        let waves: Vec<f32> = (0..STEPS)
            .map(|step| {
                let a = step as f32 / STEPS as f32 * std::f32::consts::TAU;
                let flow = 0.34 * (a - time * 3.0).sin() + 0.14 * (2.0 * a + time * 2.0).sin() + 0.08 * (5.0 * a - time * 4.0).sin();
                (0.9 + flow) * breathe
            })
            .collect();
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for (n, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            let x = place.left + (n as u32 % width) as f32 + 0.5 - cx;
            let y = place.top + (n as u32 / width) as f32 + 0.5 - cy;
            let distance = (x - x.clamp(-flat, flat)).hypot(y - y.clamp(-tall, tall)) - radius;
            if distance < -1.0 || distance >= reach {
                continue;
            }
            // The wide box is squashed to a circle so the waves travel evenly.
            let turn = (y * 4.0).atan2(x) / std::f32::consts::TAU + 0.5;
            let power = waves[(turn * STEPS as f32) as usize % STEPS];
            let d = distance.max(0.0) / scale / power;
            let light = 0.62 * (-d / 1.6).exp() + 0.34 * (-d / 6.0).exp() + 0.16 * (-d / 13.0).exp();
            let fade = 1.0 - distance.max(0.0) / reach;
            pixel.fill((light * power * fade * strength * 255.0).clamp(0.0, 255.0) as u8);
        }
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            let size = D2D_SIZE_U { width, height };
            let bitmap = self.target.CreateBitmap(size, Some(pixels.as_ptr().cast()), width * 4, &properties)?;
            self.target.DrawBitmap(&bitmap, Some(&place), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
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
    /// there is room for it.
    pub fn logo(&self, x: f32, y: f32, size: f32) -> Result<()> {
        if size < 28.0 {
            return self.spark(x + size * 0.5, y + size * 0.5, size * 0.54);
        }
        self.spark(x + size * 0.42, y + size * 0.58, size * 0.44)?;
        self.spark(x + size * 0.82, y + size * 0.18, size * 0.2)
    }

    /// The logo, twinkling: `time` is seconds since it began. The big star
    /// draws in while the small one spins up and flares, then both settle.
    pub fn glare(&self, x: f32, y: f32, size: f32, time: f32) -> Result<()> {
        if time >= 1.1 {
            return self.logo(x, y, size);
        }
        let t = (time / 1.1).max(0.0);
        let swell = (t * std::f32::consts::PI).sin().powi(2);
        let turn = (1.0 - (1.0 - t).powi(3)) * std::f32::consts::FRAC_PI_2;
        if size < 28.0 {
            return self.star(x + size * 0.5, y + size * 0.5, size * 0.54 * (1.0 - 0.18 * swell), turn);
        }
        self.spark(x + size * 0.42, y + size * 0.58, size * 0.44 * (1.0 - 0.16 * swell))?;
        let (cx, cy) = (x + size * 0.82, y + size * 0.18);
        let halo = size * 0.34 * swell;
        self.round(rect(cx - halo, cy - halo, 2.0 * halo, 2.0 * halo), halo, 0xFFFFFF, 0.16 * swell)?;
        self.star(cx, cy, size * (0.2 + 0.2 * swell), turn)
    }

    /// The logo working: the star turns and breathes while a comet of light
    /// circles it. It loops for as long as `time` runs.
    pub fn loader(&self, x: f32, y: f32, size: f32, time: f32) -> Result<()> {
        const DOTS: usize = 16;
        let (cx, cy, reach) = (x + size / 2.0, y + size / 2.0, size * 0.44);
        let beat = (time / 1.2).fract();
        // A quarter turn each beat: the star looks the same after it, so no jump.
        let turn = beat * beat * (3.0 - 2.0 * beat) * std::f32::consts::FRAC_PI_2;
        let swell = (beat * std::f32::consts::PI).sin().powi(2);
        self.star(cx, cy, size * (0.25 + 0.07 * swell), turn)?;
        for n in 0..DOTS {
            let tail = 1.0 - n as f32 / DOTS as f32;
            let (sin, cos) = (time * 5.0 - n as f32 * 0.24).sin_cos();
            let dot = size * (0.02 + 0.035 * tail);
            self.round(rect(cx + cos * reach - dot, cy + sin * reach - dot, 2.0 * dot, 2.0 * dot), dot, 0xFFFFFF, tail * tail)?;
        }
        Ok(())
    }

    /// Success, `t` from 0 to 1: a white disc pops out with a burst of light,
    /// and a black tick draws itself on it.
    pub fn finished(&self, x: f32, y: f32, size: f32, t: f32) -> Result<()> {
        let (cx, cy) = (x + size / 2.0, y + size / 2.0);
        let t = t.clamp(0.0, 1.0);
        let grow = (t / 0.45).min(1.0) - 1.0;
        // Overshoots a little, then settles.
        let r = size * 0.42 * (1.0 + 2.7 * grow * grow * grow + 1.7 * grow * grow);
        let burst = size * (0.42 + 0.2 * t);
        self.ring(cx, cy, burst, size * 0.04, 0xFFFFFF, 0.6 * (1.0 - t))?;
        self.round(rect(cx - r, cy - r, 2.0 * r, 2.0 * r), r, 0xFFFFFF, 1.0)?;
        let drawn = ((t - 0.35) / 0.55).clamp(0.0, 1.0);
        let at = |px: f32, py: f32| Vector2 { X: cx + px * size, Y: cy + py * size };
        self.stroke(at(-0.18, 0.01), at(-0.05, 0.14), size * 0.085, 0x000000, (drawn / 0.35).min(1.0))?;
        self.stroke(at(-0.05, 0.14), at(0.2, -0.12), size * 0.085, 0x000000, ((drawn - 0.35) / 0.65).max(0.0))
    }

    /// Failure, `t` from 0 to 1: a ring fades in and a cross draws itself.
    pub fn broken(&self, x: f32, y: f32, size: f32, t: f32) -> Result<()> {
        let (cx, cy) = (x + size / 2.0, y + size / 2.0);
        let t = t.clamp(0.0, 1.0);
        self.ring(cx, cy, size * 0.42, size * 0.06, 0xFFFFFF, (t / 0.4).min(1.0))?;
        let at = |px: f32, py: f32| Vector2 { X: cx + px * size, Y: cy + py * size };
        self.stroke(at(-0.15, -0.15), at(0.15, 0.15), size * 0.075, 0xFFFFFF, ((t - 0.2) / 0.4).clamp(0.0, 1.0))?;
        self.stroke(at(0.15, -0.15), at(-0.15, 0.15), size * 0.075, 0xFFFFFF, ((t - 0.6) / 0.4).clamp(0.0, 1.0))
    }

    fn ring(&self, cx: f32, cy: f32, r: f32, width: f32, rgb: u32, alpha: f32) -> Result<()> {
        let brush = self.brush(rgb, alpha)?;
        let circle = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
        unsafe { self.target.DrawEllipse(&circle, &brush, width, None) };
        Ok(())
    }

    /// A round-ended line, drawn as far as `part` of the way from `from` to `to`.
    fn stroke(&self, from: Vector2, to: Vector2, width: f32, rgb: u32, part: f32) -> Result<()> {
        if part <= 0.0 {
            return Ok(());
        }
        let end = Vector2 { X: from.X + (to.X - from.X) * part, Y: from.Y + (to.Y - from.Y) * part };
        let brush = self.brush(rgb, 1.0)?;
        unsafe {
            self.target.DrawLine(from, end, &brush, width, None);
            for point in [from, end] {
                let cap = D2D1_ELLIPSE { point, radiusX: width / 2.0, radiusY: width / 2.0 };
                self.target.FillEllipse(&cap, &brush);
            }
        }
        Ok(())
    }

    fn spark(&self, cx: f32, cy: f32, r: f32) -> Result<()> {
        self.star(cx, cy, r, 0.0)
    }

    /// A four-pointed star, turned by `turn`.
    fn star(&self, cx: f32, cy: f32, r: f32, turn: f32) -> Result<()> {
        let pinch = r * 0.16;
        let (sin, cos) = turn.sin_cos();
        let point = |x: f32, y: f32| Vector2 { X: cx + x * cos - y * sin, Y: cy + x * sin + y * cos };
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

    /// How wide `text` comes out, so labels and tooltips can be centred exactly.
    pub fn width(&self, text: &str, format: &IDWriteTextFormat) -> f32 {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut size = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            if let Ok(layout) = self.write.CreateTextLayout(&text, format, 2000.0, 100.0) {
                let _ = layout.GetMetrics(&mut size);
            }
        }
        size.widthIncludingTrailingWhitespace
    }

    pub fn text(&self, text: &str, area: D2D_RECT_F, format: &IDWriteTextFormat, center: bool, rgb: u32, alpha: f32) -> Result<()> {
        let brush = self.brush(rgb, alpha)?;
        let symbol = text.chars().next().and_then(crate::icons::path);
        if let Some((path, filled)) = symbol {
            let size = unsafe { format.GetFontSize() } * 1.22;
            return self.icon(path, filled, area, size, &brush);
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            format.SetTextAlignment(if center { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
            self.target.DrawText(&text, format, &area, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
        Ok(())
    }

    /// Draws one of `icons` centred in `area`, `size` pixels across.
    fn icon(&self, path: &str, filled: bool, area: D2D_RECT_F, size: f32, brush: &ID2D1SolidColorBrush) -> Result<()> {
        let unit = size / 24.0;
        let left = (area.left + area.right - size) / 2.0;
        let top = (area.top + area.bottom - size) / 2.0;
        let point = |x: f32, y: f32| Vector2 { X: left + x * unit, Y: top + y * unit };
        // Never thinner than a pixel and a half, so small icons stay solid.
        let width = (2.1 * unit).max(1.5);
        unsafe {
            let factory = self.target.GetFactory()?;
            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let shape = factory.CreatePathGeometry()?;
            let sink = shape.Open()?;
            let mut open = false;
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let mut shapes = Vec::new(); // circles and boxes, drawn after the lines
            let mut command = ' ';
            let mut numbers: Vec<f32> = Vec::new();
            let spaced: String =
                path.chars().flat_map(|c| if c.is_ascii_alphabetic() { vec![' ', c, ' '] } else { vec![c] }).collect();
            for word in spaced.split_whitespace() {
                match word.parse::<f32>() {
                    Ok(number) => numbers.push(number),
                    Err(_) => command = word.chars().next().unwrap_or(' '),
                }
                if command == 'Z' {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                    command = ' ';
                }
                let needed = match command {
                    'M' | 'L' => 2,
                    'H' | 'V' => 1,
                    'C' => 6,
                    'O' => 3,
                    'R' => 5,
                    _ => continue,
                };
                if numbers.len() < needed {
                    continue;
                }
                let n = std::mem::take(&mut numbers);
                match command {
                    'M' => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        (x, y) = (n[0], n[1]);
                        sink.BeginFigure(point(x, y), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    'L' | 'H' | 'V' => {
                        match command {
                            'L' => (x, y) = (n[0], n[1]),
                            'H' => x = n[0],
                            _ => y = n[0],
                        }
                        sink.AddLine(point(x, y));
                    }
                    'C' => {
                        (x, y) = (n[4], n[5]);
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: point(n[0], n[1]), point2: point(n[2], n[3]), point3: point(x, y) });
                    }
                    _ => shapes.push((command, n)),
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            if filled {
                self.target.FillGeometry(&shape, brush, None);
            }
            self.target.DrawGeometry(&shape, brush, width, &round);
            for (kind, n) in shapes {
                if kind == 'O' {
                    let circle = D2D1_ELLIPSE { point: point(n[0], n[1]), radiusX: n[2] * unit, radiusY: n[2] * unit };
                    self.target.DrawEllipse(&circle, brush, width, &round);
                } else {
                    let p = point(n[0], n[1]);
                    let area = rect(p.X, p.Y, n[2] * unit, n[3] * unit);
                    self.target.DrawRoundedRectangle(&rounded(area, n[4] * unit), brush, width, &round);
                }
            }
        }
        Ok(())
    }
}

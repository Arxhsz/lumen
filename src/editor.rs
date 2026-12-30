//! Changing the performance panel by hand: drag its parts about on a preview,
//! pull a corner to resize them, pick colours. Under Settings, Overlay.
use crate::config::Settings;
use crate::draw::{rect, Painter};
use crate::look::{self, Look, Shown, ACROSS, COUNT, FREE, STACKED};
use std::collections::VecDeque;
use std::time::Instant;
use windows::core::Result;

type Area = [f32; 4]; // left, top, width, height in the window's own units

const WHITE: u32 = 0xFFFFFF;
const CANVAS: Area = [196.0, 140.0, 400.0, 380.0];
const SQUARE: Area = [612.0, 200.0, 288.0, 110.0];
const HUE: Area = [612.0, 318.0, 288.0, 14.0];
const SWATCHES: [u32; 8] = [0xFFFFFF, 0x0B0B0D, 0x4CE06A, 0x4AD8FF, 0xFFD84A, 0xFF9F43, 0xFF5C5C, 0xB388FF];
const NAMES: [&str; COUNT] = ["FPS", "Frame", "CPU", "GPU", "RAM"];
const PRESETS: [(&str, f32, f32); 4] = [("Full panel", 264.0, 90.0), ("One line", 358.0, 80.0), ("Just a number", 442.0, 112.0), ("Reset", 836.0, 64.0)];
const FONTS: [&str; 3] = ["Clean", "Code", "Digital"];

#[derive(Clone, Copy, PartialEq)]
enum Slide {
    Size,
    Scale,
    Back,
    Corner,
    Pad,
}

impl Slide {
    fn range(self) -> (f32, f32) {
        match self {
            Slide::Size => (60.0, 400.0),
            Slide::Scale => (50.0, 250.0),
            Slide::Back => (0.0, 100.0),
            Slide::Corner | Slide::Pad => (0.0, 30.0),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Slide::Size | Slide::Scale => "Size",
            Slide::Back => "Backdrop",
            Slide::Corner => "Corners",
            Slide::Pad => "Spacing",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Back,
    Preset(usize),
    Item(usize),
    LightPreview,
    Square,
    Hue,
    Swatch(u32),
    /// Whether the colour picker changes all the text or the backdrop.
    Paints(bool),
    Label,
    Note,
    Graph,
    Speed,
    Shadow,
    Font(u8),
    Slider(Slide),
}

enum Grab {
    Move { piece: usize, from: (f32, f32), start: (i32, i32), moved: bool },
    Size { piece: usize, left: f32, top: f32, wide: f32, high: f32, size: u32 },
    Slide(Slide),
    Square,
    Hue,
}

/// The preview as last drawn, for the mouse to be matched against.
#[derive(Clone, Default)]
struct View {
    origin: (f32, f32),
    unit: f32,
    pieces: Vec<(usize, Area)>,
}

pub struct Editor {
    chosen: Option<usize>, // `None`: the whole panel
    grab: Option<Grab>,
    hsv: (f32, f32, f32),
    paints_text: bool,
    light: bool,
    view: View,
    past: [VecDeque<f32>; COUNT],
    saved: Instant,
}

/// What the mouse did to the settings.
#[derive(PartialEq)]
pub enum Outcome {
    Nothing,
    Changed,
    /// Save now; a drag only saves a few times a second until then.
    Save,
    Leave,
}

fn inside(a: Area, x: f32, y: f32) -> bool {
    x >= a[0] && x < a[0] + a[2] && y >= a[1] && y < a[1] + a[3]
}

fn to_rgb((h, s, v): (f32, f32, f32)) -> u32 {
    let f = |n: f32| {
        let k = (n + h * 6.0) % 6.0;
        ((v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u32
    };
    (f(5.0) << 16) | (f(3.0) << 8) | f(1.0)
}

fn to_hsv(rgb: u32) -> (f32, f32, f32) {
    let [r, g, b] = [16, 8, 0].map(|shift| ((rgb >> shift) & 255) as f32 / 255.0);
    let (high, low) = (r.max(g).max(b), r.min(g).min(b));
    let span = high - low;
    let hue = if span == 0.0 {
        0.0
    } else if high == r {
        ((g - b) / span).rem_euclid(6.0)
    } else if high == g {
        (b - r) / span + 2.0
    } else {
        (r - g) / span + 4.0
    };
    (hue / 6.0, if high == 0.0 { 0.0 } else { span / high }, high)
}

/// The nearest of `lines` within reach, else `at` on a two unit grid.
fn snap(at: f32, lines: impl Iterator<Item = f32>) -> f32 {
    lines
        .filter(|line| (line - at).abs() <= 4.0)
        .min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()))
        .unwrap_or((at / 2.0).round() * 2.0)
}

impl Editor {
    pub fn new(settings: &Settings) -> Editor {
        let wave = |base: f32, swing: f32, step: f32| (0..crate::stats::HISTORY).map(|i| base + swing * (i as f32 * step).sin()).collect();
        Editor {
            chosen: None,
            grab: None,
            hsv: to_hsv(settings.stats_look.back),
            paints_text: false,
            light: false,
            view: View::default(),
            past: [wave(140.0, 18.0, 0.5), wave(9.0, 3.0, 0.8), wave(30.0, 12.0, 0.3), wave(50.0, 20.0, 0.2), wave(58.0, 3.0, 0.1)],
            saved: Instant::now(),
        }
    }

    pub fn holding(&self) -> bool {
        self.grab.is_some()
    }

    /// The colour the picker is showing.
    fn colour(&self, look: &Look) -> u32 {
        match self.chosen {
            Some(i) => look.pieces[i].colour,
            None if self.paints_text => look.pieces[0].colour,
            None => look.back,
        }
    }

    fn paint_colour(&self, settings: &mut Settings, colour: u32) {
        let look = &mut settings.stats_look;
        match self.chosen {
            Some(i) => {
                look.pieces[i].colour = colour;
                if i == 0 {
                    look.speed = false;
                }
            }
            None if self.paints_text => {
                look.pieces.iter_mut().for_each(|p| p.colour = colour);
                look.speed = false;
            }
            None => {
                look.back = colour;
                // Picking a colour for something invisible would seem broken.
                if settings.stats_opacity == 0 {
                    settings.stats_opacity = 60;
                }
            }
        }
    }

    fn choose(&mut self, piece: Option<usize>, look: &Look) {
        self.chosen = piece;
        self.hsv = to_hsv(self.colour(look));
    }

    /// Everything that can be pressed, apart from the preview itself.
    fn controls(&self) -> Vec<(Control, Area)> {
        let mut all = vec![(Control::Back, [196.0, 100.0, 60.0, 28.0])];
        all.extend(PRESETS.iter().enumerate().map(|(i, p)| (Control::Preset(i), [p.1, 100.0, p.2, 28.0])));
        all.extend((0..COUNT).map(|i| (Control::Item(i), [196.0 + i as f32 * 58.0, 532.0, 54.0, 28.0])));
        all.push((Control::LightPreview, [500.0, 532.0, 96.0, 28.0]));
        all.push((Control::Square, SQUARE));
        all.push((Control::Hue, HUE));
        all.extend(SWATCHES.iter().enumerate().map(|(i, &c)| (Control::Swatch(c), [612.0 + i as f32 * 37.0, 342.0, 29.0, 24.0])));
        let slider = |all: &mut Vec<(Control, Area)>, slide: Slide, y: f32| all.push((Control::Slider(slide), [686.0, y, 170.0, 26.0]));
        match self.chosen {
            Some(i) => {
                all.push((Control::Label, [612.0, 382.0, 68.0, 28.0]));
                all.push((Control::Note, [685.0, 382.0, 68.0, 28.0]));
                all.push((Control::Graph, [758.0, 382.0, 68.0, 28.0]));
                if i == 0 {
                    all.push((Control::Speed, [831.0, 382.0, 69.0, 28.0]));
                }
                slider(&mut all, Slide::Size, 424.0);
            }
            None => {
                all.push((Control::Paints(false), [612.0, 166.0, 142.0, 26.0]));
                all.push((Control::Paints(true), [758.0, 166.0, 142.0, 26.0]));
                for (n, slide) in [Slide::Scale, Slide::Back, Slide::Corner, Slide::Pad].into_iter().enumerate() {
                    slider(&mut all, slide, 382.0 + n as f32 * 34.0);
                }
                all.push((Control::Shadow, [612.0, 526.0, 72.0, 28.0]));
                all.extend((0..3).map(|f| (Control::Font(f), [690.0 + f as f32 * 71.0, 526.0, 68.0, 28.0])));
            }
        }
        all
    }

    fn value(&self, settings: &Settings, slide: Slide) -> f32 {
        let look = &settings.stats_look;
        (match slide {
            Slide::Size => look.pieces[self.chosen.unwrap_or(0)].size,
            Slide::Scale => look.scale,
            Slide::Back => settings.stats_opacity,
            Slide::Corner => look.corner,
            Slide::Pad => look.pad,
        }) as f32
    }

    fn set(&self, settings: &mut Settings, slide: Slide, x: f32) {
        let (low, high) = slide.range();
        let value = (low + (high - low) * ((x - 694.0) / 154.0).clamp(0.0, 1.0)).round() as u32;
        let look = &mut settings.stats_look;
        match slide {
            Slide::Size => look.pieces[self.chosen.unwrap_or(0)].size = value,
            Slide::Scale => look.scale = value,
            Slide::Back => settings.stats_opacity = value,
            Slide::Corner => look.corner = value,
            Slide::Pad => look.pad = value,
        }
    }

    fn pick(&mut self, settings: &mut Settings, x: f32, y: f32, square: bool) {
        let across = ((x - SQUARE[0]) / SQUARE[2]).clamp(0.0, 1.0);
        if square {
            self.hsv.1 = across;
            self.hsv.2 = 1.0 - ((y - SQUARE[1]) / SQUARE[3]).clamp(0.0, 1.0);
        } else {
            self.hsv.0 = across.min(0.999);
            // A hue on white, grey or black would change nothing to look at.
            if self.hsv.1 < 0.05 {
                self.hsv.1 = 0.8;
            }
            if self.hsv.2 < 0.15 {
                self.hsv.2 = 0.9;
            }
        }
        self.paint_colour(settings, to_rgb(self.hsv));
    }

    fn preset(&mut self, settings: &mut Settings, which: usize) {
        let scale = settings.stats_look.scale;
        match which {
            0 => {
                settings.stats_look = Look::standard(true, scale);
                (settings.stats_items, settings.stats_opacity) = (31, 80);
            }
            1 => {
                let mut look = Look::standard(false, scale);
                look.mode = ACROSS;
                look.pieces.iter_mut().for_each(|p| p.note = false);
                settings.stats_look = look;
                (settings.stats_items, settings.stats_opacity) = (1 | 4 | 8, 70);
            }
            2 => {
                let mut look = Look::standard(false, scale);
                look.pieces.iter_mut().for_each(|p| (p.label, p.note) = (false, false));
                look.pieces[0].size = 200;
                (look.shadow, look.pad) = (true, 4);
                settings.stats_look = look;
                (settings.stats_items, settings.stats_opacity) = (1, 0);
            }
            _ => {
                settings.stats_look = Look::standard(true, 100);
                (settings.stats_items, settings.stats_opacity) = (31, 80);
            }
        }
        let look = settings.stats_look.clone();
        self.choose(None, &look);
    }

    fn press_control(&mut self, settings: &mut Settings, control: Control, x: f32, y: f32) -> Outcome {
        let i = self.chosen.unwrap_or(0);
        match control {
            Control::Back => return Outcome::Leave,
            Control::Preset(which) => self.preset(settings, which),
            Control::Item(n) => {
                settings.stats_items ^= 1 << n;
                let look = &mut settings.stats_look;
                if settings.stats_items & (1 << n) == 0 {
                    if self.chosen == Some(n) {
                        let look = look.clone();
                        self.choose(None, &look);
                    }
                } else {
                    look.place_new(n, settings.stats_items);
                    let look = look.clone();
                    self.choose(Some(n), &look);
                }
            }
            Control::LightPreview => {
                self.light = !self.light;
                return Outcome::Nothing;
            }
            Control::Square | Control::Hue => {
                let square = control == Control::Square;
                self.grab = Some(if square { Grab::Square } else { Grab::Hue });
                self.pick(settings, x, y, square);
                return Outcome::Changed;
            }
            Control::Swatch(colour) => {
                self.hsv = to_hsv(colour);
                self.paint_colour(settings, colour);
            }
            Control::Paints(text) => {
                self.paints_text = text;
                self.hsv = to_hsv(self.colour(&settings.stats_look));
                return Outcome::Nothing;
            }
            Control::Label => settings.stats_look.pieces[i].label ^= true,
            Control::Note => settings.stats_look.pieces[i].note ^= true,
            Control::Graph => settings.stats_look.pieces[i].graph ^= true,
            Control::Speed => settings.stats_look.speed ^= true,
            Control::Shadow => settings.stats_look.shadow ^= true,
            Control::Font(f) => settings.stats_look.font = f,
            Control::Slider(slide) => {
                self.grab = Some(Grab::Slide(slide));
                self.set(settings, slide, x);
                return Outcome::Changed;
            }
        }
        Outcome::Save
    }

    /// The square at the corner of the chosen part that resizes it.
    fn handle(&self) -> Option<Area> {
        let (_, a) = self.view.pieces.iter().find(|p| Some(p.0) == self.chosen)?;
        Some([a[0] + a[2] - 5.0, a[1] + a[3] - 5.0, 12.0, 12.0])
    }

    pub fn down(&mut self, settings: &mut Settings, x: f32, y: f32) -> Outcome {
        if let Some(&(control, _)) = self.controls().iter().find(|c| inside(c.1, x, y)) {
            return self.press_control(settings, control, x, y);
        }
        if !inside(CANVAS, x, y) {
            return Outcome::Nothing;
        }
        if let (Some(i), true) = (self.chosen, self.handle().is_some_and(|h| inside(h, x, y))) {
            if let Some(&(_, a)) = self.view.pieces.iter().find(|p| p.0 == i) {
                self.grab = Some(Grab::Size { piece: i, left: a[0], top: a[1], wide: a[2], high: a[3], size: settings.stats_look.pieces[i].size });
                return Outcome::Nothing;
            }
        }
        // The last drawn is on top.
        let hit = self.view.pieces.iter().rev().find(|p| inside(p.1, x, y)).map(|p| p.0);
        self.choose(hit, &settings.stats_look);
        if let Some(piece) = hit {
            self.grab = Some(Grab::Move { piece, from: (x, y), start: (0, 0), moved: false });
        }
        Outcome::Nothing
    }

    /// Freezes the parts where they are now, to be dragged one at a time.
    fn loosen(&self, look: &mut Look) {
        if look.mode == FREE {
            return;
        }
        let unit = self.view.unit.max(0.01);
        let low = |n: usize| self.view.pieces.iter().map(|(_, a)| a[n]).fold(f32::MAX, f32::min);
        let (left, top) = (low(0), low(1));
        for &(i, a) in &self.view.pieces {
            look.pieces[i].x = ((a[0] - left) / unit).round() as i32;
            look.pieces[i].y = ((a[1] - top) / unit).round() as i32;
        }
        look.mode = FREE;
    }

    pub fn moved(&mut self, settings: &mut Settings, x: f32, y: f32) -> Outcome {
        let Some(mut grab) = self.grab.take() else { return Outcome::Nothing };
        let mut changed = true;
        match &mut grab {
            Grab::Move { piece, from, start, moved } => {
                // The part stays where it can be seen.
                let (x, y) = (x.clamp(CANVAS[0], CANVAS[0] + CANVAS[2]), y.clamp(CANVAS[1], CANVAS[1] + CANVAS[3]));
                if !*moved {
                    if (x - from.0).abs() + (y - from.1).abs() < 4.0 {
                        changed = false;
                    } else {
                        self.loosen(&mut settings.stats_look);
                        let p = settings.stats_look.pieces[*piece];
                        (*start, *moved) = ((p.x, p.y), true);
                    }
                }
                if *moved {
                    let unit = self.view.unit.max(0.01);
                    let look = &mut settings.stats_look;
                    let size = |i: usize| self.view.pieces.iter().find(|p| p.0 == i).map_or((0.0, 0.0), |(_, a)| (a[2] / unit, a[3] / unit));
                    let mine = size(*piece);
                    let others: Vec<(f32, f32, f32, f32)> = self.view.pieces.iter().filter(|p| p.0 != *piece).map(|&(i, _)| (look.pieces[i].x as f32, look.pieces[i].y as f32, size(i).0, size(i).1)).collect();
                    // Edges line up with edges, or sit just beyond them.
                    let nx = snap(start.0 as f32 + (x - from.0) / unit, others.iter().flat_map(|o| [o.0, o.0 + o.2 - mine.0, o.0 + o.2 + 12.0, o.0 - mine.0 - 12.0]));
                    let ny = snap(start.1 as f32 + (y - from.1) / unit, others.iter().flat_map(|o| [o.1, o.1 + o.3 - mine.1, o.1 + o.3, o.1 - mine.1]));
                    (look.pieces[*piece].x, look.pieces[*piece].y) = (nx.round() as i32, ny.round() as i32);
                    // Nothing is stored left of or above nothing: the rest move over.
                    let low = |f: fn(&look::Piece) -> i32| self.view.pieces.iter().map(|p| f(&look.pieces[p.0])).min().unwrap_or(0);
                    let (dx, dy) = (low(|p| p.x), low(|p| p.y));
                    if dx < 0 || dy < 0 {
                        for &(i, _) in &self.view.pieces {
                            look.pieces[i].x -= dx.min(0);
                            look.pieces[i].y -= dy.min(0);
                        }
                        start.0 -= dx.min(0);
                        start.1 -= dy.min(0);
                        // The preview moves back as far, so they stay put on it.
                        self.view.origin.0 += dx.min(0) as f32 * unit;
                        self.view.origin.1 += dy.min(0) as f32 * unit;
                    }
                }
            }
            Grab::Size { piece, left, top, wide, high, size } => {
                let grown = ((x - *left) / wide.max(1.0)).max((y - *top) / high.max(1.0));
                settings.stats_look.pieces[*piece].size = (*size as f32 * grown).round().clamp(60.0, 400.0) as u32;
            }
            Grab::Slide(slide) => self.set(settings, *slide, x),
            Grab::Square => self.pick(settings, x, y, true),
            Grab::Hue => self.pick(settings, x, y, false),
        }
        self.grab = Some(grab);
        if !changed {
            return Outcome::Nothing;
        }
        if self.saved.elapsed().as_millis() >= 450 {
            self.saved = Instant::now();
            return Outcome::Save;
        }
        Outcome::Changed
    }

    pub fn up(&mut self) -> Outcome {
        match self.grab.take() {
            None | Some(Grab::Move { moved: false, .. }) => Outcome::Changed,
            Some(_) => Outcome::Save,
        }
    }

    /// `scale` turns the window's units into pixels.
    pub fn paint(&mut self, painter: &Painter, settings: &Settings, scale: f32) -> Result<()> {
        let s = scale;
        let at = |a: Area| rect(a[0] * s, a[1] * s, a[2] * s, a[3] * s);
        let body = painter.font(12.5 * s, false)?;
        let small = painter.font(11.0 * s, false)?;
        let title = painter.font(13.5 * s, true)?;
        let look = &settings.stats_look;

        // Something like a game behind it, to judge how it reads.
        let [cx, cy, cw, ch] = CANVAS;
        let sky = if self.light { [0xDDE6F2, 0xB9C9DE, 0x9DB48A, 0xE9E2CF] } else { [0x1A2233, 0x10141F, 0x1C2A1F, 0x2A1F1A] };
        painter.round(at(CANVAS), 10.0 * s, sky[0], 1.0)?;
        painter.fill(at([cx, cy + ch * 0.35, cw, ch * 0.3]), 0.0, sky[1], 1.0)?;
        painter.round(at([cx, cy + ch * 0.65, cw, ch * 0.35]), 10.0 * s, sky[2], 1.0)?;
        painter.fill(at([cx + cw * 0.55, cy + ch * 0.2, cw * 0.28, ch * 0.55]), 6.0 * s, sky[3], 1.0)?;

        let places = look::places(painter, look, settings.stats_items, false)?;
        let size = look.scale as f32 / 100.0;
        // While something is held the preview stays put under the mouse.
        if !matches!(self.grab, Some(Grab::Move { .. } | Grab::Size { .. })) || self.view.unit == 0.0 {
            let fit = ((cw - 48.0) / (places.wide * size)).min((ch - 48.0) / (places.high * size));
            let unit = size * fit.min(2.0);
            self.view.unit = unit;
            self.view.origin = (cx + (cw - places.wide * unit) / 2.0, cy + (ch - places.high * unit) / 2.0);
        }
        let unit = self.view.unit;
        // Sliding the others over must not move them on screen.
        let shift = if matches!(self.grab, Some(Grab::Move { moved: true, .. })) { places.shift } else { (0.0, 0.0) };
        let origin = (self.view.origin.0 + shift.0 * unit, self.view.origin.1 + shift.1 * unit);
        let values = ["144", "6.9 ms", "23%", "41%", "58%"];
        let notes = ["1% low 118", "slowest", "", "", "9.3 GB"];
        let rows: Vec<Shown> = (0..COUNT).map(|i| Shown { name: NAMES[i], value: values[i], note: notes[i], past: &self.past[i] }).collect();
        painter.clip(at(CANVAS));
        look::draw(painter, look, &places, &rows, settings.stats_opacity, false, origin.0 * s, origin.1 * s, unit * s)?;
        painter.unclip();
        self.view.pieces = places.pieces.iter().map(|&(i, [x, y, w, h])| (i, [origin.0 + x * unit, origin.1 + y * unit, w * unit, h * unit])).collect();

        let outline = |a: Area, alpha: f32| -> Result<()> {
            let [x, y, w, h] = a;
            for edge in [[x, y, w, 1.0], [x, y + h - 1.0, w, 1.0], [x, y, 1.0, h], [x + w - 1.0, y, 1.0, h]] {
                painter.fill(at(edge), 0.0, if self.light { 0x000000 } else { WHITE }, alpha)?;
            }
            Ok(())
        };
        painter.clip(at(CANVAS));
        if let Some(&(_, a)) = self.view.pieces.iter().find(|p| Some(p.0) == self.chosen) {
            outline([a[0] - 3.0, a[1] - 2.0, a[2] + 6.0, a[3] + 4.0], 0.8)?;
        }
        if let Some(h) = self.handle() {
            painter.fill(at(h), 3.0 * s, WHITE, 1.0)?;
            painter.fill(at([h[0] + 3.0, h[1] + 3.0, h[2] - 6.0, h[3] - 6.0]), 0.0, 0x000000, 1.0)?;
        }
        painter.unclip();

        let chip = |a: Area, text: &str, on: bool| -> Result<()> {
            painter.round(at(a), 8.0 * s, WHITE, if on { 1.0 } else { 0.1 })?;
            painter.text(text, at(a), &small, true, if on { 0x000000 } else { WHITE }, 1.0)
        };
        let piece = look.pieces[self.chosen.unwrap_or(0)];
        for (control, a) in self.controls() {
            match control {
                Control::Back => chip(a, "Back", false)?,
                Control::Preset(i) => chip(a, PRESETS[i].0, false)?,
                Control::Item(i) => chip(a, NAMES[i], settings.stats_items & (1 << i) != 0)?,
                Control::LightPreview => chip(a, "Light behind", self.light)?,
                Control::Square => {
                    let (across, down) = (32, 14);
                    let (w, h) = (a[2] / across as f32, a[3] / down as f32);
                    for x in 0..across {
                        for y in 0..down {
                            let colour = to_rgb((self.hsv.0, x as f32 / (across - 1) as f32, 1.0 - y as f32 / (down - 1) as f32));
                            painter.fill(at([a[0] + x as f32 * w, a[1] + y as f32 * h, w + 0.6, h + 0.6]), 0.0, colour, 1.0)?;
                        }
                    }
                    let (x, y) = (a[0] + self.hsv.1 * a[2], a[1] + (1.0 - self.hsv.2) * a[3]);
                    painter.round(at([x - 7.0, y - 7.0, 14.0, 14.0]), 7.0 * s, 0x000000, 0.7)?;
                    painter.round(at([x - 6.0, y - 6.0, 12.0, 12.0]), 6.0 * s, WHITE, 1.0)?;
                    painter.round(at([x - 4.0, y - 4.0, 8.0, 8.0]), 4.0 * s, to_rgb(self.hsv), 1.0)?;
                }
                Control::Hue => {
                    for n in 0..48 {
                        let w = a[2] / 48.0;
                        painter.fill(at([a[0] + n as f32 * w, a[1], w + 0.6, a[3]]), 0.0, to_rgb((n as f32 / 48.0, 0.9, 1.0)), 1.0)?;
                    }
                    painter.fill(at([a[0] + self.hsv.0 * a[2] - 3.0, a[1] - 3.0, 6.0, a[3] + 6.0]), 3.0 * s, WHITE, 1.0)?;
                }
                Control::Swatch(colour) => {
                    let on = self.colour(look) == colour;
                    painter.round(at(a), 7.0 * s, WHITE, if on { 1.0 } else { 0.25 })?;
                    painter.round(at([a[0] + 2.0, a[1] + 2.0, a[2] - 4.0, a[3] - 4.0]), 5.0 * s, colour, 1.0)?;
                }
                Control::Paints(text) => chip(a, if text { "All text" } else { "Backdrop" }, self.paints_text == text)?,
                Control::Label => chip(a, "Name", piece.label)?,
                Control::Note => chip(a, "Details", piece.note)?,
                Control::Graph => chip(a, "Graph", piece.graph)?,
                Control::Speed => chip(a, "By speed", look.speed)?,
                Control::Shadow => chip(a, "Shadow", look.shadow)?,
                Control::Font(f) => chip(a, FONTS[f as usize], look.font == f)?,
                Control::Slider(slide) => {
                    let (low, high) = slide.range();
                    let value = self.value(settings, slide);
                    let part = (value - low) / (high - low);
                    painter.text(slide.name(), at([612.0, a[1], 72.0, a[3]]), &body, false, WHITE, 0.75)?;
                    let middle = a[1] + a[3] / 2.0;
                    painter.fill(at([694.0, middle - 2.0, 154.0, 4.0]), 2.0 * s, WHITE, 0.18)?;
                    painter.fill(at([694.0, middle - 2.0, 154.0 * part, 4.0]), 2.0 * s, WHITE, 1.0)?;
                    painter.round(at([687.0 + 154.0 * part, middle - 7.0, 14.0, 14.0]), 7.0 * s, WHITE, 1.0)?;
                    painter.text(&format!("{value:.0}"), at([864.0, a[1], 40.0, a[3]]), &small, false, WHITE, 0.7)?;
                }
            }
        }
        let heading = self.chosen.map_or("Whole panel", |i| NAMES[i]);
        painter.text(heading, at([612.0, 138.0, 200.0, 24.0]), &title, false, WHITE, 1.0)?;
        if self.chosen.is_some() {
            painter.text("Click beside it to change the whole panel", at([612.0, 164.0, 288.0, 24.0]), &small, false, WHITE, 0.45)?;
        }
        let hint = match look.mode {
            STACKED | ACROSS => "Drag a part to place it anywhere. Drag its corner to resize.",
            _ => "Placed by hand. A preset lines everything up again.",
        };
        painter.text(hint, at([196.0, 570.0, 420.0, 20.0]), &small, false, WHITE, 0.5)?;
        let real = if settings.stats { "Changes show on the real panel as you make them." } else { "The overlay is off. Switch it on to see this over your games." };
        painter.text(real, at([196.0, 590.0, 420.0, 20.0]), &small, false, WHITE, 0.5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_go_round_and_snapping_is_near_only() {
        for colour in SWATCHES {
            assert_eq!(to_rgb(to_hsv(colour)), colour);
        }
        assert_eq!(snap(41.0, [44.0, 90.0].into_iter()), 44.0);
        assert_eq!(snap(31.0, [44.0].into_iter()), 32.0);
    }
}

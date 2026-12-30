//! How the performance panel looks, and the one piece of code that draws it:
//! the panel over a game and the preview in the editor are the same drawing.
use crate::draw::{rect, Painter};
use std::collections::VecDeque;
use windows::core::Result;

/// One above another, side by side, or wherever each was dragged.
pub const STACKED: u8 = 0;
pub const ACROSS: u8 = 1;
pub const FREE: u8 = 2;

/// The strip with the pin, only while the panel can be moved. In panel units.
pub const HEADER: f32 = 24.0;

/// FPS, frame time, processor, graphics card, memory (the order of `stats::ITEMS`).
pub const COUNT: usize = 5;

/// The widest each number gets, so the panel keeps still as they change.
const WIDEST: [&str; COUNT] = ["999", "99.9 ms", "100%", "100%", "100%"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Piece {
    pub x: i32,
    pub y: i32,
    pub size: u32, // per cent
    pub colour: u32,
    pub label: bool,
    pub note: bool,
    pub graph: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Look {
    pub mode: u8,
    pub scale: u32, // per cent, the whole panel
    pub back: u32,
    pub corner: u32,
    pub pad: u32,
    pub shadow: bool,
    pub font: u8,
    /// The FPS number is green, yellow or red by how fast it is.
    pub speed: bool,
    pub pieces: [Piece; COUNT],
}

impl Look {
    /// The panel as it was before it could be changed.
    pub fn standard(graphs: bool, scale: u32) -> Look {
        let piece = Piece { x: 0, y: 0, size: 100, colour: 0xFFFFFF, label: true, note: true, graph: graphs };
        Look { mode: STACKED, scale, back: 0x0B0B0D, corner: 14, pad: 12, shadow: false, font: 0, speed: false, pieces: [piece; COUNT] }
    }

    /// A part being switched on in a hand-made layout goes under the others,
    /// not on top of one. `shown` is the parts that are on.
    pub fn place_new(&mut self, part: usize, shown: u32) {
        if self.mode != FREE {
            return;
        }
        let others = || self.pieces.iter().enumerate().filter(|&(i, _)| i != part && shown & (1 << i) != 0);
        let under = others().map(|(_, p)| p.y + (if p.graph { 46 } else { 24 }) * p.size as i32 / 100).max().unwrap_or(0);
        let left = others().map(|(_, p)| p.x).min().unwrap_or(0);
        (self.pieces[part].x, self.pieces[part].y) = (left, under);
    }

    /// One line of text for the settings file.
    pub fn write(&self) -> String {
        let mut text = format!(
            "{},{},{:06x},{},{},{},{},{}",
            self.mode, self.scale, self.back, self.corner, self.pad, u8::from(self.shadow), self.font, u8::from(self.speed)
        );
        for p in &self.pieces {
            text += &format!(";{},{},{},{:06x},{},{},{}", p.x, p.y, p.size, p.colour, u8::from(p.label), u8::from(p.note), u8::from(p.graph));
        }
        text
    }

    /// `None` if it is not all there; numbers out of range are pulled back in.
    pub fn read(text: &str) -> Option<Look> {
        let mut parts = text.split(';').map(|part| part.split(',').collect::<Vec<_>>());
        let head = parts.next().filter(|h| h.len() == 8)?;
        let number = |t: &str| t.parse::<i64>().ok();
        let colour = |t: &str| u32::from_str_radix(t, 16).ok().filter(|&c| c <= 0xFFFFFF);
        let within = |t: &str, low: i64, high: i64| number(t).map(|n| n.clamp(low, high));
        let mut look = Look::standard(false, 100);
        look.mode = within(head[0], 0, 2)? as u8;
        look.scale = within(head[1], 50, 250)? as u32;
        look.back = colour(head[2])?;
        look.corner = within(head[3], 0, 30)? as u32;
        look.pad = within(head[4], 0, 30)? as u32;
        look.shadow = head[5] == "1";
        look.font = within(head[6], 0, 2)? as u8;
        look.speed = head[7] == "1";
        for piece in &mut look.pieces {
            let p = parts.next().filter(|p| p.len() == 7)?;
            *piece = Piece {
                x: within(p[0], 0, 1200)? as i32,
                y: within(p[1], 0, 800)? as i32,
                size: within(p[2], 60, 400)? as u32,
                colour: colour(p[3])?,
                label: p[4] == "1",
                note: p[5] == "1",
                graph: p[6] == "1",
            };
        }
        Some(look)
    }
}

/// Where everything goes, in panel units.
pub struct Places {
    pub wide: f32,
    pub high: f32,
    /// Which piece, then left, top, width and height inside the panel.
    pub pieces: Vec<(usize, [f32; 4])>,
    /// How far the freely placed pieces were slid to start at the padding.
    pub shift: (f32, f32),
}

/// What one piece shows.
pub struct Shown<'a> {
    pub name: &'a str,
    pub value: &'a str,
    pub note: &'a str,
    pub past: &'a VecDeque<f32>,
}

fn has_note(i: usize) -> bool {
    matches!(i, 0 | 1 | 4)
}

fn slot(painter: &Painter, look: &Look, i: usize) -> Result<f32> {
    // Measured large and brought down, to be exact at any size.
    let big = painter.font_in(look.font, 68.0, true)?;
    Ok(painter.width(WIDEST[i], &big) / 4.0 + 2.0)
}

/// Room for a name and the gap after it.
fn lead(painter: &Painter, look: &Look, i: usize) -> Result<f32> {
    let name = painter.font_in(look.font, 46.0, false)?;
    Ok(painter.width(crate::stats::ITEMS[i].1, &name) / 4.0 + 8.0)
}

/// The piece's own size before `size` is applied.
fn natural(piece: &Piece, i: usize, slot: f32, lead: f32) -> (f32, f32) {
    let note = piece.note && has_note(i);
    let wide = match (piece.label, piece.note) {
        (true, true) => 184.0,
        (true, false) => lead + slot,
        _ if note => slot + 86.0,
        _ => slot,
    };
    let wide = if piece.graph { wide.max(90.0) } else { wide };
    (wide, if piece.graph { 46.0 } else { 24.0 })
}

/// `shown` has a bit for each piece that is on.
pub fn places(painter: &Painter, look: &Look, shown: u32, free: bool) -> Result<Places> {
    let mut sizes = Vec::new();
    for (i, piece) in look.pieces.iter().enumerate().filter(|(i, _)| shown & (1 << i) != 0) {
        let k = piece.size as f32 / 100.0;
        let (w, h) = natural(piece, i, slot(painter, look, i)?, lead(painter, look, i)?);
        sizes.push((i, w * k, h * k));
    }
    // A list lines its numbers up on one right edge.
    if look.mode == STACKED {
        let widest = sizes.iter().map(|s| s.1).fold(0.0, f32::max);
        sizes.iter_mut().for_each(|s| s.1 = widest);
    }
    let (padx, pady) = (look.pad as f32, (look.pad as f32 - 2.0).max(0.0));
    let shift = if look.mode == FREE && !sizes.is_empty() {
        let low = |f: fn(&Piece) -> i32| sizes.iter().map(|s| f(&look.pieces[s.0])).min().unwrap_or(0) as f32;
        (low(|p| p.x), low(|p| p.y))
    } else {
        (0.0, 0.0)
    };
    let top = pady + if free { HEADER } else { 0.0 };
    let (mut x, mut y) = (0.0, 0.0);
    let mut pieces = Vec::new();
    let (mut right, mut bottom) = (0.0f32, 0.0f32);
    for (i, w, h) in sizes {
        let (at_x, at_y) = match look.mode {
            STACKED => (0.0, y),
            ACROSS => (x, 0.0),
            _ => (look.pieces[i].x as f32 - shift.0, look.pieces[i].y as f32 - shift.1),
        };
        x += w + 18.0;
        y += h;
        (right, bottom) = (right.max(at_x + w), bottom.max(at_y + h));
        pieces.push((i, [padx + at_x, top + at_y, w, h]));
    }
    let mut wide = right + padx * 2.0;
    let mut high = bottom + pady * 2.0 + if free { HEADER } else { 0.0 };
    // Room for the words and the pin, and something to take hold of.
    if free {
        wide = wide.max(124.0);
    }
    if pieces.is_empty() {
        (wide, high) = (wide.max(124.0), high.max(24.0));
    }
    Ok(Places { wide: wide.max(8.0), high: high.max(8.0), pieces, shift })
}

fn by_speed(value: &str) -> Option<u32> {
    let fps: f32 = value.parse().ok()?;
    Some(if fps >= 60.0 { 0x4CE06A } else if fps >= 30.0 { 0xFFD84A } else { 0xFF5C5C })
}

/// Draws the panel with its corner at (`ox`, `oy`), `unit` pixels to a panel
/// unit. `rows` has one entry for every piece, on or not.
#[allow(clippy::too_many_arguments)]
pub fn draw(painter: &Painter, look: &Look, places: &Places, rows: &[Shown], opacity: u32, free: bool, ox: f32, oy: f32, unit: f32) -> Result<()> {
    let r = |x: f32, y: f32, w: f32, h: f32| rect(ox + x * unit, oy + y * unit, w * unit, h * unit);
    let solid = opacity as f32 / 100.0;
    let (wide, high) = (places.wide, places.high);
    let corner = (look.corner as f32).min(wide.min(high) / 2.0) * unit;
    // Clear pixels let the mouse through, so while it can be moved there is
    // always something there to catch.
    let backing = if free { solid.max(0.35) } else { solid };
    if backing > 0.0 {
        painter.round(r(0.0, 0.0, wide, high), corner, look.back, backing)?;
        painter.round(r(0.0, 0.0, wide, high), corner, 0xFFFFFF, 0.05 * backing)?;
    }
    if free {
        let small = painter.font(10.5 * unit, false)?;
        painter.text("Drag to move", r(12.0, 3.0, 140.0, 20.0), &small, false, 0xFFFFFF, 0.75)?;
        painter.fill(r(wide - 32.0, 4.0, 26.0, 20.0), 10.0 * unit, 0xFFFFFF, 1.0)?;
        painter.text("\u{E718}", r(wide - 32.0, 4.0, 26.0, 20.0), &painter.icons(10.0 * unit)?, true, 0x000000, 1.0)?;
    }
    for &(i, [x, y, w, h]) in &places.pieces {
        let (piece, row) = (&look.pieces[i], &rows[i]);
        let k = piece.size as f32 / 100.0;
        let u = k * unit;
        let small = painter.font_in(look.font, 10.5 * u, false)?;
        let name = painter.font_in(look.font, 11.5 * u, false)?;
        let big = painter.font_in(look.font, 17.0 * u, true)?;
        // Inside the piece, in its own units.
        let (ix, iy) = (ox + x * unit, oy + y * unit);
        let p = |x: f32, y: f32, w: f32, h: f32| rect(ix + x * u, iy + y * u, w * u, h * u);
        let inner = w / k;
        let say = |text: &str, area: [f32; 4], format: &_, colour: u32, alpha: f32| -> Result<()> {
            let [x, y, w, h] = area;
            if look.shadow {
                let off = (unit).max(1.0);
                let under = p(x, y, w, h);
                painter.text(text, rect(under.left + off, under.top + off, under.right - under.left, under.bottom - under.top), format, false, 0x000000, 0.85 * alpha)?;
            }
            painter.text(text, p(x, y, w, h), format, false, colour, alpha)
        };
        let colour = piece.colour;
        let number = if i == 0 && look.speed { by_speed(row.value).unwrap_or(colour) } else { colour };
        let across = painter.width(row.value, &big) / u;
        let room = slot(painter, look, i)?;
        if piece.label {
            say(row.name, [0.0, 2.0, 50.0, 20.0], &name, colour, 0.65)?;
            if piece.note {
                say(row.note, [42.0, 2.0, 82.0, 20.0], &small, colour, 0.5)?;
            }
            say(row.value, [inner - across, 0.0, across + 2.0, 22.0], &big, number, 1.0)?;
        } else if piece.note && has_note(i) {
            say(row.value, [room - across - 2.0, 0.0, across + 2.0, 22.0], &big, number, 1.0)?;
            say(row.note, [room + 6.0, 2.0, inner - room - 6.0, 20.0], &small, colour, 0.5)?;
        } else {
            say(row.value, [(inner - across) / 2.0, 0.0, across + 2.0, 22.0], &big, number, 1.0)?;
        }
        if piece.graph {
            // Percentages fill to 100; the others to their own highest.
            let top = if i >= 2 { 100.0 } else { row.past.iter().copied().fold(1.0, f32::max) * 1.1 };
            let history = crate::stats::HISTORY;
            let each = inner / history as f32;
            let start = history.saturating_sub(row.past.len());
            let tall_most = h / k - 28.0;
            painter.fill(p(0.0, 41.0, inner, 1.0), 0.0, colour, 0.18)?;
            for (n, &value) in row.past.iter().enumerate() {
                let tall = (value / top).clamp(0.0, 1.0) * tall_most;
                let newest = n + 1 == row.past.len();
                painter.fill(p((start + n) as f32 * each, 41.0 - tall, (each - 1.0).max(each * 0.6), tall), 0.0, number, if newest { 0.95 } else { 0.45 })?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_survives_the_settings_file() {
        let mut look = Look::standard(true, 125);
        (look.mode, look.back, look.speed) = (FREE, 0x102030, true);
        look.pieces[0] = Piece { x: 40, y: 8, size: 220, colour: 0x4CE06A, label: false, note: false, graph: false };
        assert_eq!(Look::read(&look.write()), Some(look));
    }

    #[test]
    fn a_new_part_goes_under_the_others() {
        let mut look = Look::standard(false, 100);
        look.mode = FREE;
        (look.pieces[0].x, look.pieces[0].y, look.pieces[0].size) = (30, 10, 200);
        look.place_new(3, 1 | 8);
        assert_eq!((look.pieces[3].x, look.pieces[3].y), (30, 58));
    }

    #[test]
    fn bad_values_are_refused_or_pulled_in() {
        assert_eq!(Look::read(""), None);
        assert_eq!(Look::read("0,100,zz,1,1,0,0,0"), None);
        let text = Look::standard(false, 100).write().replacen("0,100,0b0b0d,14", "9,9000,0b0b0d,900", 1);
        let look = Look::read(&text).unwrap();
        assert_eq!((look.mode, look.scale, look.corner), (FREE, 250, 30));
    }
}

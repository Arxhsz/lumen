//! Small sounds, made here rather than shipped as files.
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

#[derive(Clone, Copy)]
pub enum Chime {
    Shot,
    Clip,
    Start,
    Stop,
}

const RATE: u32 = 22_050;

/// A quiet run of soft notes as a WAV file in memory.
fn wave(notes: &[(f32, f32)]) -> Vec<u8> {
    let mut samples = Vec::new();
    for &(pitch, seconds) in notes {
        let count = (seconds * RATE as f32) as usize;
        for n in 0..count {
            let t = n as f32 / RATE as f32;
            // A quick, smooth start and a fading tail: no clicks.
            let level = (t / 0.004).min(1.0) * (1.0 - n as f32 / count as f32).powi(2);
            let value = (t * pitch * std::f32::consts::TAU).sin() * level * 0.16;
            samples.push((value * i16::MAX as f32) as i16);
        }
    }
    let data = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    for part in [&16u32.to_le_bytes()[..], &1u16.to_le_bytes(), &1u16.to_le_bytes(), &RATE.to_le_bytes(), &(RATE * 2).to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes()] {
        out.extend(part);
    }
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// True if a sound was started.
pub fn play(chime: Chime) -> bool {
    if !crate::config::load().is_ok_and(|s| s.sounds) {
        return false;
    }
    let notes: &[(f32, f32)] = match chime {
        Chime::Shot => &[(1320.0, 0.05), (1760.0, 0.07)],
        Chime::Clip => &[(880.0, 0.08), (1175.0, 0.08), (1568.0, 0.14)],
        Chime::Start => &[(660.0, 0.07), (990.0, 0.09)],
        Chime::Stop => &[(990.0, 0.07), (660.0, 0.11)],
    };
    // Kept for good: Windows reads it while it plays, and there are only a few.
    let sound = Box::leak(wave(notes).into_boxed_slice());
    unsafe {
        let _ = PlaySoundW(PCWSTR(sound.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
    true
}

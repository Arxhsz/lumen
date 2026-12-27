//! Finds screenshots by what is in them ("car", "people", "mountains"). A small
//! picture-and-words model (TinyCLIP, built into Lumen) is run by Windows' own
//! machine-learning engine on this PC. Nothing is sent anywhere.
use std::collections::HashMap;
use windows::core::{Interface, Result, HSTRING};
use windows::AI::MachineLearning::{
    LearningModel, LearningModelBinding, LearningModelDevice, LearningModelDeviceKind, LearningModelSession,
    TensorFloat, TensorInt64Bit,
};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference};

const MODEL: &[u8] = include_bytes!("../model/tinyclip.onnx");
const MERGES: &str = include_str!("../model/merges.txt");
const SIDE: usize = 224;
const START: i64 = 49406;
const END: i64 = 49407;

/// The model's way of splitting words into numbered pieces.
struct Words {
    ids: HashMap<String, i64>,
    ranks: HashMap<(String, String), usize>,
    letters: [char; 256], // how each byte is written in the lists
}

impl Words {
    fn new() -> Words {
        let printable = |b: u32| (33..=126).contains(&b) || (161..=172).contains(&b) || (174..=255).contains(&b);
        let mut letters = ['\0'; 256];
        let mut order = Vec::with_capacity(256);
        let mut extra = 0;
        for b in 0..256u32 {
            letters[b as usize] = if printable(b) {
                order.push(b as usize);
                char::from_u32(b).unwrap_or('\0')
            } else {
                extra += 1;
                char::from_u32(255 + extra).unwrap_or('\0')
            };
        }
        order.extend((0..256u32).filter(|&b| !printable(b)).map(|b| b as usize));
        // Numbered as the model expects: single bytes, then bytes ending a word, then the joined pairs.
        let mut ids = HashMap::with_capacity(50_000);
        for (i, &b) in order.iter().enumerate() {
            ids.insert(letters[b].to_string(), i as i64);
            ids.insert(format!("{}</w>", letters[b]), 256 + i as i64);
        }
        let mut ranks = HashMap::with_capacity(50_000);
        for (i, line) in MERGES.lines().enumerate() {
            if let Some((a, b)) = line.split_once(' ') {
                ids.insert(format!("{a}{b}"), 512 + i as i64);
                ranks.insert((a.to_string(), b.to_string()), i);
            }
        }
        Words { ids, ranks, letters }
    }

    fn pieces(&self, word: &str) -> Vec<i64> {
        let mut parts: Vec<String> = word.bytes().map(|b| self.letters[b as usize].to_string()).collect();
        if let Some(last) = parts.last_mut() {
            last.push_str("</w>");
        }
        // Join the most common neighbours first until nothing more is known.
        while parts.len() > 1 {
            let best = (0..parts.len() - 1)
                .filter_map(|i| Some((*self.ranks.get(&(parts[i].clone(), parts[i + 1].clone()))?, i)))
                .min();
            let Some((_, i)) = best else { break };
            let next = parts.remove(i + 1);
            parts[i].push_str(&next);
        }
        parts.iter().filter_map(|p| self.ids.get(p).copied()).collect()
    }

    fn numbers(&self, text: &str) -> Vec<i64> {
        let mut out = vec![START];
        let mut word = String::new();
        let mut letters = false;
        // Words are runs of letters or of symbols; every digit stands alone.
        for c in text.to_lowercase().chars().chain([' ']) {
            let keeps = !c.is_whitespace() && !c.is_numeric() && (word.is_empty() || c.is_alphabetic() == letters);
            if !keeps && !word.is_empty() {
                out.extend(self.pieces(&word));
                word.clear();
            }
            if c.is_numeric() {
                out.extend(self.pieces(&c.to_string()));
            } else if !c.is_whitespace() {
                letters = c.is_alphabetic();
                word.push(c);
            }
        }
        out.truncate(76);
        out.push(END);
        out
    }
}

pub struct Model {
    session: LearningModelSession,
    words: Words,
}

/// The middle of the picture, shrunk to the model's square, as it wants numbers.
fn square(bgra: &[u8], width: usize, height: usize) -> Vec<f32> {
    const MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
    const SPREAD: [f32; 3] = [0.268_629_54, 0.261_302_58, 0.275_777_11];
    let side = width.min(height).max(1);
    let (left, top) = ((width - side.min(width)) / 2, (height - side.min(height)) / 2);
    let step = side as f32 / SIDE as f32;
    let mut out = vec![0.0; 3 * SIDE * SIDE];
    for y in 0..SIDE {
        let y0 = (y as f32 * step) as usize;
        let y1 = (((y + 1) as f32 * step) as usize).clamp(y0 + 1, side);
        for x in 0..SIDE {
            let x0 = (x as f32 * step) as usize;
            let x1 = (((x + 1) as f32 * step) as usize).clamp(x0 + 1, side);
            // The average of all the pixels this one stands for.
            let mut sum = [0u32; 3];
            for row in y0..y1 {
                let at = ((top + row) * width + left + x0) * 4;
                for pixel in bgra[at..at + (x1 - x0) * 4].chunks_exact(4) {
                    for (s, &v) in sum.iter_mut().zip(pixel) {
                        *s += v as u32;
                    }
                }
            }
            let count = ((x1 - x0) * (y1 - y0)) as f32;
            for channel in 0..3 {
                let value = sum[2 - channel] as f32 / count / 255.0;
                out[channel * SIDE * SIDE + y * SIDE + x] = (value - MEAN[channel]) / SPREAD[channel];
            }
        }
    }
    out
}

impl Model {
    /// Takes a moment and some memory, so only for as long as it is needed.
    pub fn load() -> Result<Model> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(MODEL)?;
        writer.StoreAsync()?.get()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let model = LearningModel::LoadFromStream(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
        // The processor: this small whole-number model runs well on any PC that way.
        let device = LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?;
        Ok(Model { session: LearningModelSession::CreateFromModelOnDevice(&model, &device)?, words: Words::new() })
    }

    fn run(&self, pixels: &[f32], numbers: &[i64], output: &str) -> Result<Vec<f32>> {
        let binding = LearningModelBinding::CreateFromSession(&self.session)?;
        let shape = [1, numbers.len() as i64];
        binding.Bind(&HSTRING::from("input_ids"), &TensorInt64Bit::CreateFromShapeArrayAndDataArray(&shape, numbers)?)?;
        binding.Bind(&HSTRING::from("attention_mask"), &TensorInt64Bit::CreateFromShapeArrayAndDataArray(&shape, &vec![1; numbers.len()])?)?;
        let shape = [1, 3, SIDE as i64, SIDE as i64];
        binding.Bind(&HSTRING::from("pixel_values"), &TensorFloat::CreateFromShapeArrayAndDataArray(&shape, pixels)?)?;
        let result = self.session.Evaluate(&binding, &HSTRING::new())?;
        let tensor: TensorFloat = result.Outputs()?.Lookup(&HSTRING::from(output))?.cast()?;
        let mut values: Vec<f32> = tensor.GetAsVectorView()?.into_iter().collect();
        let length = values.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
        values.iter_mut().for_each(|v| *v /= length);
        Ok(values)
    }

    pub fn picture(&self, bgra: &[u8], width: usize, height: usize) -> Result<Vec<f32>> {
        self.run(&square(bgra, width, height), &[START, END], "image_embeds")
    }

    pub fn words(&self, text: &str) -> Result<Vec<f32>> {
        self.run(&vec![0.0; 3 * SIDE * SIDE], &self.words.numbers(text), "text_embeds")
    }
}

/// How alike two descriptions are.
pub fn alike(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// Everyday things a picture is weighed against, so that "match" means "more
/// this than anything else" and a search for something absent finds nothing.
pub const OTHERS: [&str; 28] = [
    "a photo", "a screenshot of text", "a video game", "a website", "a chat conversation", "a person", "a face",
    "an animal", "a car", "a building", "a city", "a landscape", "the sky", "water", "a tree", "a room", "food",
    "a drawing", "a chart", "a map", "code on a computer screen", "a menu", "a logo", "a weapon", "a plane",
    "space", "a night scene", "a document",
];

/// From 0 to 1: how much `picture` is what was asked for rather than one of the others.
pub fn score(picture: &[f32], asked: &[Vec<f32>], others: &[Vec<f32>]) -> f32 {
    asked
        .iter()
        .map(|words| {
            let mine = (100.0 * alike(picture, words)).exp();
            // One of the others that means the same thing is no competition.
            let rest: f32 = others.iter().filter(|o| alike(o, words) < 0.9).map(|o| (100.0 * alike(picture, o)).exp()).sum();
            mine / (mine + rest)
        })
        .fold(0.0, f32::max)
}

/// The score from which a picture counts as found.
pub const FOUND: f32 = 0.1;

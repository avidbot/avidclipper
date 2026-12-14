use std::{collections::VecDeque, sync::Arc};
pub const W: usize = 1920;
pub const H: usize = 1080;
pub type Packet = Arc<[u8]>;
pub fn nals(data: &[u8]) -> impl Iterator<Item = (usize, u8)> + '_ {
    data.windows(4).enumerate().filter_map(|(i, b)| {
        if b[..3] == [0, 0, 1] {
            Some((if i > 0 && data[i - 1] == 0 { i - 1 } else { i }, b[3] & 31))
        } else {
            None
        }
    })
}
pub fn access_unit(bytes: &[u8], headers: &mut Vec<u8>) -> Packet {
    let mut start = None;
    for (index, kind) in nals(bytes) {
        match kind {
            7 => start = Some(index),
            1 | 5 => {
                if let Some(i) = start {
                    headers.clear();
                    headers.extend_from_slice(&bytes[i..index]);
                } else if kind == 5 && !headers.is_empty() {
                    return [headers.as_slice(), bytes].concat().into();
                }
                break;
            }
            _ => {}
        }
    }
    Arc::from(bytes)
}
pub fn idr(bytes: &[u8]) -> bool {
    nals(bytes)
        .find(|(_, k)| matches!(k, 1 | 5))
        .is_some_and(|(_, k)| k == 5)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub width: usize,
    pub height: usize,
    pub quality: u32,
}
impl Format {
    pub const HEIGHTS: [usize; 7] = [360, 380, 480, 540, 720, 900, 1080];
    pub const FULL: Self = Self {
        width: W,
        height: H,
        quality: 0,
    };
    pub fn new(height: usize, quality: u32) -> Self {
        let height = if Self::HEIGHTS.contains(&height) {
            height
        } else {
            H
        };
        Self {
            width: ((height * 16 + 18) / 36) * 4,
            height,
            quality,
        }
    }
    pub fn words(self) -> usize {
        self.width * self.height * 3 / 8
    }
}
pub struct Replay {
    pub format: Format,
    fps: u32,
    limit: usize,
    bytes: usize,
    frames: VecDeque<(Packet, Packet)>,
    keys: VecDeque<usize>,
    first: usize,
}
impl Replay {
    pub fn new(seconds: u32, fps: u32) -> Self {
        Self {
            fps,
            format: Format::FULL,
            limit: (seconds * fps) as usize,
            bytes: 0,
            frames: VecDeque::new(),
            keys: VecDeque::new(),
            first: 0,
        }
    }
    pub fn matches(&self, seconds: u32, fps: u32) -> bool {
        self.fps == fps && self.limit == (seconds * fps) as usize
    }
    pub fn push(&mut self, v: Packet, a: Packet) {
        let unique = self
            .frames
            .back()
            .is_none_or(|(prev, _)| !Arc::ptr_eq(prev, &v));
        if unique && idr(&v) {
            self.keys.push_back(self.first + self.frames.len())
        }
        if self.keys.is_empty() {
            return;
        }
        self.bytes += a.len() + if unique { v.len() } else { 0 };
        self.frames.push_back((v, a));
        // Keep the preceding keyframe so the saved clip can start decoding immediately.
        while self.keys.len() > 1
            && (self.first + self.frames.len() >= self.keys[1] + self.limit
                || self.bytes > 768 * 1024 * 1024)
        {
            self.keys.pop_front();
            while self.first < self.keys[0] {
                let (v, a) = self.frames.pop_front().unwrap();
                self.bytes -= a.len();
                if self.frames.front().is_none_or(|(n, _)| !Arc::ptr_eq(n, &v)) {
                    self.bytes -= v.len()
                }
                self.first += 1;
            }
        }
        if self.bytes > 768 * 1024 * 1024 {
            self.frames.clear();
            self.keys.clear();
            self.bytes = 0;
            self.first = 0;
        }
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
    pub fn snapshot(&self) -> Clip {
        Clip {
            fps: self.fps,
            format: self.format,
            frames: self.frames.clone(),
        }
    }
}
#[derive(Clone)]
pub struct Clip {
    pub format: Format,
    pub fps: u32,
    pub frames: VecDeque<(Packet, Packet)>,
}
impl Clip {
    pub fn duration(&self) -> f64 {
        self.frames.len() as f64 / self.fps as f64
    }
}
#[test]
fn keep_decodable() {
    let mut r = Replay::new(2, 3);
    let mut h = vec![];
    let first = access_unit(
        &[0, 0, 0, 1, 103, 2, 0, 0, 1, 104, 1, 0, 0, 1, 101, 1],
        &mut h,
    );
    assert!(idr(&first));
    for i in 0..17 {
        let v = access_unit(&[0, 0, 1, if i % 3 == 0 { 101 } else { 65 }, 22], &mut h);
        r.push(v, Arc::from([]));
    }
    let clip = r.snapshot();
    assert_eq!(clip.frames.len(), 8);
    assert!(idr(&clip.frames[0].0));
    assert!(clip.frames[0].0.starts_with(&h));
}

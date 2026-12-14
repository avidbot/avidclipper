use super::*;
use crate::gpu::{Capture, Desktop, Source};

pub unsafe fn open(h: HWND, m: HMONITOR, window_first: bool) -> Option<Source> {
    if gpu::fullscreen(h) != Some(m) {
        return None;
    }
    if window_first {
        Capture::new(h).ok().map(Source::Window)
    } else {
        Desktop::new(h, m).ok().map(Source::Screen)
    }
}

// A live cursor or clock on a frozen desktop isn't evidence that the game is rendering.
pub struct Watch {
    reference: Option<[u8; 576]>,
    changed: Instant,
    motion: Duration,
    last: Instant,
    pub valid: bool,
}
impl Watch {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            reference: None,
            changed: now,
            motion: Duration::ZERO,
            last: now,
            valid: false,
        }
    }
    pub fn observe(&mut self, pixels: &[u32]) {
        let fmt = crate::SESSION.get();
        let mut sample = [0u8; 576];
        for (i, val) in sample.iter_mut().enumerate() {
            let x = (2 * (i % 32) + 1) * fmt.width / 64;
            let y = (2 * (i / 32) + 1) * fmt.height / 36;
            *val = if pixels.len() == fmt.words() {
                (pixels[(y * fmt.width + x) / 4] >> ((x % 4) * 8)) as u8
            } else {
                (pixels[(fmt.height - 1 - y) * fmt.width + x] >> 8) as u8
            };
        }
        if let Some(prev) = self.reference {
            let delta = sample
                .iter()
                .zip(prev)
                .filter(|(a, b)| a.abs_diff(*b) > 5)
                .count();
            if delta < 9 {
                return;
            }
            self.valid = true;
            self.changed = Instant::now();
            self.motion = Duration::ZERO;
        }
        self.reference = Some(sample);
    }
    pub fn stalled(&mut self, now: Instant, moving: bool) -> bool {
        if moving {
            self.motion += now
                .saturating_duration_since(self.last)
                .min(Duration::from_millis(100))
        }
        self.last = now;
        let age = now.saturating_duration_since(self.changed);
        (!self.valid && age > Duration::from_secs(2))
            || (age > Duration::from_millis(1250) && self.motion > Duration::from_millis(600))
    }
}
#[test]
fn flat_frames_and_cursor_are_not_gameplay() {
    let mut watch = Watch::new();
    let mut pixels = vec![0u32; native::NV12_WORDS];
    watch.observe(&pixels);
    pixels[(30 * W + 30) / 4] = u32::MAX;
    watch.observe(&pixels);
    assert!(!watch.valid);
    assert!(watch.stalled(Instant::now() + Duration::from_secs(3), false));
    pixels.fill(0x88888888);
    watch.observe(&pixels);
    assert!(watch.valid);
    let now = Instant::now();
    assert!(!watch.stalled(now + Duration::from_secs(4), false));
    for i in 1..=8 {
        watch.stalled(now + Duration::from_millis(4000 + i * 100), true);
    }
    assert!(watch.stalled(now + Duration::from_secs(5), true));
}

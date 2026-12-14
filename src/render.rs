//! Keep capture time independent of encoder completion time.
use avidclipper::{Packet, Replay};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::{collections::VecDeque, io};
enum Audio {
    Ready(Packet),
    Pending(Receiver<Packet>, usize, std::time::Instant),
}
#[derive(Default)]
pub struct Timeline {
    slots: VecDeque<(bool, Audio)>,
    last: Option<Packet>,
}
impl Timeline {
    pub fn tick(&mut self, new_picture: bool, pcm: Packet) {
        self.slots.push_back((new_picture, Audio::Ready(pcm)));
    }
    pub fn audio(&mut self, new_picture: bool, rx: Receiver<Packet>, len: usize) {
        self.slots.push_back((
            new_picture,
            Audio::Pending(rx, len, std::time::Instant::now()),
        ));
    }
    pub fn present(
        &mut self,
        ring: &mut Replay,
        mut next: impl FnMut() -> io::Result<Option<Packet>>,
    ) -> io::Result<u32> {
        let mut fresh = 0;
        while let Some((picture, audio)) = self.slots.front_mut() {
            if let Audio::Pending(rx, len, requested) = audio {
                *audio = match rx.try_recv() {
                    Ok(p) => Audio::Ready(p),
                    Err(TryRecvError::Empty)
                        if requested.elapsed() < std::time::Duration::from_millis(120) =>
                    {
                        break
                    }
                    Err(_) => Audio::Ready(vec![0; *len].into()),
                };
            }
            if *picture {
                let Some(packet) = next()? else { break };
                self.last = Some(packet);
                fresh += 1;
            }
            let (_, Audio::Ready(pcm)) = self.slots.pop_front().unwrap() else {
                unreachable!()
            };
            if let Some(frame) = &self.last {
                ring.push(frame.clone(), pcm)
            }
        }
        Ok(fresh)
    }
    pub fn waiting(&self) -> usize {
        self.slots.len()
    }
}
#[test]
fn delayed_frames_keep_their_audio() {
    use std::sync::Arc;
    let mut timeline = Timeline::default();
    let mut ring = Replay::new(10, 30);
    for (n, fresh) in [true, false, true, false].into_iter().enumerate() {
        timeline.tick(fresh, Arc::from([n as u8]));
    }
    let mut input = Some(Arc::from([0, 0, 1, 101, 1]));
    assert_eq!(timeline.present(&mut ring, || Ok(input.take())).unwrap(), 1);
    assert_eq!(timeline.waiting(), 2);
    timeline
        .present(&mut ring, || Ok(Some(Arc::from([0, 0, 1, 65, 2]))))
        .unwrap();
    let clip = ring.snapshot();
    for (i, (v, a)) in clip.frames.iter().enumerate() {
        assert_eq!(v[4] as usize, 1 + i / 2);
        assert_eq!(a[0] as usize, i);
    }
    assert_eq!(clip.frames.len(), 4);
}

#[test]
fn late_audio_cannot_shift_video() {
    use std::sync::{mpsc, Arc};
    let (tx, rx) = mpsc::sync_channel(1);
    let mut timeline = Timeline::default();
    let mut ring = Replay::new(2, 60);
    timeline.slots.push_back((
        true,
        Audio::Pending(
            rx,
            4,
            std::time::Instant::now() - std::time::Duration::from_secs(1),
        ),
    ));
    timeline.tick(false, Arc::from([3; 4]));
    timeline
        .present(&mut ring, || Ok(Some(Arc::from([0, 0, 1, 101, 1]))))
        .unwrap();
    assert!(tx.send(Arc::from([1; 4])).is_err());
    let clip = ring.snapshot();
    assert_eq!(&*clip.frames[0].1, &[0; 4]);
    assert_eq!(&*clip.frames[1].1, &[3; 4]);
}

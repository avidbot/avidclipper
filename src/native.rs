use super::*;
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Multithread, ID3D11Texture2D};
use windows::{
    core::{Error, Interface, Result, VARIANT},
    Win32::{Media::MediaFoundation::*, System::Com::*},
};
#[cfg(test)]
pub const NV12_WORDS: usize = W * H * 3 / 8;
pub struct Runtime;
impl Runtime {
    pub fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                CoUninitialize();
                return Err(e);
            }
            Ok(Self)
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize()
        }
    }
}
pub fn time(i: u64, fps: u32) -> i64 {
    (i * 10_000_000 / fps as u64) as i64
}
pub unsafe fn video_type(fps: u32, encoded: bool, fmt: Format) -> Result<IMFMediaType> {
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ty.SetGUID(
        &MF_MT_SUBTYPE,
        if encoded {
            &MFVideoFormat_H264
        } else {
            &MFVideoFormat_NV12
        },
    )?;
    ty.SetUINT64(
        &MF_MT_FRAME_SIZE,
        ((fmt.width as u64) << 32) | fmt.height as u64,
    )?;
    ty.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
    ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
    if encoded {
        ty.SetUINT32(&MF_MT_AVG_BITRATE, tray::mbps(fmt.quality, fps) * 1_000_000)?;
        ty.SetUINT32(&MF_MT_MPEG2_PROFILE, 77)?;
    } else {
        ty.SetUINT32(&MF_MT_DEFAULT_STRIDE, fmt.width as u32)?;
    }
    Ok(ty)
}
unsafe fn empty(size: u32) -> Result<IMFSample> {
    let sample = MFCreateSample()?;
    sample.AddBuffer(&MFCreateMemoryBuffer(size)?)?;
    Ok(sample)
}
pub unsafe fn sample(data: &[u8], at: i64, dur: i64) -> Result<IMFSample> {
    let s = empty(data.len() as u32)?;
    let b = s.GetBufferByIndex(0)?;
    let mut p = std::ptr::null_mut();
    b.Lock(&mut p, None, None)?;
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    b.Unlock()?;
    b.SetCurrentLength(data.len() as u32)?;
    s.SetSampleTime(at)?;
    s.SetSampleDuration(dur)?;
    Ok(s)
}
unsafe fn candidates(hardware: bool) -> Result<Vec<IMFActivate>> {
    let mut array = std::ptr::null_mut();
    let mut n = 0;
    let flags = if hardware {
        MFT_ENUM_FLAG_HARDWARE
    } else {
        MFT_ENUM_FLAG_SYNCMFT
    };
    let info = |subtype| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        flags | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&info(MFVideoFormat_NV12)),
        Some(&info(MFVideoFormat_H264)),
        &mut array,
        &mut n,
    )?;
    let mut list = vec![];
    for i in 0..n {
        if let Some(obj) = (*array.add(i as usize)).take() {
            list.push(obj)
        }
    }
    CoTaskMemFree(Some(array.cast()));
    // Prefer the integrated Intel video engine to leave the discrete GPU for the game.
    list.sort_by_key(|a| {
        let mut name = [0u16; 256];
        let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, None);
        !String::from_utf16_lossy(&name).contains("Quick Sync")
    });
    Ok(list)
}
pub struct Encoder {
    fmt: Format,
    act: IMFActivate,
    manager: Option<IMFDXGIDeviceManager>,
    mft: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    credits: u32,
    fps: u32,
    seq: u64,
    pub hardware: bool,
    scratch: Vec<u8>,
    headers: Vec<u8>,
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.act.ShutdownObject();
        }
    }
}
impl Encoder {
    pub unsafe fn new(
        fmt: Format,
        fps: u32,
        allow_hw: bool,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let mut last = Error::from(MF_E_TOPO_CODEC_NOT_FOUND);
        for dev in [device, None]
            .into_iter()
            .take(if device.is_some() { 2 } else { 1 })
        {
            for hw in [true, false] {
                if dev.is_some() && !hw {
                    continue;
                }
                if hw && !allow_hw {
                    continue;
                }
                for a in candidates(hw).unwrap_or_default() {
                    #[cfg(test)]
                    {
                        let mut name = [0u16; 256];
                        let mut len = 0;
                        let _ =
                            a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, Some(&mut len));
                        println!(
                            "{}",
                            String::from_utf16_lossy(&name[..(len as usize).min(256)])
                        );
                    }
                    match Self::setup(fmt, &a, fps, hw, dev) {
                        Ok(enc) => return Ok(enc),
                        Err(e) => {
                            eprintln!("H264 hw={hw} {e}");
                            last = e;
                            let _ = a.ShutdownObject();
                        }
                    }
                }
            }
        }
        Err(last)
    }
    unsafe fn setup(
        fmt: Format,
        a: &IMFActivate,
        fps: u32,
        hardware: bool,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let mft: IMFTransform = a.ActivateObject()?;
        let attrs = mft.GetAttributes()?;
        let events = if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            Some(mft.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };
        let manager = if let Some(dev) = device {
            let ctx = dev.GetImmediateContext()?;
            let _ = ctx
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(dev, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            Some(manager)
        } else {
            None
        };
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        if let Ok(api) = mft.cast::<ICodecAPI>() {
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps));
        }
        mft.SetOutputType(0, &video_type(fps, true, fmt)?, 0)?;
        mft.SetInputType(0, &video_type(fps, false, fmt)?, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Self {
            fmt,
            act: a.clone(),
            manager,
            mft,
            events,
            credits: 0,
            fps,
            seq: 0,
            hardware,
            scratch: vec![],
            headers: vec![],
        })
    }
    unsafe fn output(&mut self, out: &mut Vec<Arc<[u8]>>) -> Result<bool> {
        let info = self.mft.GetOutputStreamInfo(0)?;
        let supplied = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let mut packet = MFT_OUTPUT_DATA_BUFFER::default();
        if !supplied {
            packet.pSample = ManuallyDrop::new(Some(empty(info.cbSize.max(1048576))?));
        }
        let result = self
            .mft
            .ProcessOutput(0, std::slice::from_mut(&mut packet), &mut 0);
        let s = ManuallyDrop::take(&mut packet.pSample);
        ManuallyDrop::drop(&mut packet.pEvents);
        if let Err(e) = result {
            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(false);
            }
            if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                let ty = self.mft.GetOutputAvailableType(0, 0)?;
                self.mft.SetOutputType(0, &ty, 0)?;
                return Ok(true);
            }
            return Err(e);
        }
        if let Some(s) = s {
            let buf = s.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0;
            buf.Lock(&mut p, None, Some(&mut len))?;
            if len > 0 {
                let data = std::slice::from_raw_parts(p, len as usize);
                let frame = avidclipper::access_unit(data, &mut self.headers);
                out.push(frame);
            }
            buf.Unlock()?;
        }
        Ok(true)
    }
    pub unsafe fn pump(&mut self, out: &mut Vec<Arc<[u8]>>) -> Result<()> {
        if let Some(events) = self.events.clone() {
            loop {
                let ev = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(e) => return Err(e),
                };
                ev.GetStatus()?.ok()?;
                let ty = ev.GetType()? as i32;
                if ty == METransformNeedInput.0 {
                    self.credits += 1
                }
                if ty == METransformHaveOutput.0 {
                    self.output(out)?;
                }
            }
        } else {
            while self.output(out)? {}
        }
        Ok(())
    }
    pub unsafe fn feed(
        &mut self,
        pixels: &[u32],
        texture: Option<&ID3D11Texture2D>,
        out: &mut Vec<Arc<[u8]>>,
    ) -> Result<()> {
        if self.events.is_some() {
            let start = Instant::now();
            while self.credits == 0 {
                self.pump(out)?;
                if self.credits > 0 {
                    break;
                }
                if start.elapsed() > Duration::from_secs(2) {
                    return Err(MF_E_NOTACCEPTING.into());
                }
                thread::sleep(Duration::from_millis(1));
            }
            self.credits -= 1;
        }
        let fmt = self.fmt;
        let at = time(self.seq, self.fps);
        let duration = time(self.seq + 1, self.fps) - at;
        let s = if let Some(tex) = texture {
            let s = MFCreateSample()?;
            let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            b.SetCurrentLength((fmt.words() * 4) as u32)?;
            s.AddBuffer(&b)?;
            s.SetSampleTime(at)?;
            s.SetSampleDuration(duration)?;
            s
        } else {
            let bytes = if pixels.len() == fmt.words() {
                std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), fmt.words() * 4)
            } else {
                convert(fmt, pixels, &mut self.scratch);
                &self.scratch
            };
            sample(bytes, at, duration)?
        };
        self.mft.ProcessInput(0, &s, 0)?;
        self.seq += 1;
        self.pump(out)
    }
}
// Bottom-up BGRA fallback for GDI and devices without a video processor.
fn convert(fmt: Format, src: &[u32], dst: &mut Vec<u8>) {
    assert_eq!(src.len(), fmt.width * fmt.height);
    dst.resize(fmt.words() * 4, 0);
    for y in (0..fmt.height).step_by(2) {
        for x in (0..fmt.width).step_by(2) {
            let (mut u, mut v) = (0i32, 0i32);
            for dy in 0..2 {
                for dx in 0..2 {
                    let p = src[(fmt.height - 1 - y - dy) * fmt.width + x + dx];
                    let (r, g, b) = (
                        ((p >> 16) & 255) as i32,
                        ((p >> 8) & 255) as i32,
                        (p & 255) as i32,
                    );
                    dst[(y + dy) * fmt.width + x + dx] =
                        ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
                    u += -43 * r - 85 * g + 128 * b;
                    v += 128 * r - 107 * g - 21 * b;
                }
            }
            let i = fmt.width * fmt.height + y / 2 * fmt.width + x;
            dst[i] = (128 + (u >> 10)).clamp(0, 255) as u8;
            dst[i + 1] = (128 + (v >> 10)).clamp(0, 255) as u8;
        }
    }
}

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
pub struct Pipeline {
    jobs: Sender<(Vec<u32>, Option<ID3D11Texture2D>)>,
    pub direct: Arc<std::sync::atomic::AtomicBool>,
    completed: Receiver<Vec<u32>>,
    packets: Receiver<io::Result<Packet>>,
    free: Vec<Vec<u32>>,
    pub hardware: Arc<std::sync::atomic::AtomicBool>,
    initialized: Arc<std::sync::atomic::AtomicBool>,
}
impl Pipeline {
    pub fn new(fps: u32) -> io::Result<Self> {
        Self::start(fps, true)
    }
    fn start(fps: u32, allow_hw: bool) -> io::Result<Self> {
        Self::with_device(fps, allow_hw, None)
    }
    pub fn with_device(fps: u32, allow_hw: bool, device: Option<ID3D11Device>) -> io::Result<Self> {
        let fmt = SESSION.get();
        let direct = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let surface = direct.clone();
        let (jobs, input) = channel::<(Vec<u32>, Option<ID3D11Texture2D>)>();
        let (done, completed) = channel();
        let (output, packets) = channel();
        let hardware = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state = hardware.clone();
        let initialized = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let online = initialized.clone();
        thread::Builder::new().name("H264".into()).spawn(move || {
            background_priority();
            let run = || -> Result<()> {
                unsafe {
                    let _runtime = Runtime::new()?;
                    let mut encoder = Encoder::new(fmt, fps, allow_hw, device.as_ref())?;
                    surface.store(encoder.manager.is_some(), Release);
                    state.store(encoder.hardware, Release);
                    online.store(true, Release);
                    let mut out = vec![];
                    let mut pending = 0usize;
                    loop {
                        let buf = if pending == 0 {
                            match input.recv() {
                                Ok(b) => Some(b),
                                Err(_) => break,
                            }
                        } else {
                            match input.recv_timeout(Duration::from_millis(4)) {
                                Ok(b) => Some(b),
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                                Err(_) => break,
                            }
                        };
                        if let Some((buf, tex)) = buf {
                            pending += 1;
                            if let Err(e) = encoder.feed(&buf, tex.as_ref(), &mut out) {
                                if !encoder.hardware || tex.is_some() {
                                    return Err(e);
                                }
                                if encoder.seq > 0 {
                                    return Err(e);
                                }
                                drop(encoder);
                                encoder = Encoder::new(fmt, fps, false, None)?;
                                state.store(false, Release);
                                encoder.feed(&buf, tex.as_ref(), &mut out)?;
                            }
                            if done.send(buf).is_err() {
                                break;
                            }
                        } else {
                            encoder.pump(&mut out)?;
                        }
                        pending = pending.saturating_sub(out.len());
                        for packet in out.drain(..) {
                            if output.send(Ok(packet)).is_err() {
                                return Ok(());
                            }
                        }
                    }
                    Ok(())
                }
            };
            if let Err(e) = run() {
                let _ = output.send(Err(io::Error::other(format!("H264: {e}"))));
            }
        })?;
        Ok(Self {
            jobs,
            direct,
            completed,
            packets,
            free: vec![vec![], vec![]],
            initialized,
            hardware,
        })
    }
    pub fn ready(&mut self) -> bool {
        if !self.initialized.load(Acquire) {
            return false;
        }
        self.free.extend(self.completed.try_iter());
        !self.free.is_empty()
    }
    pub fn texture(&mut self, t: ID3D11Texture2D) -> io::Result<()> {
        let v = self
            .free
            .pop()
            .ok_or_else(|| io::Error::other("Encoder busy"))?;
        self.jobs
            .send((v, Some(t)))
            .map_err(|_| io::Error::other("Encoder stopped"))
    }
    pub fn swap_frame(&mut self, buf: &mut Vec<u32>) -> io::Result<()> {
        let spare = self
            .free
            .pop()
            .ok_or_else(|| io::Error::other("Encoder busy"))?;
        self.jobs
            .send((std::mem::replace(buf, spare), None))
            .map_err(|_| io::Error::other("Encoder stopped"))
    }
    pub fn submit(&mut self, pixels: &[u32]) -> io::Result<()> {
        let mut buf = self
            .free
            .pop()
            .ok_or_else(|| io::Error::other("Encoder busy"))?;
        buf.clear();
        buf.extend_from_slice(pixels);
        self.jobs
            .send((buf, None))
            .map_err(|_| io::Error::other("Encoder stopped"))
    }
    pub fn poll(&self) -> io::Result<Option<Packet>> {
        match self.packets.try_recv() {
            Ok(r) => r.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(e) => Err(io::Error::other(e)),
        }
    }
}
pub fn demo(audio: bool, fps: u32) -> io::Result<Clip> {
    let _timer = Timer(unsafe { timeBeginPeriod(1) == 0 });
    let mut warm = Instant::now();
    let mut pipe = Pipeline::new(fps)?;
    let mut ring = Replay::new(2, fps);
    let fmt = SESSION.get();
    ring.format = fmt;
    let mut pixels = vec![0x80808080u32; fmt.words()];
    let start = Instant::now();
    let (mut sent, mut got) = (0, 0);
    while got < fps * 4 + 5 {
        if start.elapsed() > Duration::from_secs(35) {
            return Err(io::Error::other("Native encoder stalled"));
        }
        if pipe.ready() && sent < got + 48 {
            for row in pixels[..fmt.width * fmt.height / 4].chunks_exact_mut(fmt.width / 4) {
                let mid = (sent as usize * 3) % (fmt.width / 4);
                row[..mid].fill(0xebebebeb);
                row[mid..].fill(0x10101010);
            }
            pipe.submit(&pixels)?;
            sent += 1;
        }
        if let Some(p) = pipe.poll()? {
            if got == 5 {
                warm = Instant::now();
            }
            if got == 0 {
                println!(
                    "hardware={} first={:?}",
                    pipe.hardware.load(Acquire),
                    &p[..p.len().min(24)]
                );
            }
            let pcm: Vec<u8> = if audio {
                (got * 48000 / fps..(got + 1) * 48000 / fps)
                    .flat_map(|i| {
                        let [a, b] = (((i % 100) as i16 - 50) * 100).to_le_bytes();
                        [a, b, a, b]
                    })
                    .collect()
            } else {
                vec![]
            };
            ring.push(p, pcm.into());
            got += 1;
        } else {
            thread::sleep(Duration::from_millis(1))
        }
    }
    println!(
        "{} frames {:?}, hw={}",
        got,
        start.elapsed(),
        pipe.hardware.load(Acquire)
    );
    println!(
        "steady {:.1} fps",
        (got - 5) as f64 / warm.elapsed().as_secs_f64()
    );
    Ok(ring.snapshot())
}
#[test]
fn native_export() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("clipper-native-{}.mp4", std::process::id()));
    let clip = demo(true, 60)?;
    assert!(clip.duration() >= 2.);
    mp4::export(&clip, &dir)?;
    assert!(fs::metadata(&dir)?.len() > 1024);
    fs::remove_file(dir)
}

#[test]
fn software_path() -> io::Result<()> {
    let mut pipe = Pipeline::start(30, false)?;
    let start = Instant::now();
    let mut sent = 0;
    let bgra = vec![0xff884466; W * H];
    loop {
        if pipe.ready() && sent < 32 {
            pipe.submit(&bgra)?;
            sent += 1;
        }
        if let Some(p) = pipe.poll()? {
            assert!(idr(&p));
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(io::Error::other("Software encoder timed out"));
        }
        thread::sleep(Duration::from_millis(3));
    }
}

#![windows_subsystem = "windows"]
mod mixer;
mod mp4;
mod native;
mod panel;
mod render;
mod tray;
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(ms: u32) -> u32;
    fn timeEndPeriod(ms: u32) -> u32;
}
struct Timer(bool);
impl Drop for Timer {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}
use avidclipper::*;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use std::{
    collections::VecDeque,
    fs, io,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::*,
    Media::Audio::*,
    System::Com::*,
    UI::WindowsAndMessaging::{GetClientRect, IsIconic},
};
include!("platform.rs");
#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}
// Only the capture thread changes this snapshot, between sessions.
// Workers and queued exports receive their own immutable copy.
thread_local! {static SESSION:std::cell::Cell<Format>=const{std::cell::Cell::new(Format::FULL)};}
struct Surface {
    format: Format,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    data: *mut u32,
}
impl Surface {
    unsafe fn new() -> windows::core::Result<Self> {
        let format = SESSION.get();
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: 40,
            biWidth: format.width as _,
            biHeight: format.height as _,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut ptr = std::ptr::null_mut();
        let bmp = CreateDIBSection(HDC(0), &info, DIB_RGB_COLORS, &mut ptr, None, 0)?;
        let dc = CreateCompatibleDC(HDC(0));
        let old = SelectObject(dc, bmp);
        let surface = Self {
            format,
            dc,
            bmp,
            old,
            data: ptr.cast(),
        };
        if old.0 == 0 || ptr.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        Ok(surface)
    }
    unsafe fn grab(&self, h: HWND) -> Option<&[u32]> {
        let format = self.format;
        let mut r = RECT::default();
        GetClientRect(h, &mut r).ok()?;
        if r.right <= 0 || r.bottom <= 0 {
            return None;
        }
        let src = GetDC(h);
        if src.0 == 0 {
            return None;
        }
        let ok = if r.right == format.width as i32 && r.bottom == format.height as i32 {
            BitBlt(self.dc, 0, 0, r.right, r.bottom, src, 0, 0, SRCCOPY).is_ok()
        } else {
            SetStretchBltMode(self.dc, HALFTONE);
            let _ = SetBrushOrgEx(self.dc, 0, 0, None);
            StretchBlt(
                self.dc,
                0,
                0,
                format.width as _,
                format.height as _,
                src,
                0,
                0,
                r.right,
                r.bottom,
                SRCCOPY,
            )
            .as_bool()
        };
        ReleaseDC(h, src);
        if !ok || !GdiFlush().as_bool() {
            return None;
        }
        Some(std::slice::from_raw_parts(
            self.data,
            format.width * format.height,
        ))
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp);
            let _ = DeleteDC(self.dc);
        }
    }
}
struct Sound {
    _client: IAudioClient,
    cap: IAudioCaptureClient,
    q: VecDeque<u8>,
}
impl Sound {
    unsafe fn start() -> windows::core::Result<Self> {
        Self::endpoint(false)
    }
    unsafe fn endpoint(mic: bool) -> windows::core::Result<Self> {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoint =
            devices.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)?;
        let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
        Self::from_client(client, mic)
    }
    unsafe fn from_client(client: IAudioClient, mic: bool) -> windows::core::Result<Self> {
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            (if mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK })
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            2000000,
            0,
            &fmt,
            None,
        )?;
        let cap = client.GetService()?;
        client.Start()?;
        Ok(Self {
            _client: client,
            cap,
            q: VecDeque::new(),
        })
    }
    unsafe fn read(&mut self, len: usize) -> windows::core::Result<Arc<[u8]>> {
        while self.cap.GetNextPacketSize()? > 0 {
            let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
            self.cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
            if n == 0 {
                break;
            }
            let bytes = n as usize * 4;
            if flags & 2 != 0 || p.is_null() {
                self.q.resize(self.q.len() + bytes, 0)
            } else {
                self.q.extend(std::slice::from_raw_parts(p, bytes))
            }
            self.cap.ReleaseBuffer(n)?;
        }
        if self.q.len() > len + 19200 {
            self.q.drain(..self.q.len() - len);
        }
        let mut block: Vec<_> = self.q.drain(..len.min(self.q.len())).collect();
        block.resize(len, 0);
        Ok(block.into())
    }
}
fn background_priority() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    unsafe {
        SetThreadPriority(GetCurrentThread(), -1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let settings = std::env::args().nth(1).as_deref() == Some("--settings");
    if !settings {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
        }
    }
    if std::env::args().any(|s| s == "--test") {
        mp4::export(&native::demo(true, 60)?, std::path::Path::new("demo90.mp4"))?;
        return Ok(());
    }
    std::env::set_current_dir(std::env::current_exe()?.parent().unwrap())?;
    let cfg = fs::read_to_string("settings.txt").unwrap_or_default();
    let mut lines = cfg.trim_start_matches('\u{feff}').lines().map(str::trim);
    let seconds = lines
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30u32)
        .clamp(2, 300);
    let key = lines.next().unwrap_or("Alt+X");
    let vk = keycode(key).ok_or("Invalid hotkey")?;
    let fps = match lines.next() {
        Some("30") => 30,
        Some("45") => 45,
        _ => 60,
    };
    let games: Vec<_> = (include_str!("../games.txt").to_owned()
        + "\n"
        + &fs::read_to_string("games.txt").unwrap_or_default())
        .lines()
        .map(|s| s.trim().trim_end_matches(".exe").to_owned())
        .collect();

    let root = match lines
        .next()
        .filter(|p| std::path::Path::new(p).is_absolute())
    {
        Some(p) => PathBuf::from(p),
        None => videos()?,
    };
    if let Err(e) = fs::create_dir_all(root.join("Minecraft")) {
        tray::error(&format!("Проверьте папку клипов в настройках: {e}"))
    }
    tray::set_root(root);
    tray::MONITOR_WGC.store(lines.next() == Some("WGC"), Release);
    *mixer::LEVELS.lock().unwrap() = mixer::parse(lines.next().unwrap_or_default());
    tray::QUALITY.store(tray::parse_rate(lines.next()), Release);
    tray::load_height(lines.next());
    tray::status(format!("Ожидание игры • {key}"));
    if settings {
        tray::configure(seconds, fps, key);
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        return panel::show().map_err(Into::into);
    }
    let _ = shutter_audio();
    let _ = tray::CAPTURE.set(thread::current());
    tray::configure(seconds, fps, key);
    let ui = thread::Builder::new()
        .name("avidclipper Tray".into())
        .spawn(move || {
            if let Err(e) = unsafe { tray::run(vk) } {
                tray::QUIT.store(true, Release);
                tray::error(&e.to_string());
            }
        })?;
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    background_priority();
    let mut surface = unsafe { Surface::new()? };

    let mut worker = Writer::start()?;
    let mut last: Option<(String, Replay, bool, u32)> = None;
    let mut allow_direct = true;
    let mut manual = (0, String::new());
    while !tray::QUIT.load(Acquire) {
        let fg = unsafe { GetForegroundWindow() };
        let selected =
            if fg != 0 && fg == manual.0 && game_folder(fg, &process_name(fg)) == manual.1 {
                Some((fg, game_folder(fg, &process_name(fg))))
            } else {
                pick(&games)
            };
        if tray::SAVE.swap(false, AcqRel) {
            if let Some((name, ring, _, _)) = last.as_ref() {
                save(&mut worker, &tray::root(), name, ring.snapshot())
            } else {
                tray::status("Пока нет кадров • запустите игру");
            }
        }
        let Some((h, name)) = selected.filter(|(h, _)| unsafe { !IsIconic(HWND(*h)).as_bool() })
        else {
            thread::park_timeout(Duration::from_millis(80));
            continue;
        };
        manual = (h, name.clone());
        let (seconds, fps, key) = tray::config();
        let quality = tray::QUALITY.load(Acquire);
        let format = Format::new(tray::HEIGHT.load(Acquire), quality);
        SESSION.set(format);
        if surface.format != format {
            surface = unsafe { Surface::new()? };
        }

        let _timer = Timer(unsafe { timeBeginPeriod(1) == 0 });
        let mut measured = Instant::now();
        let mut fresh = 0;
        let full = unsafe { gpu::fullscreen(HWND(h)) };
        let prefer_wgc = tray::MONITOR_WGC.load(Acquire);
        let window = || unsafe {
            if prefer_wgc {
                gpu::Capture::new(HWND(h)).ok().map(gpu::Source::Window)
            } else {
                gpu::Desktop::client(HWND(h)).ok().map(gpu::Source::Screen)
            }
        };
        let mut gpu = match full {
            Some(m) => unsafe { focus::open(HWND(h), m, prefer_wgc) },
            None => window(),
        };
        let device = if allow_direct {
            gpu.as_mut().map(gpu::Source::device)
        } else {
            None
        };
        let mut frames = native::Pipeline::with_device(fps, true, device)?;
        let mut direct_failed = false;
        let mut watch = focus::Watch::new();

        let mut retry = Instant::now();
        let levels = *mixer::LEVELS.lock().unwrap();

        let audio = levels[3] > 0 || (levels[4] > 0 && levels[..3].iter().any(|&n| n > 0));
        let sound = if audio {
            Some(mixer::AudioWorker::start(h, levels)?)
        } else {
            None
        };
        let mut ring = if last.as_ref().is_some_and(|(n, r, a, q)| {
            r.format == format
                && *q == quality
                && *n == name
                && *a == audio
                && r.matches(seconds, fps)
        }) {
            last.take().unwrap().1
        } else {
            {
                let mut r = Replay::new(seconds, fps);
                r.format = format;
                r
            }
        };
        let mut tick = 0u64;
        let mut start = Instant::now();
        let mut timeline = render::Timeline::default();
        let mut save_requested = false;
        let mut newest = Instant::now();
        let mut warming = true;
        tray::status(format!("Захват • {name}"));
        while !tray::QUIT.load(Acquire)
            && unsafe { GetForegroundWindow() == h && !IsIconic(HWND(h)).as_bool() }
        {
            if levels != *mixer::LEVELS.lock().unwrap()
                || prefer_wgc != tray::MONITOR_WGC.load(Acquire)
                || format.height != tray::HEIGHT.load(Acquire)
                || quality != tray::QUALITY.load(Acquire)
                || !tray::same_rate(seconds, fps)
                || unsafe { gpu::fullscreen(HWND(h)) } != full
            {
                break;
            }
            let mut submitted = false;
            if frames.ready() {
                if warming {
                    newest = Instant::now();
                    warming = false;
                    watch = focus::Watch::new();
                }
                let direct = frames.direct.load(Acquire);
                let mut failed = false;
                if let Some(g) = gpu.as_mut() {
                    // Check two changing frames before switching to sparse GPU probes.
                    g.enable(direct && (full.is_none() || watch.valid));
                    match unsafe { g.grab() } {
                        Ok(Some(v)) => {
                            if unsafe {
                                GetForegroundWindow() != h || gpu::fullscreen(HWND(h)) != full
                            } {
                                break;
                            }
                            if full.is_some() {
                                watch.observe(v);
                            }
                            if !direct && (full.is_none() || watch.valid) {
                                frames.swap_frame(v)?;
                                submitted = true;
                            }
                            newest = Instant::now();
                        }
                        Ok(None) => {
                            failed = full.is_none() && newest.elapsed() > Duration::from_secs(2)
                        }
                        Err(_) => failed = true,
                    }
                    if direct {
                        if g.incompatible() {
                            direct_failed = true;
                            break;
                        }
                        if let Some(tex) = g.take() {
                            if unsafe {
                                GetForegroundWindow() != h || gpu::fullscreen(HWND(h)) != full
                            } {
                                break;
                            }
                            newest = Instant::now();
                            failed = false;
                            if full.is_none() || watch.valid {
                                if frames.texture(tex).is_err() {
                                    direct_failed = true;
                                    break;
                                }
                                submitted = true;
                            }
                        } else if newest.elapsed() > Duration::from_secs(3)
                            && tick == 0
                            && full.is_none()
                        {
                            direct_failed = true;
                            break;
                        }
                    }
                    if full.is_some() {
                        let moving = [87, 65, 83, 68].into_iter().any(pressed);
                        failed |= watch.stalled(Instant::now(), moving);
                    }
                }
                if failed {
                    if direct && full.is_none() {
                        // Each source owns a different D3D11 device. Never pass its surfaces to the old encoder.
                        frames = native::Pipeline::new(fps)?;
                        timeline = render::Timeline::default();
                        warming = true;
                    }
                    gpu = None;
                    retry = Instant::now() + Duration::from_millis(100);
                    watch = focus::Watch::new();
                    tray::status("Нет движения кадра • меняю источник");
                }
                if let Some(m) = full {
                    if gpu.is_none() && Instant::now() >= retry {
                        gpu = unsafe { focus::open(HWND(h), m, prefer_wgc) };
                        retry = Instant::now() + Duration::from_millis(450);
                        watch = focus::Watch::new();
                        if let Some(g) = &mut gpu {
                            if allow_direct {
                                frames =
                                    native::Pipeline::with_device(fps, true, Some(g.device()))?;
                                timeline = render::Timeline::default();
                                warming = true;
                            }
                            tray::status(format!("Проверяю {}", g.name()));
                        } else {
                            tray::status("Полный экран недоступен • повтор");
                        }
                    }
                } else if gpu.is_none() {
                    if let Some(p) = unsafe { surface.grab(HWND(h)) } {
                        frames.submit(p)?;
                        submitted = true;
                    } else {
                        tray::status("Ошибка захвата окна");
                        thread::sleep(Duration::from_millis(500));
                        break;
                    }
                }
            }
            if tick == 0 && !submitted && tray::SAVE.swap(false, AcqRel) {
                save_requested = true;
                tray::status("Ожидаю движение игры для клипа");
            }
            if tick == 0 && !submitted {
                if let Err(e) = frames.poll() {
                    if frames.direct.load(Acquire) {
                        direct_failed = true;
                        break;
                    }
                    return Err(e.into());
                }
                thread::sleep(Duration::from_millis(6));
                continue;
            }
            if tick == 0 {
                start = Instant::now();
                newest = start;
                measured = start;
                last = None;
                tray::status(format!(
                    "Запись • {name} • {key} • {} {}",
                    gpu.as_ref().map_or("GDI", gpu::Source::name),
                    if audio { "" } else { "без звука" }
                ));
            }

            if measured.elapsed() >= Duration::from_secs(1) {
                let rate = (fresh as f64 / measured.elapsed().as_secs_f64()).round() as u32;
                tray::measurement(
                    &name,
                    rate,
                    fps,
                    gpu.as_ref().map_or("GDI", gpu::Source::name),
                    frames.hardware.load(Acquire),
                    frames.direct.load(Acquire),
                );
                fresh = 0;
                measured = Instant::now();
            }
            let target = tick.max((start.elapsed().as_secs_f64() * fps as f64) as u64);
            if target > tick + fps as u64 {
                break;
            }
            while tick <= target {
                let len =
                    (((tick + 1) * 48000 / fps as u64 - tick * 48000 / fps as u64) * 4) as usize;
                let fresh_frame = submitted && tick == target;
                if let Some(sound) = &sound {
                    timeline.audio(fresh_frame, sound.request(len), len);
                } else {
                    timeline.tick(fresh_frame, Arc::from([]));
                }
                tick += 1;
            }
            match timeline.present(&mut ring, || frames.poll()) {
                Ok(n) => fresh += n,
                Err(_) if frames.direct.load(Acquire) => {
                    direct_failed = true;
                    break;
                }
                Err(e) => return Err(e.into()),
            }
            if timeline.waiting() > fps as usize * 5 {
                direct_failed = frames.direct.load(Acquire);
                tray::status("Перезапуск кодировщика");
                break;
            }
            save_requested |= tray::SAVE.swap(false, AcqRel);
            if save_requested && !ring.is_empty() {
                save_requested = false;
                save(&mut worker, &tray::root(), &name, ring.snapshot());
            }
            let due = Duration::from_secs_f64(tick as f64 / fps as f64);
            while let Some(left) = due.checked_sub(start.elapsed()) {
                thread::park_timeout(left);
                if tray::SAVE.swap(false, AcqRel) {
                    if ring.is_empty() {
                        save_requested = true;
                    } else {
                        save(&mut worker, &tray::root(), &name, ring.snapshot());
                    }
                }
            }
        }
        // Allow frames already submitted before Alt+Tab to finish without grabbing the desktop.
        let deadline = Instant::now() + Duration::from_millis(100);
        if direct_failed {
            allow_direct = false;
            tray::status("Переключаю буфер захвата");
        }
        while !direct_failed && timeline.waiting() > 0 && Instant::now() < deadline {
            if timeline.present(&mut ring, || frames.poll())? == 0 {
                thread::sleep(Duration::from_millis(2));
            }
        }
        if save_requested {
            tray::SAVE.store(true, Release);
        }
        if !ring.is_empty() {
            last = Some((name, ring, audio, quality));
            tray::status("Пауза • последний клип доступен");
        }
    }
    drop(worker);
    let _ = ui.join();
    Ok(())
}
fn shutter_audio() -> &'static [u8] {
    #[link(name = "crypt32")]
    extern "system" {
        fn CryptStringToBinaryA(
            src: *const u8,
            len: u32,
            flags: u32,
            dst: *mut u8,
            size: *mut u32,
            skip: *mut u32,
            actual: *mut u32,
        ) -> i32;
    }
    static AUDIO: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    AUDIO.get_or_init(|| {
        let src = include_bytes!("shutter.b64");
        let mut wav = vec![0; src.len() / 4 * 3];
        let mut len = wav.len() as u32;
        let ok = unsafe {
            CryptStringToBinaryA(
                src.as_ptr(),
                src.len() as u32,
                1,
                wav.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return vec![];
        }
        wav.truncate(len as usize);
        wav
    })
}
#[test]
fn embedded_shutter() {
    let bytes = shutter_audio();
    assert_eq!(bytes.len(), 123726);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
}
fn shutter() {
    let wav = shutter_audio();
    if wav.is_empty() {
        return;
    }
    unsafe {
        let _ = PlaySoundW(
            windows::core::PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}
struct Writer {
    tx: Option<std::sync::mpsc::SyncSender<(PathBuf, u128, Clip)>>,
    handle: Option<thread::JoinHandle<()>>,
    last: u128,
}
impl Writer {
    fn start() -> io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(PathBuf, u128, Clip)>(4);
        let handle = thread::Builder::new()
            .name("avidclipper MP4".into())
            .spawn(move || {
                background_priority();
                for (dir, timestamp, clip) in rx {
                    let export = || -> io::Result<()> {
                        fs::create_dir_all(&dir)?;
                        let path = dir.join(format!("Clip-{timestamp}.mp4"));
                        mp4::export(&clip, &path)?;
                        tray::status(format!(
                            "Сохранено {:.1} с • {}",
                            clip.duration(),
                            dir.display()
                        ));
                        Ok(())
                    };
                    let result = export();

                    if let Err(e) = result {
                        tray::status("Ошибка сохранения");
                        tray::error(&format!(
                            "Не удалось сохранить клип в {}\n{e}",
                            dir.display()
                        ));
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
            last: 0,
        })
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
fn save(worker: &mut Writer, root: &std::path::Path, name: &str, clip: Clip) {
    if clip.frames.is_empty() {
        return;
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .max(worker.last + 1);
    worker.last = timestamp;
    match worker
        .tx
        .as_ref()
        .unwrap()
        .try_send((root.join(name), timestamp, clip))
    {
        Ok(()) => {
            shutter();
            tray::status("Сохранение…");
        }
        Err(std::sync::mpsc::TrySendError::Full(_)) => tray::status("Очередь клипов заполнена"),
        Err(_) => tray::status("Ошибка потока сохранения"),
    }
}
fn main() {
    if let Err(e) = run() {
        if std::env::args().any(|s| s == "--test") {
            eprintln!("{e}");
            std::process::exit(1)
        }
        tray::error(&e.to_string())
    }
}
#[test]
fn surface_allocates() {
    unsafe {
        let _s = Surface::new().unwrap();
    }
}
#[test]
fn audio_device_init() {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let _s = Sound::start().unwrap();
    }
}
mod focus;
mod gpu;

#[test]
fn window_capture_smoke() {
    use windows::{core::w, Win32::UI::WindowsAndMessaging::*};
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let h = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("avidclipper test"),
            WS_POPUP | WS_VISIBLE,
            10,
            10,
            320,
            180,
            None,
            None,
            None,
            None,
        );
        assert_ne!(h.0, 0);
        let s = Surface::new().unwrap();
        assert!(s.grab(h).is_some());
        if let Ok(mut gpu) = gpu::Capture::new(h) {
            for _ in 0..60 {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                if gpu.grab().unwrap().is_some() {
                    println!("GPU frame OK");
                    DestroyWindow(h).unwrap();
                    return;
                }
                thread::sleep(Duration::from_millis(16));
            }
            println!("GPU timeout, GDI only");
        } else {
            println!("GPU unavailable, GDI only")
        }
        DestroyWindow(h).unwrap();
    }
}
#[test]
fn paused_export() {
    let dir = std::env::temp_dir().join(format!("clipper-test-{}", std::process::id()));
    let clip = native::demo(false, 30).unwrap();
    let name = "Minecraft";
    let mut worker = Writer::start().unwrap();
    let _ = shutter_audio();
    let t = Instant::now();
    save(&mut worker, &dir, name, clip.clone());
    println!("First save dispatch {:?}", t.elapsed());
    thread::sleep(Duration::from_millis(10));
    save(&mut worker, &dir, name, clip.clone());
    drop(worker);
    let files: Vec<_> = fs::read_dir(dir.join(name)).unwrap().collect();
    assert_eq!(files.len(), 2);
    for file in files {
        let path = file.unwrap().path();
        assert!(fs::read(&path).unwrap().get(4..8) == Some(b"ftyp"));
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir.join(name)).unwrap();
    fs::remove_dir(dir).unwrap();
}
#[test]
fn tray_lifecycle() {
    let ui = thread::spawn(|| unsafe { tray::run(88) });
    thread::sleep(Duration::from_millis(800));
    let h = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            windows::core::w!("avidclipperTray"),
            None,
        )
    };
    tray::QUIT.store(true, Release);
    ui.join().unwrap().unwrap();
    assert_ne!(h.0, 0);
}

#[test]
#[ignore = "exports synthetic MP4 samples"]
fn resolution_exports() {
    for h in Format::HEIGHTS {
        let f = Format::new(h, 0);
        SESSION.set(f);
        let clip = native::demo(false, 30).unwrap();
        SESSION.set(Format::FULL);
        assert_eq!(clip.format, f);
        mp4::export(
            &clip,
            &std::env::temp_dir().join(format!("avidclipper-{}-{h}.mp4", std::process::id())),
        )
        .unwrap();
    }
}

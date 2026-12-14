use super::*;
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        atomic::{AtomicBool, AtomicU32},
        Mutex,
    },
};
use windows::{
    core::{IUnknown, IUnknown_Vtbl, Interface, Result, GUID, HRESULT, PROPVARIANT},
    Win32::System::Diagnostics::ToolHelp::*,
};
pub type Levels = [u8; 5];
// Game, Discord, other playback, microphone, playback master.
pub const DEFAULT: Levels = [100, 100, 100, 0, 100];
pub static LEVELS: Mutex<Levels> = Mutex::new(DEFAULT);
pub fn parse(line: &str) -> Levels {
    let mut v = DEFAULT;
    let parts: Vec<_> = line.split_whitespace().collect();
    if parts.len() != 5 {
        return DEFAULT;
    }
    for (x, s) in v.iter_mut().zip(parts) {
        *x = s.parse::<u8>().ok().filter(|&n| n <= 150).unwrap_or(*x);
    }
    v
}
fn gains(v: Levels) -> [i32; 4] {
    [
        v[0] as i32 * v[4] as i32,
        v[1] as i32 * v[4] as i32,
        v[2] as i32 * v[4] as i32,
        v[3] as i32 * 100,
    ]
}
fn accumulate(dst: &mut [i32], pcm: &[u8], gain: i32) {
    for (x, b) in dst.iter_mut().zip(pcm.chunks_exact(2)) {
        *x += i32::from(i16::from_le_bytes([b[0], b[1]])) * gain / 10000;
    }
}
fn finish(samples: Vec<i32>) -> Packet {
    samples
        .into_iter()
        .flat_map(|v| (v.clamp(-32768, 32767) as i16).to_le_bytes())
        .collect::<Vec<_>>()
        .into()
}

// Completion can arrive on any COM thread. Only the atomic flag crosses apartments.
#[repr(C)]
struct Callback {
    vt: *const IActivateAudioInterfaceCompletionHandler_Vtbl,
    refs: AtomicU32,
    done: Arc<AtomicBool>,
}
unsafe extern "system" fn add(p: *mut c_void) -> u32 {
    (*(p as *mut Callback)).refs.fetch_add(1, AcqRel) + 1
}
unsafe extern "system" fn release(p: *mut c_void) -> u32 {
    let n = (*(p as *mut Callback)).refs.fetch_sub(1, AcqRel) - 1;
    if n == 0 {
        drop(Box::from_raw(p as *mut Callback));
    }
    n
}
unsafe extern "system" fn query(p: *mut c_void, id: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if *id == IUnknown::IID
        || *id == IActivateAudioInterfaceCompletionHandler::IID
        || *id == GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90)
    {
        add(p);
        *out = p;
        HRESULT(0)
    } else {
        *out = std::ptr::null_mut();
        HRESULT(0x80004002u32 as i32)
    }
}
unsafe extern "system" fn complete(p: *mut c_void, _: *mut c_void) -> HRESULT {
    (*(p as *mut Callback)).done.store(true, Release);
    HRESULT(0)
}
static VT: IActivateAudioInterfaceCompletionHandler_Vtbl =
    IActivateAudioInterfaceCompletionHandler_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: query,
            AddRef: add,
            Release: release,
        },
        ActivateCompleted: complete,
    };
#[repr(C)]
struct Blob {
    tag: u16,
    reserved: [u16; 3],
    size: u32,
    data: *const AUDIOCLIENT_ACTIVATION_PARAMS,
}
struct Pending {
    op: IActivateAudioInterfaceAsyncOperation,
    done: Arc<AtomicBool>,
    start: Instant,
}
impl Pending {
    unsafe fn new(pid: u32) -> Result<Self> {
        let done = Arc::new(AtomicBool::new(false));
        let handler = IActivateAudioInterfaceCompletionHandler::from_raw(
            Box::into_raw(Box::new(Callback {
                vt: &VT,
                refs: AtomicU32::new(1),
                done: done.clone(),
            }))
            .cast(),
        );
        let params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let blob = Blob {
            tag: 65,
            reserved: [0; 3],
            size: std::mem::size_of_val(&params) as _,
            data: &params,
        };
        const _: () = assert!(std::mem::size_of::<Blob>() == std::mem::size_of::<PROPVARIANT>());
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&blob as *const Blob).cast()),
            &handler,
        )?;
        Ok(Self {
            op,
            done,
            start: Instant::now(),
        })
    }
    unsafe fn open(self) -> Result<Sound> {
        let (mut hr, mut object) = (HRESULT(0), None);
        self.op.GetActivateResult(&mut hr, &mut object)?;
        hr.ok()?;
        Sound::from_client(
            object.ok_or(windows::Win32::Foundation::E_FAIL)?.cast()?,
            false,
        )
    }
}
type Tree = HashMap<u32, (u32, String)>;
unsafe fn processes() -> Result<Tree> {
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as _,
        ..Default::default()
    };
    let mut map = Tree::new();
    let mut ok = Process32FirstW(snap, &mut e);
    while ok.is_ok() {
        let n = e
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(e.szExeFile.len());
        map.insert(
            e.th32ProcessID,
            (
                e.th32ParentProcessID,
                String::from_utf16_lossy(&e.szExeFile[..n]).to_ascii_lowercase(),
            ),
        );
        ok = Process32NextW(snap, &mut e);
    }
    let _ = windows::Win32::Foundation::CloseHandle(snap);
    Ok(map)
}
fn roots(tree: &Tree, game: u32, active: HashSet<u32>) -> HashMap<u32, usize> {
    let mut list = HashMap::from([(game, 0)]);
    for (&pid, (_, exe)) in tree {
        if matches!(
            exe.as_str(),
            "discord.exe" | "discordptb.exe" | "discordcanary.exe" | "vesktop.exe"
        ) {
            list.insert(pid, 1);
        }
    }
    for pid in active {
        if pid != 0 && pid != std::process::id() {
            list.entry(pid).or_insert(2);
        }
    }
    // Never let an active launcher capture a muted game or Discord child.
    let protected: Vec<u32> = list
        .iter()
        .filter_map(|(&pid, &bus)| (bus != 2).then_some(pid))
        .collect();
    for pid in protected {
        let mut cur = pid;
        for _ in 0..48 {
            let Some(&(parent, _)) = tree.get(&cur) else {
                break;
            };
            if parent == 0 || parent == cur {
                break;
            }
            if list.get(&parent) == Some(&2) {
                list.remove(&parent);
            }
            cur = parent;
        }
    }
    let all = list.clone();
    list.retain(|&pid, _| {
        let mut cur = pid;
        for _ in 0..48 {
            let Some((parent, _)) = tree.get(&cur) else {
                break;
            };
            if *parent == 0 || *parent == cur {
                break;
            }
            if all.contains_key(parent) {
                return false;
            }
            cur = *parent;
        }
        true
    });
    list
}
unsafe fn discover(pid: u32) -> Result<HashMap<u32, usize>> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let endpoints = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
    let mut active = HashSet::new();
    for i in 0..endpoints.GetCount()? {
        let Ok(device) = endpoints.Item(i) else {
            continue;
        };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            continue;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            continue;
        };
        for j in 0..sessions.GetCount()? {
            if let Ok(s) = sessions.GetSession(j) {
                if s.GetState().ok() == Some(AudioSessionStateActive) {
                    if let Ok(id) = s
                        .cast::<IAudioSessionControl2>()
                        .and_then(|s| s.GetProcessId())
                    {
                        active.insert(id);
                    }
                }
            }
        }
    }
    Ok(roots(&processes()?, pid, active))
}
pub struct Mixer {
    pub levels: Levels,
    master: Option<Sound>,
    mic: Option<Sound>,
    routes: HashMap<u32, usize>,
    live: HashMap<u32, Sound>,
    pending: HashMap<u32, Pending>,
    updates: Option<std::sync::mpsc::Receiver<HashMap<u32, usize>>>,
    retry: Instant,
}
impl Mixer {
    pub unsafe fn start(h: isize, levels: Levels) -> Self {
        let g = gains(levels);
        let grouped = g[0] == g[1] && g[1] == g[2];
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        let master = if grouped && g[0] > 0 {
            Sound::start().ok()
        } else {
            None
        };
        let mic = if g[3] > 0 {
            Sound::endpoint(true).ok()
        } else {
            None
        };
        if g[3] > 0 && mic.is_none() {
            tray::status("Микрофон недоступен");
        }
        let updates = if !grouped {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _ = thread::Builder::new()
                .name("avidclipper Audio Sessions".into())
                .spawn(move || {
                    background_priority();
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                        return;
                    }
                    loop {
                        let routes = discover(pid).unwrap_or_else(|_| HashMap::from([(pid, 0)]));
                        if tx.send(routes).is_err() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(900));
                    }
                    CoUninitialize();
                });
            Some(rx)
        } else {
            None
        };
        Self {
            levels,
            master,
            mic,
            routes: HashMap::new(),
            live: HashMap::new(),
            pending: HashMap::new(),
            updates,
            retry: Instant::now(),
        }
    }
    pub unsafe fn read(&mut self, len: usize) -> Packet {
        let g = gains(self.levels);
        if g[0] == 10000 && g[3] == 0 && self.updates.is_none() {
            if let Some(s) = self.master.as_mut() {
                match s.read(len) {
                    Ok(b) => return b,
                    Err(_) => self.master = None,
                }
            }
        }
        let mut sums = vec![0; len / 2];
        if let Some(rx) = &self.updates {
            if let Ok(mut routes) = rx.try_recv() {
                routes.retain(|_, i| g[*i] > 0);
                self.live.retain(|k, _| routes.contains_key(k));
                self.pending.retain(|k, _| routes.contains_key(k));
                for &pid in routes.keys() {
                    if !self.live.contains_key(&pid) && !self.pending.contains_key(&pid) {
                        if let Ok(p) = Pending::new(pid) {
                            self.pending.insert(pid, p);
                        }
                    }
                }
                self.routes = routes;
            }
            let done: Vec<_> = self
                .pending
                .iter()
                .filter_map(|(id, p)| {
                    (p.done.load(Acquire) || p.start.elapsed() > Duration::from_secs(3))
                        .then_some(*id)
                })
                .collect();
            for id in done {
                let p = self.pending.remove(&id).unwrap();
                if p.done.load(Acquire) {
                    if let Ok(s) = p.open() {
                        self.live.insert(id, s);
                    }
                }
            }
            self.live.retain(|id, s| match s.read(len) {
                Ok(b) => {
                    accumulate(&mut sums, &b, g[self.routes[id]]);
                    true
                }
                Err(_) => false,
            });
        }
        if self.retry.elapsed() > Duration::from_secs(3) {
            if g[3] > 0 && self.mic.is_none() {
                self.mic = Sound::endpoint(true).ok();
            }
            if self.updates.is_none() && g[0] > 0 && self.master.is_none() {
                self.master = Sound::start().ok();
            }
            self.retry = Instant::now();
        }
        for (stream, vol) in [(&mut self.master, g[0]), (&mut self.mic, g[3])] {
            if let Some(s) = stream {
                match s.read(len) {
                    Ok(b) => accumulate(&mut sums, &b, vol),
                    Err(_) => *stream = None,
                }
            }
        }
        finish(sums)
    }
}

#[test]
fn levels_and_routing() {
    let tree = HashMap::from([
        (1, (0, "javaw.exe".into())),
        (2, (0, "discord.exe".into())),
        (3, (2, "discord.exe".into())),
        (4, (0, "music.exe".into())),
    ]);
    assert_eq!(
        roots(&tree, 1, HashSet::from([1, 3, 4])),
        HashMap::from([(1, 0), (2, 1), (4, 2)])
    );
    assert_eq!(gains(parse("100 50 0 75 50")), [5000, 2500, 0, 7500]);
    let mut sums = [0, 0];
    for gain in [5000, 2500, 0, 7500] {
        accumulate(&mut sums, &[0x10, 0x27, 0xf0, 0xd8], gain);
    }
    assert_eq!(sums, [15000, -15000]);
    assert_eq!(&*finish(vec![45000, -45000]), &[255, 127, 0, 128]);
}
#[test]
#[ignore = "plays a synthetic tone and checks its process stream"]
fn process_loopback() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let p = Pending::new(std::process::id())?;
        while !p.done.load(Acquire) {
            assert!(p.start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(5));
        }
        let mut stream = p.open()?;
        thread::sleep(Duration::from_millis(120));
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoint = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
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
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            4000000,
            0,
            &fmt,
            None,
        )?;
        let render: IAudioRenderClient = client.GetService()?;
        let n = client.GetBufferSize()?.min(12000);
        let ptr = render.GetBuffer(n)?.cast::<i16>();
        for i in 0..n as usize {
            let v = ((i as f32 * 0.0576).sin() * 3000.) as i16;
            ptr.add(2 * i).write(v);
            ptr.add(2 * i + 1).write(v);
        }
        render.ReleaseBuffer(n, 0)?;
        client.Start()?;
        let mut peak = 0;
        for _ in 0..80 {
            thread::sleep(Duration::from_millis(10));
            let data = stream.read(1920)?;
            peak = peak.max(
                data.chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
                    .max()
                    .unwrap(),
            );
        }
        println!("process peak {peak}");
        client.Stop()?;
        assert!(peak > 100);
        Ok(())
    }
}

use std::sync::mpsc::{self, Receiver, SyncSender};
type Request = (usize, Instant, SyncSender<Packet>);
pub struct AudioWorker {
    jobs: Option<SyncSender<Request>>,
    handle: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}
impl AudioWorker {
    pub fn start(h: isize, levels: Levels) -> io::Result<Self> {
        Self::spawn(move |rx, stop| unsafe {
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                tray::status("Не удалось запустить аудио");
                return;
            }
            {
                let mut mixer = Mixer::start(h, levels);
                Self::serve(rx, stop, |len| mixer.read(len));
            }
            CoUninitialize();
        })
    }
    fn spawn(
        f: impl FnOnce(Receiver<Request>, Arc<AtomicBool>) + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::Builder::new()
            .name("avidclipper Audio".into())
            .spawn(move || f(rx, flag))?;
        Ok(Self {
            jobs: Some(tx),
            handle: Some(handle),
            stop,
        })
    }
    fn serve(rx: Receiver<Request>, stop: Arc<AtomicBool>, mut mix: impl FnMut(usize) -> Packet) {
        while let Ok((len, requested, reply)) = rx.recv() {
            if requested.elapsed() > Duration::from_millis(120) {
                continue;
            }
            if stop.load(Acquire) {
                break;
            }
            let _ = reply.try_send(mix(len));
        }
    }
    pub fn request(&self, len: usize) -> Receiver<Packet> {
        let (tx, rx) = mpsc::sync_channel(1);
        // On overload a disconnected reply becomes one silent block, never a late packet.
        let _ = self
            .jobs
            .as_ref()
            .unwrap()
            .try_send((len, Instant::now(), tx));
        rx
    }
}
impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.stop.store(true, Release);
        self.jobs.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
#[test]
fn delayed_mixer_does_not_block_video() {
    let (gate, wait) = mpsc::channel();
    let worker = AudioWorker::spawn(move |rx, stop| {
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        AudioWorker::serve(rx, stop, |len| vec![9; len].into());
    })
    .unwrap();
    let mut timeline = render::Timeline::default();
    let mut replay = Replay::new(2, 45);
    for i in 0..10 {
        timeline.audio(i == 0, worker.request(8), 8);
    }
    assert_eq!(
        timeline
            .present(&mut replay, || panic!("audio pending"))
            .unwrap(),
        0
    );
    gate.send(()).unwrap();
    let start = Instant::now();
    while timeline.waiting() > 0 {
        timeline
            .present(&mut replay, || Ok(Some(Arc::from([0, 0, 1, 101, 1]))))
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::yield_now();
    }
    let c = replay.snapshot();
    assert_eq!(c.frames.len(), 10);
    for (n, (_, pcm)) in c.frames.iter().enumerate() {
        assert_eq!(pcm.as_ref(), &[if n < 8 { 9 } else { 0 }; 8]);
    }
}

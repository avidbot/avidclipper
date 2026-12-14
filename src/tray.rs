use std::{
    sync::{
        atomic::{AtomicBool, Ordering::*},
        Mutex,
    },
    time::Duration,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};
pub static HEIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(avidclipper::H);
pub fn load_height(line: Option<&str>) {
    let h = line.and_then(|s| s.trim().parse().ok()).unwrap_or_default();
    HEIGHT.store(avidclipper::Format::new(h, 0).height, Release);
}
pub static QUALITY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub const RATES: [u32; 6] = [0, 12, 24, 36, 48, 60];
pub fn parse_rate(line: Option<&str>) -> u32 {
    line.and_then(|s| s.trim().parse().ok())
        .filter(|v| RATES.contains(v))
        .unwrap_or(0)
}
pub fn mbps(rate: u32, fps: u32) -> u32 {
    if rate == 0 {
        fps * 3 / 5
    } else {
        rate
    }
}
pub static QUIT: AtomicBool = AtomicBool::new(false);
pub static SAVE: AtomicBool = AtomicBool::new(false);
pub static CAPTURE: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
fn request_save() {
    SAVE.store(true, Release);
    if let Some(t) = CAPTURE.get() {
        t.unpark();
    }
}
static STATUS: Mutex<String> = Mutex::new(String::new());
pub fn status(s: impl Into<String>) {
    *STATUS.lock().unwrap() = s.into();
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn error(s: &str) {
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide(s).as_ptr()),
            w!("avidclipper"),
            MB_ICONERROR,
        );
    }
}
unsafe extern "system" fn proc(h: HWND, msg: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    if msg == WM_APP + 1 {
        match b.0 as u32 {
            WM_LBUTTONDBLCLK => panel(),
            WM_RBUTTONUP => {
                if let Ok(m) = CreatePopupMenu() {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let _ = AppendMenuW(m, MF_STRING, 4, w!("Настройки…"));
                    let _ = AppendMenuW(m, MF_STRING, 1, w!("Сохранить клип"));
                    let _ = AppendMenuW(m, MF_STRING, 2, w!("Открыть папку клипов"));
                    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                    let _ = AppendMenuW(m, MF_STRING, 3, w!("Выйти из avidclipper"));
                    let _ = SetForegroundWindow(h);
                    match TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, None).0
                    {
                        1 => request_save(),
                        2 => open(),
                        4 => panel(),
                        3 => QUIT.store(true, Release),
                        _ => (),
                    }
                    let _ = PostMessageW(h, WM_NULL, WPARAM(0), LPARAM(0));
                    let _ = DestroyMenu(m);
                }
            }
            _ => (),
        }
        return LRESULT(0);
    }
    DefWindowProcW(h, msg, a, b)
}
fn open() {
    {
        let dir = root();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
    }
}
pub unsafe fn run(vk: i32) -> windows::core::Result<()> {
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(proc),
        lpszClassName: w!("avidclipperTray"),
        hInstance: GetModuleHandleW(None)?.into(),
        ..Default::default()
    };
    RegisterClassW(&class);
    let h = CreateWindowExW(
        Default::default(),
        class.lpszClassName,
        w!("avidclipper 9.2.1"),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        class.hInstance,
        None,
    );
    if h.0 == 0 {
        return Err(windows::core::Error::from_win32());
    }
    let mut icon = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as _,
        hWnd: h,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP + 1,
        hIcon: LoadIconW(None, IDI_APPLICATION)?,
        ..Default::default()
    };
    let mut down = false;
    let mut cached = String::new();
    let mut code = vk;
    let mut old = String::new();
    let mut refresh = 0;
    while !QUIT.load(Acquire) {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if refresh % 20 == 0 {
            check_panel();
        }
        let config = CONFIG.lock().unwrap();
        let key = &config.2;
        if &cached != key {
            code = super::keycode(&key).unwrap_or(vk);
            cached.clone_from(key);
        }
        drop(config);
        let hit = super::hotkey_down(code, &cached);
        if hit && !down && !focused() {
            request_save()
        }
        down = hit;
        let state = STATUS.lock().unwrap();
        let s = &*state;
        if &old != s || refresh == 0 {
            icon.szTip = [0; 128];
            for (d, c) in icon
                .szTip
                .iter_mut()
                .take(127)
                .zip(format!("avidclipper • {s}").encode_utf16())
            {
                *d = c;
            }
            if !Shell_NotifyIconW(NIM_MODIFY, &icon).as_bool() {
                let _ = Shell_NotifyIconW(NIM_ADD, &icon);
            }
            old.clone_from(s);
        }
        drop(state);
        refresh = (refresh + 1) % 1600;
        std::thread::sleep(Duration::from_millis(4));
    }
    let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
    let _ = DestroyWindow(h);
    Ok(())
}

static CONFIG: Mutex<(u32, u32, String)> = Mutex::new((30, 60, String::new()));
static LAST: Mutex<String> = Mutex::new(String::new());
pub fn configure(seconds: u32, fps: u32, key: &str) {
    *CONFIG.lock().unwrap() = (seconds, fps, key.into());
}
pub fn config() -> (u32, u32, String) {
    CONFIG.lock().unwrap().clone()
}
pub fn same_rate(seconds: u32, fps: u32) -> bool {
    let c = CONFIG.lock().unwrap();
    (c.0, c.1) == (seconds, fps)
}
pub fn measurement(game: &str, rate: u32, target: u32, gpu: &str, hardware: bool, direct: bool) {
    let msg = format!(
        "{} • {rate}/{target} FPS • {} / {}",
        game,
        gpu,
        if direct {
            "GPU Direct"
        } else if hardware {
            "H.264 HW"
        } else {
            "CPU"
        }
    );
    *LAST.lock().unwrap() = msg.clone();
    status(msg);
}
use std::path::PathBuf;
use windows::Win32::System::Com::*;
static ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);
pub static MONITOR_WGC: AtomicBool = AtomicBool::new(false);

pub fn set_root(p: PathBuf) {
    *ROOT.lock().unwrap() = Some(p)
}
pub fn root() -> PathBuf {
    ROOT.lock().unwrap().clone().unwrap_or_default()
}
pub(super) fn settings_path() -> PathBuf {
    if cfg!(test) {
        std::env::temp_dir().join(format!("clipper-ui-{}.txt", std::process::id()))
    } else {
        "settings.txt".into()
    }
}

static CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
fn focused() -> bool {
    let mut id = 0;
    unsafe {
        super::GetWindowThreadProcessId(super::GetForegroundWindow(), &mut id);
    }
    CHILD.lock().unwrap().as_ref().is_some_and(|c| c.id() == id)
}
unsafe fn panel() {
    check_panel();
    let mut child = CHILD.lock().unwrap();
    if child.is_some() {
        let h = FindWindowW(None, w!("avidclipper • Настройки"));
        if h.0 != 0 {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    let last = LAST.lock().unwrap().clone();
    match std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg("--settings")
            .arg(last)
            .spawn()
    }) {
        Ok(c) => *child = Some(c),
        Err(e) => error(&e.to_string()),
    }
}
fn check_panel() {
    let mut child = CHILD.lock().unwrap();
    if let Some(c) = child.as_mut() {
        if let Ok(Some(exit)) = c.try_wait() {
            *child = None;
            if exit.code() == Some(10) {
                if let Ok(text) = std::fs::read_to_string(settings_path()) {
                    let mut lines = text.lines();
                    if let (Some(sec), Some(key), Some(fps), Some(dir), Some(mode), Some(mix)) = (
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                    ) {
                        if let (Ok(s), Ok(f)) = (sec.parse(), fps.parse()) {
                            if (2..=300).contains(&s)
                                && matches!(f, 30 | 45 | 60)
                                && super::keycode(key).is_some()
                            {
                                QUALITY.store(parse_rate(lines.next()), Release);
                                load_height(lines.next());
                                configure(s, f, key);
                                set_root(dir.into());
                                MONITOR_WGC.store(mode == "WGC", Release);
                                *super::mixer::LEVELS.lock().unwrap() = super::mixer::parse(mix);
                                status("Настройки сохранены");
                            }
                        }
                    }
                }
            }
        }
    }
}
pub unsafe fn browse() -> windows::core::Result<String> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
    dialog.SetTitle(w!("Папка для клипов"))?;
    dialog.Show(GetForegroundWindow())?;
    let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
    let text = path.to_string();
    CoTaskMemFree(Some(path.0.cast()));
    Ok(text.unwrap_or_default())
}

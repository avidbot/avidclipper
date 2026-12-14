use std::path::PathBuf;
#[link(name = "shell32")]
extern "system" {
    fn SHGetFolderPathW(hwnd: isize, id: i32, token: isize, flags: u32, out: *mut u16) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
}
#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(h: isize, flags: u32, path: *mut u16, size: *mut u32) -> i32;
    fn CloseHandle(h: isize) -> i32;
}
fn videos() -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    if unsafe { SHGetFolderPathW(0, 0x800e, 0, 0, buf.as_mut_ptr()) } != 0 {
        return Err(io::Error::other("Cannot locate Videos"));
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])).join("Clipper"))
}
fn folder(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "minecraft.windows" => "Minecraft".into(),
        "cs2" => "Counter-Strike 2".into(),
        "csgo" => "CSGO".into(),
        "dota2" => "Dota 2".into(),
        "valorant-win64-shipping" => "Valorant".into(),
        "fortniteclient-win64-shipping" => "Fortnite".into(),
        "gta5" | "gta5_enhanced" => "GTA V".into(),
        "" | "explorer" | "shellexperiencehost" | "." | ".." => "Desktop".into(),
        _ => name.to_owned(),
    }
}
fn process_name(hwnd: isize) -> String {
    process_info(hwnd).0
}
fn process_info(hwnd: isize) -> (String, bool) {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        let h = OpenProcess(0x1000, 0, pid);
        if h == 0 {
            return ("Unknown".into(), false);
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return ("Unknown".into(), false);
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        let steam = path
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains(r"\steamapps\common\");
        (
            String::from(
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Unknown"),
            ),
            steam,
        )
    }
}
fn key_name(code: i32) -> Option<String> {
    Some(
        match code {
            4 => "Mouse3",
            5 => "Mouse4",
            6 => "Mouse5",
            8 => "Backspace",
            9 => "Tab",
            13 => "Enter",
            19 => "Pause",
            20 => "CapsLock",
            32 => "Space",
            33 => "PageUp",
            34 => "PageDown",
            35 => "End",
            36 => "Home",
            37 => "Left",
            38 => "Up",
            39 => "Right",
            40 => "Down",
            44 => "PrintScreen",
            45 => "Insert",
            46 => "Delete",
            48..=57 | 65..=90 => return Some((code as u8 as char).to_string()),
            96..=105 => return Some(format!("Num{}", code - 96)),
            112..=135 => return Some(format!("F{}", code - 111)),
            106..=111 | 144..=145 | 186..=192 | 219..=223 | 226 => {
                return Some(format!("VK{code}"))
            }
            _ => return None,
        }
        .into(),
    )
}
const MODS: [(&str, i32); 3] = [("Ctrl", 17), ("Alt", 18), ("Shift", 16)];
fn keycode(s: &str) -> Option<i32> {
    let mut parts = s.rsplit('+');
    let base = parts.next()?;
    if !parts.all(|m| MODS.iter().any(|(name, _)| *name == m)) {
        return None;
    }
    (4..=226).find(|&k| key_name(k).as_deref() == Some(base))
}
fn hotkey_down(code: i32, key: &str) -> bool {
    pressed(code)
        && MODS
            .iter()
            .all(|&(m, k)| !key.split('+').any(|s| s == m) || pressed(k))
}
#[test]
fn settings_test() {
    assert_eq!(folder("CS2"), "Counter-Strike 2");
    assert_eq!(folder("NewGame"), "NewGame");
    assert_eq!(keycode("Alt+X"), Some(88));
    assert_eq!(keycode("F9"), Some(120));
    assert_eq!(keycode("Ctrl+Shift+K"), Some(75));
    assert_eq!(keycode("X"), Some(88));
    assert_eq!(keycode("F8"), Some(119));
    assert_eq!(keycode("Mouse5"), Some(6));
    println!(
        "{:?} {}",
        videos().unwrap(),
        process_name(unsafe { GetForegroundWindow() })
    );
}

fn pressed(k: i32) -> bool {
    unsafe { GetAsyncKeyState(k) < 0 }
}
fn minecraft_java(process: &str, title: &str) -> bool {
    if !matches!(process.to_ascii_lowercase().as_str(), "javaw" | "java") {
        return false;
    }
    let t = title.trim().to_ascii_lowercase();
    t == "minecraft"
        || t.starts_with("minecraft 1.")
        || t.starts_with("minecraft* 1.")
        || t.starts_with("minecraft forge ")
        || t.starts_with("lunar client 1.")
        || t.starts_with("lunar client (1.")
        || t.starts_with("badlion minecraft client")
}
fn game_folder(h: isize, name: &str) -> String {
    if name.eq_ignore_ascii_case("javaw") || name.eq_ignore_ascii_case("java") {
        let mut title = [0u16; 512];
        let n =
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(HWND(h), &mut title) };
        if minecraft_java(name, &String::from_utf16_lossy(&title[..n.max(0) as usize])) {
            return "Minecraft".into();
        }
    }
    folder(name)
}
#[test]
fn minecraft_detection() {
    for title in [
        "Minecraft 1.8.9",
        "Minecraft 1.8.9 - Multiplayer",
        "Minecraft* 1.8.9",
        "Minecraft 1.8.9 Forge",
    ] {
        assert!(minecraft_java("javaw", title));
    }
    assert!(!minecraft_java("javaw", "Minecraft Launcher"));
    assert!(!minecraft_java("java", "Editor"));
    assert!(!minecraft_java("chrome", "Minecraft 1.8.9"));
    assert_eq!(folder("Minecraft.Windows"), "Minecraft");
}
fn pick(games: &[String]) -> Option<(isize, String)> {
    let h = unsafe { GetForegroundWindow() };
    if h == 0 {
        return None;
    }
    let (name, steam) = process_info(h);
    if matches!(
        name.as_str(),
        "Unknown" | "explorer" | "ShellExperienceHost" | "clipper" | "avidclipper" | ""
    ) {
        return None;
    }
    let game = game_folder(h, &name);
    if game == "Minecraft"
        || steam
        || games.iter().any(|g| g.eq_ignore_ascii_case(&name))
        || (pressed(17) && pressed(18) && pressed(71))
    {
        Some((h, game))
    } else {
        None
    }
}

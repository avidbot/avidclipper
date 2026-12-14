use super::{
    game_folder, pressed, CloseHandle, GetForegroundWindow, GetWindowThreadProcessId, OpenProcess,
    QueryFullProcessImageNameW,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn executable(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(0x1000, 0, pid);
        if handle == 0 {
            return None;
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn names(text: &str) -> HashSet<String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(|line| line.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty() && !n.starts_with('#'))
        .map(|n| n.trim_end_matches(".exe").to_owned())
        .collect()
}

fn ignored(name: &str) -> bool {
    matches!(
        name,
        "explorer"
            | "shellexperiencehost"
            | "avidclipper"
            | "clipper"
            | "applicationframehost"
            | "searchhost"
            | "startmenuexperiencehost"
            | "dwm"
            | "unknown"
            | ""
            | "."
            | ".."
    )
}

fn library(path: &Path, name: &str) -> bool {
    if matches!(
        name,
        "steam"
            | "steamwebhelper"
            | "upc"
            | "ubisoftconnect"
            | "uplay"
            | "eadesktop"
            | "origin"
            | "galaxyclient"
            | "battle.net"
            | "xboxpcapp"
            | "gamingservices"
            | "unrealeditor"
            | "ue4editor"
            | "unity"
            | "unityhub"
            | "unitycrashhandler64"
            | "unitycrashhandler32"
            | "crashreportclient"
            | "gameoverlayui"
            | "wallpaper32"
            | "wallpaper64"
            | "blender"
            | "obs64"
            | "chrome"
            | "msedge"
            | "firefox"
            | "discord"
            | "code"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "java"
            | "javaw"
    ) || [
        "launcher",
        "unins",
        "setup",
        "updater",
        "crashhandler",
        "crashreport",
        "webhelper",
        "easyanticheat",
    ]
    .iter()
    .any(|part| name.contains(part))
    {
        return false;
    }
    let Some(dir) = path.parent() else {
        return false;
    };
    let location = dir
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase()
        + "\\";
    if location.starts_with("\\\\")
        || location.contains("\\windows\\")
        || location.contains("\\epic games\\ue_")
        || location.contains("\\epic games\\launcher\\")
        || location.contains("\\engine\\binaries\\")
        || location.contains("\\_commonredist\\")
    {
        return false;
    }
    if [
        "\\steamapps\\common\\",
        "\\xboxgames\\",
        "\\epic games\\",
        "\\gog games\\",
        "\\gog galaxy\\games\\",
        "\\ea games\\",
        "\\origin games\\",
        "\\ubisoft game launcher\\games\\",
        "\\ubisoft connect\\games\\",
        "\\ubisoft\\games\\",
        "\\riot games\\",
    ]
    .iter()
    .any(|root| {
        location
            .split_once(root)
            .is_some_and(|(_, tail)| !tail.is_empty() && !tail.starts_with("riot client\\"))
    }) {
        return true;
    }
    if (name.ends_with("-win64-shipping") || name.ends_with("-win32-shipping"))
        && (location.ends_with("\\binaries\\win64\\") || location.ends_with("\\binaries\\win32\\"))
    {
        return true;
    }
    // Inspect only nearby folders of the foreground app, never enumerate a disk.
    dir.ancestors()
        .take(6)
        .take_while(|p| p.parent().is_some())
        .any(|p| {
            p.join("MicrosoftGame.config").is_file()
                || p.join(".egstore").is_dir()
                || p.join("uplay_install.state").is_file()
                || p.join("__Installer").join("installerdata.xml").is_file()
        })
}

struct Candidate {
    window: isize,
    pid: u32,
    name: String,
    auto: bool,
    checked: Instant,
}
pub struct Detector {
    known: HashSet<String>,
    cached: Option<Candidate>,
    manual: Option<(isize, u32, String)>,
}
impl Detector {
    pub fn new() -> Self {
        let mut known = names(include_str!("../games.txt"));
        if let Ok(extra) = std::fs::read_to_string("games.txt") {
            known.extend(names(&extra))
        }
        Self {
            known,
            cached: None,
            manual: None,
        }
    }
    pub fn pick(&mut self) -> Option<(isize, String)> {
        let window = unsafe { GetForegroundWindow() };
        if window == 0 {
            return None;
        }
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
        }
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        if !self.cached.as_ref().is_some_and(|c| {
            c.window == window && c.pid == pid && c.checked.elapsed() < Duration::from_secs(10)
        }) {
            let path = executable(pid)?;
            let name = path.file_stem()?.to_str()?.to_owned();
            let lower = name.to_ascii_lowercase();
            let auto = !ignored(&lower) && (self.known.contains(&lower) || library(&path, &lower));
            self.cached = Some(Candidate {
                window,
                pid,
                name,
                auto,
                checked: Instant::now(),
            });
        }
        let c = self.cached.as_ref()?;
        if ignored(&c.name.to_ascii_lowercase()) {
            return None;
        }
        // Java can change its title after startup without changing process or HWND.
        let folder = game_folder(window, &c.name);
        if pressed(17) && pressed(18) && pressed(71) {
            self.manual = Some((window, pid, folder.clone()))
        }
        let selected = self
            .manual
            .as_ref()
            .is_some_and(|(w, p, n)| *w == window && *p == pid && *n == folder);
        (c.auto || folder == "Minecraft" || selected).then_some((window, folder))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn detects(s: &str) -> bool {
        let p = Path::new(s);
        library(
            p,
            &p.file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .to_ascii_lowercase(),
        )
    }
    #[test]
    fn libraries() {
        for path in [
            r"D:\SteamLibrary\steamapps\common\Game\bin\play.exe",
            r"C:\XboxGames\Halo\Content\Halo.exe",
            r"D:\EPIC GAMES\Demo\Game.exe",
            r"E:\Ubisoft\Ubisoft Game Launcher\games\Siege\Rainbow.exe",
            r"C:\GOG Games\Demo\play.exe",
            r"D:\EA Games\Game\bin\game.exe",
            r"D:\Riot Games\NewGame\play.exe",
            r"D:\Standalone\Binaries\Win64\Test-Win64-Shipping.exe",
        ] {
            assert!(detects(path), "{path}");
        }
    }
    #[test]
    fn excludes_helpers() {
        for path in [
            r"C:\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe",
            r"C:\Epic Games\UE_5.4\Engine\Binaries\Win64\UnrealEditor.exe",
            r"C:\WindowsApps\SomeApp\mail.exe",
            r"C:\XboxGamesBackup\game.exe",
            r"C:\XboxGames\Test\CrashReportClient.exe",
            r"D:\SteamApps\Common\Blender\blender.exe",
            r"C:\Riot Games\Riot Client\RiotClientServices.exe",
            r"C:\Downloads\Game-Win64-Shipping.exe",
        ] {
            assert!(!detects(path), "{path}");
        }
    }
    #[test]
    fn custom_locations() {
        let root = std::env::temp_dir().join(format!("avid-detection-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let app = root.join("bin").join("test.exe");
        assert!(!library(&app, "test"));
        for marker in ["MicrosoftGame.config", "uplay_install.state"] {
            let file = root.join(marker);
            std::fs::write(&file, []).unwrap();
            assert!(library(&app, "test"));
            std::fs::remove_file(file).unwrap();
        }
        let epic = root.join(".egstore");
        std::fs::create_dir(&epic).unwrap();
        assert!(library(&app, "test"));
        std::fs::remove_dir(epic).unwrap();
        std::fs::remove_dir(root).unwrap();
        assert_eq!(
            names("\u{feff}Test.EXE\n# ignore\ntest\n"),
            HashSet::from(["test".into()])
        );
    }
}

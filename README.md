# avidclipper

avidclipper is a Windows app that keeps recent gameplay in memory. Press a hotkey to save a clip as an MP4 file. Written in Rust, avidclipper uses DXGI or Windows Graphics Capture to capture frames and Media Foundation to encode video. It runs without FFmpeg.

[Download for Windows x64](https://github.com/avidbot/avidclipper/releases/latest/download/avidclipper.exe) · [Releases and checksums](https://github.com/avidbot/avidclipper/releases) · [Build status](https://github.com/avidbot/avidclipper/actions/workflows/windows.yml)

## Quick start

1. Run `avidclipper.exe`. Its icon appears in the Windows system tray.
2. Double-click the tray icon to open settings. Choose where to save clips, how long they should be, and which hotkey to use.
3. Launch your game. If avidclipper doesn't detect it, press **Ctrl+Alt+G** while the game window is active.
4. Press **Alt+X** to save the last **30 seconds** of gameplay. These are the default settings. To open your clips folder, right-click the tray icon and select the folder option.

DXGI may capture notifications and other windows that appear over the game. Windows Graphics Capture may display a colored border around the captured window. By default, avidclipper records system audio and leaves the microphone off.

## Game detection

avidclipper checks the foreground window and its executable path. It recognizes common Steam, Epic Games, Xbox, Ubisoft, GOG, EA, Origin, and Riot library layouts. For custom installations, it also looks for nearby game metadata such as `MicrosoftGame.config` or `.egstore`. Minecraft Java detection checks the window title so other Java apps can stay open.

These rules are heuristic. An unrelated program inside a game folder may still match. If a game is missed, press **Ctrl+Alt+G** in its window or add its executable name to `games.txt` and restart avidclipper. The file accepts names with or without the `.exe` extension and ignores lines starting with `#`.

## Recording settings

- **Video** — H.264 at 30, 45, or 60 FPS.
- **Resolution and bitrate** — Choose a resolution from 360p to 1080p. Set the bitrate independently or leave it on Auto.
- **Replay buffer** — Keep 2 to 300 seconds of gameplay in memory. Changing the resolution clears the buffer, which then starts filling again.
- **Audio mixer** — Adjust the game, Discord, other apps, and microphone separately. A master volume control adjusts overall playback audio.

avidclipper stores your settings in `settings.txt` next to the executable. To enable automatic detection for additional games, create a `games.txt` file in the same folder and add one process name per line.

## Build from source

You'll need 64-bit Windows, Rust 1.88 or later, and a linker for your Rust target. For MSVC, install Visual Studio Build Tools with the C++ build tools and Windows SDK.

```powershell
cargo build --release --locked
.\target\release\avidclipper.exe
```

To open the settings window without starting capture, run `.\target\release\avidclipper.exe --settings` from the project root.

To run just the settings panel and audio routing tests, use the following command.

```powershell
cargo test --release --locked -- panel_input levels_and_routing
```

Some integration tests require a graphics adapter, an interactive Windows desktop, or an audio device. The build embeds the shutter sound from `src/shutter.b64` into the executable.

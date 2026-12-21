<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/readme/hero-light.png">
    <img src="assets/readme/hero-dark.png" alt="Colorway: the right picture for every app. Displays view with profiles, brightness, HDR/ACM, ICC and GPU color." width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Nfinds/colorway/actions/workflows/ci.yml"><img src="https://github.com/Nfinds/colorway/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/Windows-11-0B0B0C" alt="Windows 11">
  <img src="https://img.shields.io/badge/portable-4.2_MB_%C2%B7_0_telemetry-10936B" alt="4.2 MB portable exe, zero telemetry">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0B0B0C" alt="MIT license"></a>
</p>

---

Desktop work wants sRGB, a game wants the full gamut, a film wants HDR. On Windows each of these lives in a different place: the HDR switch in Settings, the color profile in Color Management, saturation in the NVIDIA driver, brightness in the monitor's own menu. **Colorway puts them into one profile per task and switches the profile when you switch apps.**

## Features

- **One profile, every setting.** Per display: Windows HDR and Auto Color Management, the ICC profile apps see, NVIDIA GPU color (3×3 matrix, optional gamma tables, dithering) and monitor settings over DDC/CI (brightness, contrast, RGB gain, six-axis saturation).
- **Switches by itself.** Rules match the app in front, by program or window title. Right-click the tray icon to give the app you just used its own profile; *Keep while running* holds it until the app closes.
- **Notices what you play.** A local [Jellyfin](https://jellyfin.org) server is asked what this PC is playing, and HDR videos get the HDR profile.
- **Color Lab.** Tune GPU color presets live, hold <kbd>B</kbd> to compare with plain sRGB, check the result on a test pattern.
- **Stays correct.** After a driver update, a monitor reconnect or waking from sleep the active profile is applied again. *Check again* compares every display with its profile.
- **Knows the monitor's own mode.** Colorway learns the DDC/CI signature of the monitor's picture modes, so it can tell when someone changed the mode in the monitor menu.
- **Keyboard first.** A hotkey per profile, <kbd>Ctrl</kbd>+<kbd>K</kbd> for every action, light and dark theme following Windows.
- **For AI assistants.** `Colorway.exe --mcp` is a local [MCP](https://modelcontextprotocol.io) server (8 tools): an assistant can read status, anonymized EDID/HDR metadata and profiles, apply profiles, temporarily pause automatic switching (`pause_auto`, `0–480 min`), toggle auto switch and assign apps. It cannot send raw monitor or input-switch commands.
- **Light in the background.** The tray app is a plain Win32 program without an async runtime. App changes arrive as Windows events; a few light timers handle the switch delays and a periodic check. Windows open as separate processes and give their memory back when closed.

<table>
  <tr>
    <td><img src="docs/img/color-lab.png" alt="Color Lab with GPU color presets"></td>
    <td><img src="docs/img/automation.png" alt="Automation rules in the light theme"></td>
  </tr>
  <tr>
    <td align="center">Color Lab</td>
    <td align="center">Automation</td>
  </tr>
  <tr>
    <td><img src="docs/img/system.png" alt="System view with Learn Scan and MCP"></td>
    <td><img src="docs/img/palette.png" alt="Keyboard-first command palette"></td>
  </tr>
  <tr>
    <td align="center">System &amp; MCP</td>
    <td align="center">Command Palette (Ctrl+K)</td>
  </tr>
</table>

## Requirements

| | Needed for |
|---|---|
| Windows 11 | everything |
| NVIDIA GPU with a current driver | GPU color (presets, Color Lab) |
| Monitor with DDC/CI turned on | brightness, contrast and other monitor settings |
| HDR display | switching HDR |
| Jellyfin server (optional) | HDR detection of what you play |

Parts that a PC cannot do are skipped and shown as such; the rest keeps working.

## Install

Download `Colorway.exe` from [GitHub Releases](https://github.com/Nfinds/colorway/releases/latest) once a release tag is published — or build locally with [Rust](https://rustup.rs) (stable, MSVC toolchain, 1.88+):

```powershell
git clone https://github.com/Nfinds/colorway.git
cd colorway
cargo build --release
```

> [!NOTE]
> **SmartScreen (unsigned build):** Release builds are intentionally unsigned to keep the project free and reproducible. Windows SmartScreen may warn on first launch — click **More info**, then **Run anyway**. Verify integrity against the published `SHA256SUMS.txt` (`Get-FileHash Colorway.exe -Algorithm SHA256`).

Copy `Colorway.exe` into a folder of its own, for example `%LOCALAPPDATA%\Colorway`, and start it. Colorway keeps `config.json`, `state.json` and `log.txt` next to the executable, so the folder must be writable. *Start with Windows* (tray menu → *Settings and files*, or the **System** view) adds it to the sign-in apps.

> [!CAUTION]
> Colorway changes real display settings: HDR, GPU color tables and values inside your monitor. Everything it sets can be changed back, but try a new profile while you can see the screen. `Colorway.exe --status` changes no display setting. If a preset ever leaves a display unreadable, run `Colorway.exe --safe-reset` to turn GPU color off and clear the active profile without touching `config.json`.

## Use

Start `Colorway.exe` and it sits in the tray. A left click opens the window: profiles on the left, the views **Displays**, **Color Lab**, **Automation** and **System** below them.

Three profiles are there to begin with:

| Profile | Hotkey | Meant for |
|---|---|---|
| Desktop | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F1</kbd> | sRGB work, the default |
| Movies & HDR games (HDR) | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F2</kbd> | HDR video and games |
| Game (SDR) | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F3</kbd> | SDR games with more color |

<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F12</kbd> turns automatic switching on or off.

In the window: <kbd>Ctrl</kbd>+<kbd>K</kbd> searches all actions, <kbd>Ctrl</kbd>+<kbd>1</kbd>–<kbd>4</kbd> switch the view, <kbd>F5</kbd> reads the displays again, <kbd>Ctrl</kbd>+<kbd>S</kbd> saves in Color Lab and <kbd>Ctrl</kbd>+<kbd>W</kbd> closes the window.

### Automatic switching

Colorway watches one display, the one you choose under **Automation**. Rules are checked from the top; the first rule that matches the app in front on that display picks the profile, and with no match the default profile comes back. Short delays (3 s to switch, 20 s to return; `Auto.SwitchDelaySeconds` and `Auto.ReturnDelaySeconds` in `config.json`) keep a quick Alt+Tab from flipping HDR on and off. An app you assign from the tray menu goes before the general rules, and Jellyfin playback goes before all of them.

### AI assistants

Add Colorway to an MCP client such as Claude Desktop:

```json
{ "mcpServers": { "colorway": { "command": "C:\\path\\to\\Colorway.exe", "args": ["--mcp"] } } }
```

Tools: `get_status`, `get_display_info`, `list_profiles`, `apply_profile`, `set_auto_switch`, `pause_auto`, `assign_app`, `remove_assignment`. Requests go to the running tray app. Raw monitor commands and input switches are not offered, and window titles, program paths, EDID serial numbers and media titles are omitted or redacted.

## Command line

```text
Colorway.exe                          Start the tray, or open the window if it runs
Colorway.exe --open | --lab           Open the window, or open it in Color Lab
Colorway.exe --status                 Print the state of every display (read only)
Colorway.exe --verify                 Check the active profile (exit code 0 = matches)
Colorway.exe --profiles               List configured profiles
Colorway.exe --displays               List displays and anonymized EDID/HDR metadata
Colorway.exe --apply "<profile>"      Apply a profile
Colorway.exe --pause <0..480>         Pause auto switch for minutes (0 resumes)
Colorway.exe --input <key> <code>     Switch input (0x60, opt-in via AllowInputSwitch)
Colorway.exe --safe-reset             Turn GPU color off and clear active profile
Colorway.exe --rule <exe> <path> <t>  Show which rule an app would match
Colorway.exe --scan <key>             Read all DDC/CI codes (read only)
Colorway.exe --color-math             Self-test of the color math
Colorway.exe --jellyfin               Ask Jellyfin once what is playing
Colorway.exe --mcp                    MCP server over standard input and output
Colorway.exe --demo [view] [scene]    The window with invented data, touches nothing
```

Add `--json` to `--status`, `--verify`, `--profiles`, or `--displays` for machine-readable output. `--config-dir <dir>` uses another folder for the configuration, `--out <file>` writes the output to a file. `Colorway.exe --help` lists every option, including the low-level GPU color commands. A `<key>` is a display's key under `Monitors` in `config.json`.

## Reliability & Opt-in Controls (v1.5.0)

- **Clean-room EDID 1.4 & CTA-861.3 parser:** Validates magic header, base & extension checksums, extracts 10-bit CIE primaries and Type-1 HDR Static Metadata (EOTFs, peak/avg/min luminance) without exposing serial numbers, and warns on fake sRGB primaries.
- **Display & panel safety:** Per-monitor DDC/CI exponential backoff (`5 s → 15 s → 60 s → 300 s`, shared across applies, OSD detection, and status/display queries), configurable inter-command delay (`DdcDelayMs`, default `50 ms`), brightness bounds (`BrightnessMin`/`BrightnessMax` enforced for presets and `Ddc["0x10"]`), SDR brightness memory restored on HDR exit when not overridden, and a per-display NVAPI CSC circuit breaker (trips after 3 consecutive non-`-104` failures; reset on config reload).
- **Opt-in input switching (`0x60`):** Disabled by default (`"AllowInputSwitch": false`). When enabled per monitor, `--input <key> <code>` accepts only standard MCCS 2.2a video input codes (`0x01`, `0x03`, `0x0F`, `0x10`, `0x11`, `0x12`, `0x13`, `0x1B`, `0x1C`) and never writes `0xD6`.
- **Cross-process safety:** Exclusive lock files (`LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY`, bounded retry, fail-closed) protect `config.json` and `state.json` writes; the tray serves IPC status and anonymized display info from non-blocking caches refreshed off the pipe thread.

## How it works

| Part | Windows interface |
|---|---|
| HDR and Auto Color Management | DisplayConfig (`SET_HDR_STATE`, `SET_WCG_STATE`) |
| ICC profiles | Windows Color System (`mscms.dll`) |
| GPU color | NVIDIA NVAPI color space conversion |
| Monitor settings | DDC/CI through `dxva2.dll` |
| App detection | `SetWinEventHook` on the foreground window |
| Display primaries | EDID from the registry, when none are configured |
| Tray and window | Win32 tray icon, [egui](https://github.com/emilk/egui) window in a child process, both talking over a local named pipe |

Coming from MonitorProfile, the earlier name: exit it first (tray menu → *Exit*), then put `Colorway.exe` into the old folder, or copy `config.json` and `state.json` next to it. Configurations from version 4 on keep loading, German default names are renamed to English once with a copy of the old file, and if `Colorway.exe` sits in the old folder, the old autostart entry is moved to it at the first start. Otherwise turn *Start with Windows* off and on again in Colorway.

## License

[MIT](LICENSE) — see [SECURITY.md](SECURITY.md) for the local trust model and [docs/DESIGN.md](docs/DESIGN.md) for UI and icon guidelines.

<p align="center"><img src="assets/icon.svg" width="36" height="36" alt="Colorway"></p>

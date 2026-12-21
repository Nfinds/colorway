<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/readme/hero-light.png">
    <img src="assets/readme/hero-dark.png" alt="Colorway Command Desk: displays, profiles, HDR/ACM, ICC, GPU color and DDC/CI" width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Nfinds/colorway/actions/workflows/ci.yml"><img src="https://github.com/Nfinds/colorway/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/Windows-11-0B0B0C?style=flat&labelColor=0B0B0C" alt="Windows 11">
  <img src="https://img.shields.io/badge/portable-4.40_MiB_%C2%B7_0_telemetry-10936B?style=flat&labelColor=0B0B0C" alt="4.40 MiB portable exe, zero telemetry">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0B0B0C?style=flat&labelColor=0B0B0C" alt="MIT license"></a>
</p>

---

**One profile per task. Windows display settings switched automatically.**

Colorway bundles HDR/ACM, ICC profiles, GPU color (**NVAPI CSC** or **Windows MHC2**), and DDC/CI monitor controls into one task profile and switches when your foreground app or Jellyfin playback changes. Built in Rust for Windows 11 — single **4.40 MiB** (`4,615,168 B`) portable executable, zero telemetry, single-page **Command Desk** dashboard.

## Why Colorway

| Capability | Manual Windows | novideo_srgb | Colorway |
|---|---|---|---|
| HDR + ACM + ICC in one switch | 3 panels | No | Yes |
| Per-app & Jellyfin auto-switch | No | No | Yes (+ pause `30m`/`2h`) |
| GPU 3×3 matrix / CSC & LUT | Driver panel | Yes (NVAPI) | NVAPI + Windows MHC2 fallback |
| Display capability & DDC scan | Multiple tools | No | Read-only `--probe` + 1-click add |
| DDC/CI brightness & OSD mode check | Monitor OSD | No | Yes (bounds + backoff) |
| Emergency recovery | Manual | Manual | `Safe reset` (System / CLI) |
| Local MCP server (`--mcp`) | No | No | 8 bounded tools |

> [!WARNING]
> **NVIDIA R590+/R620 caveat:** `SetColorSpaceConversion` can return `-104 (NVAPI_NOT_SUPPORTED)` on recent driver branches; Colorway's default `Auto (NVAPI → MHC2)` backend falls back to native Windows **MHC2** ICC profiles (when supported and NVAPI CSC is safely off), and HDR switching completes with a warning. See [Known Limits & Hardware Caveats](#known-limits--hardware-caveats).

## Quick Start

1. **Get it:** Build locally with [Rust](https://rustup.rs) (stable MSVC, 1.88+) — no GitHub Release is published yet (tagged builds will attach `Colorway.exe` + `SHA256SUMS.txt` under [GitHub Releases](https://github.com/Nfinds/colorway/releases)):

   ```powershell
   git clone https://github.com/Nfinds/colorway.git
   cd colorway
   cargo build --release --locked
   ```

2. **Place & run:** Put `Colorway.exe` in a writable folder (e.g. `%LOCALAPPDATA%\Colorway`) — `config.json`, `state.json`, and `log.txt` stay next to it. Double-click to start the tray and open the Command Desk.
3. **Verify safely:** Run `Colorway.exe --probe` (read-only capability scan across GPU drivers, NVAPI/MHC2, HDR/ACM, EDID, and DDC/CI) or `Colorway.exe --status`, try `Ctrl+Alt+F1–F3`, and press `Ctrl+K` for every action.

> [!NOTE]
> **SmartScreen (unsigned build):** Release builds are intentionally unsigned (no paid code-signing certificate) and compiled with `--locked` dependencies in GitHub Actions. On first launch, click **More info → Run anyway** and verify against `SHA256SUMS.txt` (`Get-FileHash Colorway.exe -Algorithm SHA256`).

> [!CAUTION]
> Colorway modifies real display settings (HDR, GPU color, monitor DDC/CI). Test new profiles while you can see the screen. If a preset or driver state ever leaves a display unreadable, run `Colorway.exe --safe-reset` (or **System → Safe reset** / `Ctrl+K`) to turn GPU color off on readable SDR displays without modifying `config.json` (`active_profile` in `state.json` is cleared only if every display resets cleanly; prefer the `--safe-reset` CLI if Color Lab has unsaved edits).

## Inside Command Desk

<p align="center">
  <img src="docs/img/displays-details.png" alt="Command Desk expanded display card showing anonymized EDID 1.4, CTA-861.3 metadata, sRGB primaries warning, and opt-in VCP 0x60 input switcher" width="100%">
</p>
<p align="center"><sub>Expanded display card — anonymized EDID 1.4 / CTA-861.3 HDR metadata, fake-sRGB warning, and opt-in VCP <code>0x60</code> input switching (disabled by default)</sub></p>

<table>
  <tr>
    <td><img src="docs/img/color-lab.png" alt="Color Lab with live GPU color presets and tone curve"></td>
    <td><img src="docs/img/automation.png" alt="Automation rules and Jellyfin status in Light theme"></td>
  </tr>
  <tr>
    <td align="center">Color Lab (hold <kbd>B</kbd> for sRGB compare)</td>
    <td align="center">Automation &amp; Jellyfin (Light theme)</td>
  </tr>
  <tr>
    <td><img src="docs/img/palette.png" alt="Keyboard-first Ctrl+K command palette"></td>
    <td><img src="docs/img/system.png" alt="System view with Color backend picker (Auto NVAPI to MHC2) and read-only Scan displays panel"></td>
  </tr>
  <tr>
    <td align="center">Command Palette (<kbd>Ctrl</kbd>+<kbd>K</kbd>)</td>
    <td align="center">Color backend &amp; Scan displays (System)</td>
  </tr>
</table>

- **Single-page Command Desk:** Permanent `Ctrl+K` command bar, view pills (`Displays`, `Color Lab`, `Auto`, `System`), instant 3-state theme cycle (`Dark` / `Light` / `Auto`), `1120 px` Ultrawide framing, top profile cards with emerald ring indicators, and an `Auto` + temporary pause cluster (`30m` / `2h` / `Resume`).
- **Spatial display matrix:** Per-monitor 3×2 status grid (`MODE`, `DEPTH`, `HDR CAP`, `ICC`, `GPU COLOR`, `OSD / INPUT`), neutral brightness slider honoring configured bounds, unconfigured-display scan hint, and expandable anonymized EDID 1.4 / CTA-861.3 metadata.
- **Scan displays (`--probe`):** Strictly read-only inspection of present GPUs (via `Control\Video` device keys), NVAPI CSC & Windows MHC2 capabilities, Windows HDR/ACM/policy flags, anonymized EDID/CTA-861.3 metadata, and DDC/CI (`0x10`, `0x12`, 6-axis `0x59..0x5E`). Unconfigured displays with a stable EDID ID can be added to `config.json` in one click (`AllowInputSwitch: false`, HDR enabled only when supported and no other display in that HDR profile already enables it).
- **Color Lab & MHC2 backend:** Live-preview presets, 3×3 matrix and optional gamma LUTs, six-axis saturation on supported displays, test pattern launcher, selectable `Color backend` (`Auto (NVAPI → MHC2)`, `NVAPI CSC`, `Windows MHC2`), and unsaved-changes guards across tab switches, palette actions, close, and `Safe reset`.
- **Stays in sync:** Re-applies after driver updates, reconnects, or sleep/resume; detects monitor OSD picture-mode changes via read-only VCP signatures (cancelable **Learn scan** in System).

## Automation, Hotkeys & MCP

### Profiles & shortcuts

| Shortcut | Action |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F1</kbd> | **Desktop** — sRGB work (default) |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F2</kbd> | **Movies & HDR games (HDR)** |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F3</kbd> | **Game (SDR)** — wider gamut |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F12</kbd> | Toggle automatic switching |
| <kbd>Ctrl</kbd>+<kbd>K</kbd> | Command palette (all actions) |
| <kbd>Ctrl</kbd>+<kbd>1</kbd>–<kbd>4</kbd> / <kbd>F5</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> | Switch view / check displays / close window |

Automatic switching watches one chosen display (ignoring cloaked windows on other virtual desktops). Rules evaluate top-to-bottom with switch/return delays (`3 s` / `20 s` defaults). Tray app assignments override general rules (*Keep while running* suppresses returning to the default profile while the window stays open and unminimized; another matching app in front still switches), and Jellyfin HDR playback takes priority over both (`http://` allowed on loopback; `https://` required for remote hosts).

### AI assistants (`--mcp`)

```json
{
  "mcpServers": {
    "colorway": {
      "command": "C:\\path\\to\\Colorway.exe",
      "args": ["--mcp"]
    }
  }
}
```

Exposes **8 bounded tools**: `get_status`, `get_display_info`, `list_profiles`, `apply_profile`, `set_auto_switch`, `pause_auto` (`0–480` min), `assign_app`, and `remove_assignment`. Raw DDC/CI writes and input switches are never exposed; window titles, program paths, EDID serials, and Jellyfin media titles are omitted or redacted.

## Known Limits & Hardware Caveats

- **NVIDIA R590+/R620 drivers (`-104`) & Windows MHC2 fallback:** On recent branches (bench-verified on Windows 11 Build `26300` / NVIDIA `32.0.16.2147` / `Dell AW3423DW`), `SetColorSpaceConversion` can return `-104 (NVAPI_NOT_SUPPORTED)` even in SDR or around HDR switches. Colorway preserves the real `Set: -104` error, falls back to the canonical `(12/12)` clear when disabling CSC, retries once after a `1.5 s` settle on HDR exit, excludes `-104` from the 3-strike CSC circuit breaker, and in `Auto (NVAPI → MHC2)` mode switches to Windows **MHC2** ICC v2.2 profiles (`lumi` + `MHC2` + `sf32` 1DLUT, A/B double-buffered slots in per-user WCS scope) when supported. A strict double-transform guard refuses MHC2 while NVAPI CSC is active or unreadable — if a stuck driver preset refuses to clear, one Windows reboot clears it so MHC2 takes over cleanly.
- **Opt-in input switching (`0x60`):** Disabled by default (`"AllowInputSwitch": false`). When enabled per monitor in `config.json`, only standard MCCS 2.2a video inputs (`0x01`, `0x03`, `0x0F`, `0x10`, `0x11`, `0x12`, `0x13`, `0x1B`, `0x1C`) are accepted. Power-off (`0xD6`) is always blocked.
- **Requirements:** Windows 11 for full functionality; NVIDIA GPU for NVAPI CSC (or any GPU/display reporting Windows MHC2 support for MHC2 ICC color); DDC/CI enabled in the monitor OSD for brightness, contrast, RGB, and six-axis controls; HDR display for HDR switching. Unsupported features degrade gracefully without blocking the rest.

## Command Line

```text
Colorway.exe                          Start the tray, or open the window if running
Colorway.exe --tray                   Start the tray without opening the window
Colorway.exe --open | --lab           Open Command Desk or Color Lab
Colorway.exe --status                 Print display states (read-only)
Colorway.exe --verify                 Check active profile (exit 0 = matches)
Colorway.exe --profiles               List configured profiles
Colorway.exe --displays               List displays + anonymized EDID/HDR metadata
Colorway.exe --probe                  Read-only capability scan (GPU, NVAPI, MHC2, EDID, DDC)
Colorway.exe --apply "<profile>"      Apply a profile
Colorway.exe --pause <0..480>         Pause auto switch for minutes (0 resumes)
Colorway.exe --input <key> <code>     Switch input (0x60, opt-in AllowInputSwitch)
Colorway.exe --safe-reset             Disable GPU color; clear active profile if all succeed
Colorway.exe --rule <exe> <path> <t>  Test which rule matches an app
Colorway.exe --scan <key>             Read all DDC/CI codes (read-only)
Colorway.exe --jellyfin               Poll Jellyfin once
Colorway.exe --mcp                    MCP server over stdio (8 tools)
Colorway.exe --help                   Full list (incl. --csc-*, --color-apply, --color-math, --demo)
```

Add `--json` to `--status`, `--verify`, `--profiles`, `--displays`, or `--probe`. Global options: `--config-dir <dir>` (ignored by `--demo`), `--out <file>`, and `--theme light|dark`. Demo-only options (`--demo [view] [scene]`): `--size <w>x<h>`, `--scroll <y>`, `--screenshot <png>`.

## Architecture & Security

```mermaid
flowchart LR
  Triggers["Apps & Jellyfin"] --> Tray["Win32 Tray"]
  MCP["MCP Client (8 tools)"] --> Pipe["Named Pipe"]
  GUI["egui Window"] <--> Pipe
  Pipe <--> Tray
  Tray --> Display["HDR / ICC / NVAPI / MHC2 / DDC"]
```

| Part | Windows interface |
|---|---|
| HDR & ACM | DisplayConfig (`SET_HDR_STATE`, `SET_WCG_STATE`, Type 15 / Type 9 fallback) |
| ICC & MHC2 color | Windows Color System (`mscms.dll`, per-user scope, A/B double-buffered MHC2 v2.2 ICC slots) |
| GPU color | NVIDIA NVAPI CSC (3×3 matrix, optional gamma LUTs, temporal dithering) with MHC2 fallback |
| Monitor settings | DDC/CI via `dxva2.dll` (exponential backoff `5 → 15 → 60 → 300 s`, configurable `DdcDelayMs`) |
| App & window events | `SetWinEventHook` + `DWMWA_CLOAKED` filtering |
| Display metadata | Clean-room EDID 1.4 / CTA-861.3 parser (checksum-validated, zero serials, zero `unsafe`) |
| Tray & UI | Plain Win32 tray + separate `egui` child process (memory freed on close) over local Named Pipe |

- **Local-only IPC:** Protected DACL (`user` / `SYSTEM` / `Admins`), `PIPE_REJECT_REMOTE_CLIENTS`, server-SID verification, single `2 s` client deadline, newline-only dispatch, `64 KiB` / `4 MiB` bounds, `nMaxInstances = 2`.
- **Hardened secrets & storage:** DPAPI CurrentUser keys wiped with volatile zeroing (including `String` spare capacity), HTTPS-only off-loopback Jellyfin with redirects blocked, `create_new` atomic writes, fail-closed `LockFileEx` rejecting reparse points, and control/BiDi log escaping. See [SECURITY.md](SECURITY.md) for the full trust model and [docs/DESIGN.md](docs/DESIGN.md) for UI/icon specs.

<details>
<summary><strong>Migrating from MonitorProfile</strong></summary>

Exit MonitorProfile first (tray menu → **Exit**), then replace `MonitorProfile.exe` with `Colorway.exe` or copy `config.json` and `state.json` beside it. Configurations from v4 onward migrate automatically with a backup kept; German default names convert to English once; pipe, mutex, and DPAPI key description remain compatible.

</details>

## License

[MIT](LICENSE)

<p align="center"><img src="assets/icon.svg" width="36" height="36" alt="Colorway"></p>

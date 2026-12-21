# Security Policy

## Scope & Trust Model

Colorway is a local Windows 11 desktop tool. It opens no listening network sockets, collects no telemetry, and requires no account.

- **Local IPC (`\\.\pipe\MonitorProfileIPC`):** Protected DACL restricted to the current Windows user, `SYSTEM`, and `Administrators`, with `PIPE_REJECT_REMOTE_CLIENTS`, `SECURITY_IDENTIFICATION`, and `nMaxInstances = 2`. Clients verify the pipe server's user SID before sending commands; the server enforces a single `2 s` deadline per connection, dispatches only newline-terminated commands, and bounds messages (`64 KiB` request / `4 MiB` reply). Client reads distinguish EOF from timeout/cap overflow.
- **Jellyfin & secret handling:** API keys are stored encrypted with Windows DPAPI (`CurrentUser` scope) and wiped from memory using volatile zeroing (including `String` spare capacity and failed UTF-8 decodes). Non-loopback servers must use `https://` (`http://` is permitted only on `127.0.0.1`, `::1`, or `localhost`). Malformed URLs (backslashes, unclosed IPv6 brackets, invalid ports, embedded credentials, query/fragment, control chars) are rejected, redirects are disabled (`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`, error propagated), requests have a `5 s` total deadline and `4 MiB` body cap, and `/Sessions` / `/Items` lookups are capped per poll.
- **System DLL loading:** `nvapi64.dll` and `mscms.dll` are loaded strictly with `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- **MCP (`Colorway.exe --mcp`):** Exposes 8 bounded tools (`get_status`, `get_display_info`, `list_profiles`, `apply_profile`, `set_auto_switch`, `pause_auto`, `assign_app`, `remove_assignment`) with `additionalProperties: false` and a `1 MiB` line cap. Raw DDC/CI VCP writes and input switches are never exposed; window titles, program paths, EDID serial numbers, and Jellyfin media titles are omitted or redacted.
- **DDC/CI writes & safety:** Default writes are restricted to an explicit VCP whitelist (`0x10`, `0x12`, `0x14`, `0x16`, `0x18`, `0x1A`, `0x59`–`0x5E`). Brightness (`0x10`) and profile DDC map writes are skipped if `read_vcp` fails; six-axis (`0x59`–`0x5E`) and low-level `write_vcp` clamp to the monitor's max only when known (falling back to `0..=255` clamping for six-axis). Input Source switching (`0x60`) is strictly opt-in per monitor (`AllowInputSwitch: true` in `config.json`, default `false`) and restricted to standard MCCS 2.2a video inputs (`0x01`, `0x03`, `0x0F`, `0x10`, `0x11`, `0x12`, `0x13`, `0x1B`, `0x1C`). Power-off (`0xD6`) and factory-reset codes are never permitted.
- **EDID, `--probe`, files & logs:** The clean-room EDID 1.4 / CTA-861.3 parser contains zero `unsafe` code and never reads or exposes serial bytes. `--probe` is strictly read-only (zero config/backup/lock/state/log writes, zero hardware writes, raw Windows `device_path` excluded from JSON via `#[serde(skip)]`); GPU discovery reads validated `Control\Video\{GUID}\XXXX` keys from `EnumDisplayDevicesW.DeviceKey`. Managed Windows MHC2 ICC profiles (`lumi` + `MHC2` + `sf32` 1DLUT) install only from randomized temp directories into per-user WCS scope with A/B slot rollback and a strict double-transform guard (refusing MHC2 when NVAPI CSC is active or unreadable). Registry EDID subkey segments reject `\`, `/`, and `..`. Config/state updates use exclusive `LockFileEx` locks (`LOCKFILE_FAIL_IMMEDIATELY`, bounded retry, `FILE_FLAG_OPEN_REPARSE_POINT`, fail-closed on reparse points or `metadata()` errors) and `create_new` atomic temp writes with `sync_all`. Logs escape control/BiDi characters, redact Jellyfin media titles, and rotate at `1 MiB`.
- **Binary distribution:** Release executables are intentionally unsigned (no paid code-signing certificate) and compiled with `--locked` dependencies in GitHub Actions. Verify downloaded binaries against `SHA256SUMS.txt` (`Get-FileHash Colorway.exe -Algorithm SHA256`).

## Emergency Recovery

If a GPU color preset or driver state makes a display unreadable, run:

```powershell
Colorway.exe --safe-reset
```

This disables GPU color conversion on all readable SDR displays and clears `active_profile` in `state.json` only when no display failed to reset (preserving `gpu_color` entries for any failed or skipped display). `config.json` is never modified.

## Reporting a Vulnerability

Please open a private security advisory on GitHub (`https://github.com/Nfinds/colorway/security/advisories`) or contact the maintainer privately before disclosing publicly.

# Security Policy

## Scope & Trust Model

Colorway is a local Windows 11 desktop tool. It opens no listening network sockets, collects no telemetry, and never requires an account.

- **Local IPC (`\\.\pipe\MonitorProfileIPC`):** Restricted with a protected DACL to the current Windows user, `SYSTEM`, and `Administrators`, with `PIPE_REJECT_REMOTE_CLIENTS` and `SECURITY_IDENTIFICATION`. Clients verify the pipe server's user SID before sending commands.
- **System DLL loading:** `nvapi64.dll` and `mscms.dll` are loaded strictly with `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- **MCP (`Colorway.exe --mcp`):** Exposes only profile/status/pause/anonymized-display actions (8 tools total). Raw DDC/CI VCP writes and input switches are never exposed; window titles, program paths, EDID serial numbers, and Jellyfin media titles are omitted or redacted.
- **DDC/CI writes:** Restricted by default to an explicit VCP whitelist (`0x10`, `0x12`, `0x14`, `0x16`, `0x18`, `0x1A`, `0x59`–`0x5E`). Input Source switching (`0x60`) is strictly opt-in per monitor (`AllowInputSwitch: true` in `config.json`, default `false`) and restricted to standard MCCS 2.2a video inputs (`0x01`, `0x03`, `0x0F`, `0x10`, `0x11`, `0x12`, `0x13`, `0x1B`, `0x1C`). Power-off (`0xD6`) is never permitted.
- **Logs & state:** Jellyfin media titles are redacted from `log.txt`. Cross-process `config.json` and `state.json` updates use exclusive lock files (`LockFileEx` with bounded retry, fail-closed) plus atomic temp-file writes with `sync_all`.

## Emergency Recovery

If a GPU color preset or driver issue makes a display unreadable:

```powershell
Colorway.exe --safe-reset
```

This disables GPU color conversion on all readable SDR displays and clears the active profile in `state.json` without modifying `config.json`.

## Reporting a Vulnerability

Please open a private security advisory on GitHub (`https://github.com/Nfinds/colorway/security/advisories`) or contact the maintainer privately before disclosing publicly.

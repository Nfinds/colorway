# Security Policy

## Scope & Trust Model

Colorway is a local Windows 11 desktop tool. It opens no listening network sockets, collects no telemetry, and never requires an account.

- **Local IPC (`\\.\pipe\MonitorProfileIPC`):** Restricted with a protected DACL to the current Windows user, `SYSTEM`, and `Administrators`, with `PIPE_REJECT_REMOTE_CLIENTS` and `SECURITY_IDENTIFICATION`. Clients verify the pipe server's user SID before sending commands.
- **System DLL loading:** `nvapi64.dll` and `mscms.dll` are loaded strictly with `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- **MCP (`Colorway.exe --mcp`):** Exposes only profile/status actions. Raw DDC/CI VCP writes are never exposed; window titles, program paths, and Jellyfin media titles are redacted.
- **DDC/CI writes:** Restricted to an explicit VCP whitelist (`0x10`, `0x12`, `0x14`, `0x16`, `0x18`, `0x1A`, `0x59`–`0x5E`).
- **Logs:** Jellyfin media titles are redacted from `log.txt`.

## Emergency Recovery

If a GPU color preset or driver issue makes a display unreadable:

```powershell
Colorway.exe --safe-reset
```

This disables GPU color conversion on all readable SDR displays and clears the active profile in `state.json` without modifying `config.json`.

## Reporting a Vulnerability

Please open a private security advisory on GitHub (`https://github.com/Nfinds/colorway/security/advisories`) or contact the maintainer privately before disclosing publicly.

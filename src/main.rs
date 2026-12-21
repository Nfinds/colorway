#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod assign;
mod autoswitch;
mod color_math;
mod config;
mod display;
mod dpapi;
mod edid;
mod engine;
mod ipc;
mod jellyfin;
mod mcp;
mod mhc2;
mod modesig;
mod nvapi;
mod tray;
mod ui;
mod winutil;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::CreateMutexW;

use crate::color_math::{
    build_matrix, format_matrix, gamut_to_native, mul_vec, ColorAdjust, Primaries, IDENTITY,
};
use crate::config::{init_log, log_msg, AppPaths};
use crate::engine::Engine;
use crate::jellyfin::JellyfinWatch;
use crate::ui::DashboardTab;

// Keeps the old product name: one tray at a time, also next to an older install.
const MUTEX_NAME: &str = r"Local\MonitorProfileTray";

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();

    let mut config_dir: Option<PathBuf> = None;
    let mut out_file: Option<PathBuf> = None;
    let mut json_out = false;
    let mut window = ui::Options::default();
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw_args.len() {
        let need_val = |flag: &str, idx: usize| -> String {
            if idx + 1 >= raw_args.len() {
                eprintln!("Missing value for {flag}");
                std::process::exit(2);
            }
            raw_args[idx + 1].clone()
        };
        if raw_args[i] == "--config-dir" {
            config_dir = Some(PathBuf::from(need_val("--config-dir", i)));
            i += 2;
        } else if raw_args[i] == "--out" {
            out_file = Some(PathBuf::from(need_val("--out", i)));
            i += 2;
        } else if raw_args[i] == "--json" {
            json_out = true;
            i += 1;
        } else if raw_args[i] == "--screenshot" {
            window.screenshot = Some(PathBuf::from(need_val("--screenshot", i)));
            i += 2;
        } else if raw_args[i] == "--theme" {
            let val = need_val("--theme", i);
            window.theme = ui::parse_theme(&val);
            i += 2;
        } else if raw_args[i] == "--scroll" {
            let val = need_val("--scroll", i);
            match val.parse::<f32>() {
                Ok(s) if s.is_finite() && (0.0..=1_000_000.0).contains(&s) => {
                    window.scroll = Some(s);
                }
                _ => {
                    eprintln!("Invalid --scroll value (expected 0..=1000000): {val}");
                    std::process::exit(2);
                }
            }
            i += 2;
        } else if raw_args[i] == "--size" {
            let val = need_val("--size", i);
            let parsed = val.split_once('x').and_then(|(w, h)| {
                let wf = w.parse::<f32>().ok()?;
                let hf = h.parse::<f32>().ok()?;
                (wf.is_finite()
                    && hf.is_finite()
                    && (320.0..=16384.0).contains(&wf)
                    && (320.0..=16384.0).contains(&hf))
                .then_some((wf, hf))
            });
            let Some(size) = parsed else {
                eprintln!("Invalid --size value (expected WxH in 320..=16384): {val}");
                std::process::exit(2);
            };
            window.size = Some(size);
            i += 2;
        } else {
            args.push(raw_args[i].clone());
            i += 1;
        }
    }

    // The demo comes first and always returns: no configuration, no log, no tray, whatever
    // else is on the command line.
    if let Some(at) = args.iter().position(|a| a == "--demo") {
        let view = args.get(at + 1).map_or("", String::as_str);
        let scene = args.get(at + 2).map_or("default", String::as_str);
        if let Err(e) = ui::run_demo(DashboardTab::from_arg(view), scene, window) {
            eprintln!("{e}");
            std::process::exit(2);
        }
        return;
    }

    let paths = AppPaths::from_override(config_dir.as_deref());
    init_log(&paths);

    // Log any unexpected panic cleanly to log.txt so crashes are never silent
    std::panic::set_hook(Box::new(|info| {
        log_msg(&format!("PANIC: {info}"));
    }));

    // On-demand modern Dashboard / Test Pattern child processes
    if let Some(first) = args.first().map(|s| s.as_str()) {
        match first {
            "--ui" => {
                let tab = args
                    .get(1)
                    .map(|s| DashboardTab::from_arg(s))
                    .unwrap_or(DashboardTab::Overview);
                let engine = Arc::new(Engine::new(paths));
                if let Err(e) = ui::run_dashboard(engine, tab, window) {
                    log_msg(&format!("UI error: {e}"));
                }
                return;
            }
            "--lab-ui" => {
                let engine = Arc::new(Engine::new(paths));
                if let Err(e) = ui::run_dashboard(engine, DashboardTab::Lab, window) {
                    log_msg(&format!("Color Lab error: {e}"));
                }
                return;
            }
            "--test-pattern" => {
                let gdi = args.get(1).map(|s| s.as_str()).unwrap_or("");
                if let Err(e) = ui::run_test_pattern(gdi) {
                    log_msg(&format!("Test pattern error: {e}"));
                }
                return;
            }
            // A pipe client for AI assistants; standard input and output carry the protocol.
            "--mcp" => {
                let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
                if let Err(e) = mcp::serve(input, output, ipc::request) {
                    log_msg(&format!("MCP server error: {e}"));
                }
                return;
            }
            "--status-ui" => {
                let engine = Arc::new(Engine::new(paths));
                if let Err(e) = ui::run_dashboard(engine, DashboardTab::Overview, window) {
                    log_msg(&format!("UI error: {e}"));
                }
                return;
            }
            "--jellyfin-ui" => {
                let engine = Arc::new(Engine::new(paths));
                if let Err(e) = ui::run_dashboard(engine, DashboardTab::Auto, window) {
                    log_msg(&format!("UI error: {e}"));
                }
                return;
            }
            "--learn-ui" => {
                let engine = Arc::new(Engine::new(paths));
                if let Err(e) = ui::run_dashboard(engine, DashboardTab::Tools, window) {
                    log_msg(&format!("UI error: {e}"));
                }
                return;
            }
            _ => {}
        }
    }

    let open_lab = args.iter().any(|a| a == "--lab");
    let open_dashboard = args.iter().any(|a| a == "--open");
    let is_tray_only = args.iter().any(|a| a == "--tray");
    let is_cli = args
        .first()
        .map(|a| a.starts_with('-') && a != "--tray" && a != "--lab" && a != "--open")
        .unwrap_or(false);

    if is_cli {
        let code = run_cli(&args, paths, out_file.as_deref(), json_out);
        std::process::exit(code);
    }

    // Single-instance Tray Daemon:
    // If already running, double-clicking the .exe opens the Dashboard (or Color Lab with --lab)!
    let mutex_w: Vec<u16> = MUTEX_NAME.encode_utf16().chain(Some(0)).collect();
    let mutex = unsafe { CreateMutexW(None, true, PCWSTR(mutex_w.as_ptr())).ok() };
    let already_running = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    if already_running {
        if open_lab {
            if ipc::send_command("open-lab").is_err() {
                ipc::signal_open_lab_event();
            }
        } else if !is_tray_only {
            let _ = ipc::send_command("open-ui");
        }
        if let Some(m) = mutex {
            unsafe {
                let _ = CloseHandle(m);
            }
        }
        return;
    }

    let start_tab = if open_lab {
        Some("lab")
    } else if open_dashboard {
        Some("overview")
    } else {
        None
    };

    let engine = Arc::new(Engine::new(paths));
    tray::run(engine, start_tab);

    if let Some(m) = mutex {
        unsafe {
            let _ = CloseHandle(m);
        }
    }
}

fn run_cli(
    args: &[String],
    paths: AppPaths,
    out_file: Option<&std::path::Path>,
    json_out: bool,
) -> i32 {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }

    let mut out = String::new();
    let mut code = 0;

    let cmd = args[0].as_str();
    match cmd {
        "--help" | "-h" => {
            // One literal per line: a `\` line continuation would eat the indentation.
            out.push_str(concat!(
                "Colorway\n",
                "\n",
                "Usage:\n",
                "  Colorway.exe                          Start the tray / open the window\n",
                "  Colorway.exe --tray                   Start the tray without opening the window\n",
                "  Colorway.exe --open                   Start the tray and show the window\n",
                "  Colorway.exe --lab                    Open the window in Color Lab\n",
                "  Colorway.exe --status                 Print the current state\n",
                "  Colorway.exe --verify                 Check the active profile\n",
                "  Colorway.exe --profiles               List configured profiles\n",
                "  Colorway.exe --displays               List displays and anonymized EDID metadata\n",
                "  Colorway.exe --probe                  Read-only capability scan (GPU, NVAPI, MHC2, EDID, DDC)\n",
                "  Colorway.exe --apply \"<profile>\"      Apply a profile\n",
                "  Colorway.exe --pause <0..480>         Pause auto switch for minutes (0 resumes)\n",
                "  Colorway.exe --input <key> <code>     Switch input (0x60, requires AllowInputSwitch)\n",
                "  Colorway.exe --rule <exe> <path> <t>  Test an auto switch rule\n",
                "  Colorway.exe --csc-get <key>          Read the GPU CSC state\n",
                "  Colorway.exe --csc-off <key>          Turn the GPU CSC off\n",
                "  Colorway.exe --csc-test <key> <sat> <sec> [gamut]\n",
                "  Colorway.exe --color-apply <key> <preset>\n",
                "  Colorway.exe --safe-reset             Disable GPU color and clear active profile\n",
                "  Colorway.exe --color-math             Self-test of the color math\n",
                "  Colorway.exe --jellyfin               Query Jellyfin once\n",
                "  Colorway.exe --scan <key>             Read all DDC codes\n",
                "  Colorway.exe --mcp                    MCP server for AI assistants (stdio)\n",
                "  Colorway.exe --demo [view] [scene]    Show the window with invented data\n",
                "\n",
                "<key> is a display's key from \"Monitors\" in config.json.\n",
                "\n",
                "Options:\n",
                "  --json               Print structured JSON (--status, --verify, --profiles, --displays, --probe)\n",
                "  --out <file>         Write the output to a file\n",
                "  --config-dir <dir>   Other folder for config.json/state.json\n",
                "  --theme light|dark   Window theme instead of the Windows setting\n",
                "  --screenshot <png>   With --demo: save the window as a picture and close\n",
                "  --size <w>x<h>       With --demo: window size\n",
                "  --scroll <y>         With --demo: scroll the view down first\n",
            ));
        }
        "--color-math" => {
            let engine = Engine::new(paths);
            let native = engine
                .displays()
                .first()
                .map(|d| d.effective_primaries())
                .unwrap_or_else(|| Primaries::new(0.690, 0.303, 0.238, 0.718, 0.146, 0.056));
            let m0 = build_matrix(
                &ColorAdjust {
                    gamut: 0.0,
                    ..Default::default()
                },
                native,
            );
            let r0 = gamut_to_native(native);
            let m1 = build_matrix(
                &ColorAdjust {
                    gamut: 1.0,
                    ..Default::default()
                },
                native,
            );
            let mut e0 = 0.0f64;
            let mut e1 = 0.0f64;
            let mut ew = 0.0f64;
            for i in 0..3 {
                for j in 0..3 {
                    e0 = e0.max((m0[i][j] - r0[i][j]).abs());
                    e1 = e1.max((m1[i][j] - IDENTITY[i][j]).abs());
                }
            }
            for a in [
                ColorAdjust {
                    gamut: 0.4,
                    saturation: 1.3,
                    hue: 10.0,
                    ..Default::default()
                },
                ColorAdjust {
                    gamut: 0.7,
                    ..Default::default()
                },
            ] {
                let w = mul_vec(&build_matrix(&a, native), [1.0, 1.0, 1.0]);
                for c in w {
                    ew = ew.max((c - 1.0).abs());
                }
            }
            out.push_str(&format!("t=0 = sRGB matrix: max. deviation {e0:.2E}\n"));
            out.push_str(&format!("t=1 = identity matrix: max. deviation {e1:.2E}\n"));
            out.push_str(&format!(
                "White stays white (saturation/hue/gamut): max. deviation {ew:.2E}\n"
            ));
            out.push_str(&format!("sRGB matrix: {}\n", format_matrix(&r0)));
            code = if e0 < 1e-9 && e1 < 1e-9 && ew < 1e-6 {
                0
            } else {
                1
            };
        }
        "--status" => {
            let engine = Engine::new(paths);
            if json_out {
                out.push_str(
                    &serde_json::to_string_pretty(&engine.status_json()).unwrap_or_default(),
                );
                out.push('\n');
            } else {
                out.push_str(&engine.status_text());
            }
        }
        "--profiles" => {
            let engine = Engine::new(paths);
            if json_out {
                out.push_str(
                    &serde_json::to_string_pretty(&engine.profiles_json()).unwrap_or_default(),
                );
                out.push('\n');
            } else if let Ok(cfg) = engine.config.read() {
                let active = engine.active_profile().map(|p| p.name);
                for p in &cfg.profiles {
                    let mark = if active.as_deref() == Some(p.name.as_str()) {
                        "*"
                    } else {
                        " "
                    };
                    let hk = p.hotkey.as_deref().unwrap_or("-");
                    out.push_str(&format!("{mark} {}  [{hk}]\n", p.name));
                }
            }
        }
        "--displays" => {
            let engine = Engine::new(paths);
            let data = engine.displays_json();
            if json_out {
                out.push_str(&serde_json::to_string_pretty(&data).unwrap_or_default());
                out.push('\n');
            } else if let Some(items) = data.get("displays").and_then(|v| v.as_array()) {
                for item in items {
                    let label = item["label"].as_str().unwrap_or("?");
                    let key = item["key"].as_str().unwrap_or("-");
                    let mode = item["color_mode"].as_str().unwrap_or("?");
                    let allow = item["allow_input_switch"].as_bool().unwrap_or(false);
                    let edid_status = item["edid"]["status"].as_str().unwrap_or("?");
                    let ver = item["edid"]["edid_version"].as_str().unwrap_or("-");
                    out.push_str(&format!(
                        "{label}  [key={key}]  {mode}  EDID {ver} ({edid_status})  input_switch={}\n",
                        if allow { "opt-in" } else { "off" }
                    ));
                    if let Some(warn) = item["edid"]["srgb_warning"].as_str() {
                        out.push_str(&format!("  Warning: {warn}\n"));
                    }
                    if let Some(nits) = item["edid"]["hdr"]["max_luminance_nits"].as_f64() {
                        out.push_str(&format!("  HDR max luminance: {nits:.0} cd/m^2\n"));
                    }
                }
            }
        }
        "--pause" => {
            let raw = args.get(1).map(String::as_str).unwrap_or("");
            let parsed = (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
                .then(|| raw.parse::<u64>().ok())
                .flatten();
            match parsed {
                Some(minutes) if minutes <= 480 => {
                    let cmd = actions::Action::PauseAuto { minutes }.command();
                    match ipc::request(&cmd) {
                        Ok(reply) => {
                            out.push_str(&reply);
                            out.push('\n');
                        }
                        Err(e) => {
                            out.push_str(&format!("{e}\n"));
                            code = 1;
                        }
                    }
                }
                _ => {
                    out.push_str("Usage: Colorway.exe --pause <0..480>\n");
                    code = 2;
                }
            }
        }
        "--input" => {
            let key = args.get(1).map(String::as_str).unwrap_or("");
            let code_arg = args.get(2).map(String::as_str).unwrap_or("");
            let Ok(vcp_val) = display::parse_hex_u8(code_arg) else {
                out.push_str("Usage: Colorway.exe --input <key> <hex-code>\n");
                out.push_str("Allowed: 0x01, 0x03, 0x0F, 0x10, 0x11, 0x12, 0x13, 0x1B, 0x1C\n");
                code = 2;
                return emit_cli(&out, out_file, code);
            };
            if display::input_source_label(vcp_val).is_none() {
                out.push_str(&format!(
                    "Input source 0x{vcp_val:02X} is not allowed. Allowed: 0x01, 0x03, 0x0F, 0x10, 0x11, 0x12, 0x13, 0x1B, 0x1C\n"
                ));
                code = 2;
                return emit_cli(&out, out_file, code);
            }
            let engine = Engine::new(paths);
            let disp = engine
                .displays()
                .into_iter()
                .find(|d| d.def.as_ref().map(|x| x.key == key).unwrap_or(false));
            match disp {
                None => {
                    out.push_str("Monitor not found\n");
                    code = 2;
                }
                Some(d) => {
                    let allowed = d.def.as_ref().is_some_and(|x| x.allow_input_switch);
                    if !allowed {
                        out.push_str(
                            "Input switching (0x60) is disabled for this monitor. Set \"AllowInputSwitch\": true in config.json to opt in.\n",
                        );
                        code = 2;
                    } else if let Some(sess) = d.open_ddc() {
                        match sess.set_input_source(vcp_val, allowed) {
                            Ok(()) => {
                                let label = display::input_source_label(vcp_val).unwrap_or("?");
                                out.push_str(&format!(
                                    "{}: switched input to 0x{vcp_val:02X} ({label})\n",
                                    d.label()
                                ));
                            }
                            Err(e) => {
                                out.push_str(&format!("{e}\n"));
                                code = 1;
                            }
                        }
                    } else {
                        out.push_str(&format!("{}: DDC/CI unavailable\n", d.label()));
                        code = 1;
                    }
                }
            }
        }
        "--verify" => {
            let engine = Engine::new(paths);
            if let Some(p) = engine.active_profile() {
                let diffs = engine.verify(&p);
                let ok = diffs.is_empty();
                if json_out {
                    out.push_str(
                        &serde_json::to_string_pretty(&serde_json::json!({
                            "active_profile": p.name,
                            "ok": ok,
                            "differences": diffs,
                        }))
                        .unwrap_or_default(),
                    );
                    out.push('\n');
                } else if ok {
                    out.push_str("OK\n");
                } else {
                    out.push_str(&diffs.join("\n"));
                    out.push('\n');
                }
                if !ok {
                    code = 1;
                }
            } else {
                if json_out {
                    out.push_str(
                        &serde_json::to_string_pretty(&serde_json::json!({
                            "active_profile": null,
                            "ok": false,
                            "error": "No active profile configured.",
                        }))
                        .unwrap_or_default(),
                    );
                    out.push('\n');
                } else {
                    out.push_str("No active profile configured.\n");
                }
                code = 2;
            }
        }
        "--apply" => {
            let engine = Engine::new(paths);
            let name = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let prof = engine
                .config
                .read()
                .ok()
                .and_then(|c| c.find_profile(name).cloned());
            match prof {
                None => {
                    let avail = engine
                        .config
                        .read()
                        .map(|c| {
                            c.profiles
                                .iter()
                                .map(|x| x.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default();
                    out.push_str(&format!("Profile not found. Available: {avail}\n"));
                    code = 2;
                }
                Some(p) => {
                    let rep = engine.apply(&p, false, "command line");
                    let _ = ipc::send_command("reload");
                    if rep.failed {
                        code = 1;
                    }
                    if rep.lines.is_empty() {
                        out.push_str("No change needed.\n");
                    } else {
                        out.push_str(&rep.lines.join("\n"));
                        out.push('\n');
                    }
                }
            }
        }
        "--rule" => {
            let engine = Engine::new(paths);
            let exe = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let path = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let title = args.get(3).map(|s| s.as_str()).unwrap_or("");
            if let Ok(cfg) = engine.config.read() {
                if let Some(r) = cfg.auto.rule_for(exe, path, title) {
                    out.push_str(&format!("{} → {}\n", r.name, r.profile));
                } else {
                    out.push_str(&format!(
                        "no rule → {}\n",
                        cfg.auto.default_profile.as_deref().unwrap_or("-")
                    ));
                }
            };
        }
        "--csc-get" | "--csc-off" | "--csc-test" => {
            let engine = Engine::new(paths);
            let key = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let disp = engine
                .displays()
                .into_iter()
                .find(|d| d.def.as_ref().map(|x| x.key == key).unwrap_or(false));
            match disp {
                None => {
                    out.push_str("Monitor not found\n");
                    code = 2;
                }
                Some(cd) => match nvapi::display_id(&cd.gdi_name) {
                    Err(e) => {
                        out.push_str(&format!("Error: {e}\n"));
                        code = 3;
                    }
                    Ok(id) => {
                        out.push_str(&format!("{}: NVAPI display ID 0x{id:08X}\n", cd.label()));
                        let (active_b, before) = nvapi::is_active(id);
                        out.push_str(&format!("  before: active={active_b} ({before})\n"));
                        if cmd == "--csc-off" {
                            let msg = match nvapi::disable(id) {
                                Ok(()) => "turned off".into(),
                                Err((_, e)) => {
                                    code = 1;
                                    e
                                }
                            };
                            out.push_str(&format!("  {msg}\n"));
                        } else if cmd == "--csc-test" {
                            let sat: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0.7);
                            let secs: u64 = args
                                .get(3)
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(10)
                                .clamp(1, 300);
                            let gamut: f64 =
                                args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0.0);
                            let adj = ColorAdjust {
                                gamut,
                                saturation: sat,
                                ..Default::default()
                            };
                            let m = Engine::matrix_for(&cd, &adj);
                            out.push_str(&format!("  Matrix: {}\n", format_matrix(&m)));
                            let res = match nvapi::apply(id, &m, Some(&adj)) {
                                Ok(()) => "set".into(),
                                Err((_, e)) => {
                                    code = 1;
                                    e
                                }
                            };
                            out.push_str(&format!("  {res}\n"));
                            let (active_a, after) = nvapi::is_active(id);
                            out.push_str(&format!("  after: active={active_a} ({after})\n"));
                            thread::sleep(Duration::from_secs(secs));
                            let back = match nvapi::disable(id) {
                                Ok(()) => "turned off".into(),
                                Err((_, e)) => {
                                    code = 1;
                                    e
                                }
                            };
                            out.push_str(&format!("  restored: {back}\n"));
                        }
                        let (active_n, now) = nvapi::is_active(id);
                        out.push_str(&format!("  now: active={active_n} ({now})\n"));
                    }
                },
            }
        }
        "--color-apply" => {
            let engine = Engine::new(paths);
            let key = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let preset_name = args.get(2).map(|s| s.as_str()).unwrap_or("");
            let disp = engine
                .displays()
                .into_iter()
                .find(|d| d.def.as_ref().map(|x| x.key == key).unwrap_or(false));
            let preset = engine
                .config
                .read()
                .ok()
                .and_then(|c| c.find_preset(preset_name).cloned());
            match (disp, preset) {
                (Some(cd), Some(cp)) => {
                    let rep = engine.apply_preset(&cd, &cp, true, false);
                    let _ = ipc::send_command("reload");
                    if rep.failed {
                        code = 1;
                    }
                    if rep.lines.is_empty() {
                        out.push_str("nothing changed\n");
                    } else {
                        out.push_str(&rep.lines.join("\n"));
                        out.push('\n');
                    }
                    if let Ok(cfg) = engine.config.read() {
                        out.push_str(&format!(
                            "{}: GPU color {}\n",
                            cd.label(),
                            engine.describe_gpu_color(&cd, &cfg)
                        ));
                    }
                }
                _ => {
                    let avail = engine
                        .config
                        .read()
                        .map(|c| {
                            c.color_presets
                                .iter()
                                .map(|x| x.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default();
                    out.push_str(&format!("Monitor or preset not found. Presets: {avail}\n"));
                    code = 2;
                }
            }
        }
        "--safe-reset" => {
            let engine = Engine::new(paths);
            let rep = engine.safe_reset();
            if rep.lines.is_empty() {
                out.push_str("GPU color already off\n");
            } else {
                out.push_str(&rep.lines.join("\n"));
                out.push('\n');
            }
            if rep.failed {
                code = 1;
            }
            let _ = ipc::send_command("reload");
        }
        "--jellyfin" => {
            let engine = Arc::new(Engine::new(paths));
            let eng = Arc::clone(&engine);
            let jf = JellyfinWatch::new(move || {
                eng.config
                    .read()
                    .map(|c| c.jellyfin.clone())
                    .unwrap_or_default()
            });
            out.push_str(&format!("Jellyfin: {}\n", jf.poll_once().text));
        }
        "--probe" => {
            let engine = Engine::for_read_only_probe(paths);
            if let Some(prob) = engine.config_problem() {
                eprintln!("Warning: {prob}");
            }
            let (gpus, probes) = engine.probe_displays();
            if json_out {
                let payload = serde_json::json!({
                    "gpus": gpus,
                    "displays": probes,
                });
                match serde_json::to_string_pretty(&payload) {
                    Ok(s) => out.push_str(&format!("{s}\n")),
                    Err(e) => {
                        eprintln!("Failed to serialize probe JSON: {e}");
                        code = 1;
                    }
                }
            } else {
                out.push_str("GPUs:\n");
                if gpus.is_empty() {
                    out.push_str("  (none detected)\n");
                }
                for g in &gpus {
                    let ver = g.driver_version.as_deref().unwrap_or("?");
                    let state = if g.active { "" } else { ", inactive" };
                    out.push_str(&format!(
                        "  {} — {} (driver {ver}{state})\n",
                        g.vendor, g.name
                    ));
                }
                if probes.is_empty() {
                    out.push_str("\n(no displays found)\n");
                }
                for p in &probes {
                    out.push('\n');
                    let cfg_key = p.key.as_deref().unwrap_or("unconfigured");
                    out.push_str(&format!(
                        "{} [{cfg_key}] ({}, target {})\n",
                        p.name, p.gdi_name, p.target_id
                    ));
                    let mhc2 = match &p.mhc2 {
                        Some(c) if c.supported => {
                            format!(
                                "yes ({} LUT, {}x{} matrix)",
                                c.lut_entries, c.matrix_rows, c.matrix_cols
                            )
                        }
                        Some(_) => "no".into(),
                        None => "unknown".into(),
                    };
                    out.push_str(&format!("  NVAPI CSC: {}   MHC2: {mhc2}\n", p.nvapi_status));
                    out.push_str(&format!(
                        "  Windows: {} · HDR cap={} · ACM cap={} · policy_limited={}\n",
                        p.mode, p.hdr_supported, p.wcg_supported, p.policy_limited
                    ));
                    let ver = p.edid.edid_version.as_deref().unwrap_or("-");
                    let ck = if p.edid.checksum_ok {
                        "OK"
                    } else {
                        p.edid.status
                    };
                    let nits = match &p.edid.hdr {
                        Some(h) => format!(
                            "Peak {} · Avg {} · Min {}",
                            h.max_luminance_nits
                                .map_or("—".into(), |v| format!("{v:.0} nits")),
                            h.max_frame_avg_nits
                                .map_or("—".into(), |v| format!("{v:.0} nits")),
                            h.min_luminance_nits
                                .map_or("—".into(), |v| format!("{v:.3} nits")),
                        ),
                        None => "no CTA-861.3 HDR block".into(),
                    };
                    out.push_str(&format!(
                        "  EDID: {ver} · {} blocks · checksum {ck} · {nits}\n",
                        p.edid.blocks
                    ));
                    let ddc = if p.ddc.cooling_down_secs > 0 {
                        format!("cooling down ({}s)", p.ddc.cooling_down_secs)
                    } else if p.ddc.responded {
                        let br = p
                            .ddc
                            .brightness
                            .map_or("n/a".into(), |(c, m)| format!("{c}/{m}"));
                        let ct = p
                            .ddc
                            .contrast
                            .map_or("n/a".into(), |(c, m)| format!("{c}/{m}"));
                        format!(
                            "yes (0x10={br}, 0x12={ct}, 6-axis={}/6)",
                            p.ddc.six_axis_codes.len()
                        )
                    } else {
                        "no response".into()
                    };
                    out.push_str(&format!("  DDC/CI: {ddc}\n"));
                    if let Some(w) = p.edid.srgb_warning {
                        out.push_str(&format!("  EDID note: {w}\n"));
                    }
                }
            }
        }
        "--scan" => {
            let engine = Engine::new(paths);
            let key = args.get(1).map(|s| s.as_str()).unwrap_or("");
            let disp = engine
                .displays()
                .into_iter()
                .find(|d| d.def.as_ref().map(|x| x.key == key).unwrap_or(false));
            match disp {
                None => {
                    out.push_str("Monitor not found\n");
                    code = 2;
                }
                Some(d) => {
                    for (c, (cur, max)) in d.scan_all_vcp() {
                        out.push_str(&format!("0x{c:02X}: {cur}/{max}\n"));
                    }
                }
            }
        }
        _ => {
            out.push_str("Unknown command. Use --help.\n");
            code = 2;
        }
    }

    emit_cli(&out, out_file, code)
}

fn emit_cli(out: &str, out_file: Option<&std::path::Path>, code: i32) -> i32 {
    if let Some(f) = out_file {
        if let Some(parent) = f.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        if let Err(e) = fs::write(f, out.as_bytes()) {
            eprintln!("Could not write output file: {e}");
            return 1;
        }
    } else {
        use std::io::Write;
        let _ = std::io::stdout().write_all(out.as_bytes());
    }
    code
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_demo_returns_before_anything_real_is_opened() {
        let source = include_str!("main.rs");
        let main = source.split("fn run_cli(").next().unwrap_or_default();
        let at = |word: &str| {
            main.find(word)
                .unwrap_or_else(|| panic!("{word} is missing"))
        };
        for word in [
            "AppPaths::from_override(",
            "init_log(",
            "Engine::new(",
            "CreateMutexW(None",
            "ipc::send_command(",
            "tray::run(",
        ] {
            assert!(
                at("ui::run_demo(") < at(word),
                "{word} comes before the demo"
            );
        }
    }
}

//! What the tray tells the window and AI assistants, and what they can ask it to do.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::assign;
use crate::config::AppConfig;
use crate::engine::Engine;

/// The app used last: not this program, not a window of the Windows shell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastApp {
    /// File name, e.g. `game.exe`.
    pub exe: String,
    pub path: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastSwitch {
    pub profile: String,
    pub at: DateTime<Local>,
    /// The words of "Last switch: …", see `autoswitch::SwitchReason`.
    pub reason: String,
}

/// What only the running tray knows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Live {
    pub last_app: Option<LastApp>,
    /// `None` until the first switch after the start.
    pub last_switch: Option<LastSwitch>,
    /// The app that keeps the active profile ("Keep while running"), if one does.
    pub held_by: Option<String>,
    /// Remaining temporary pause duration in seconds, if auto switch is paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_remaining_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub name: String,
    pub hotkey: Option<String>,
    pub hdr: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub app: String,
    pub profile: String,
    /// "Keep while running".
    pub hold: bool,
    pub profile_exists: bool,
}

/// The reply to the pipe command `snapshot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub active_profile: Option<String>,
    pub auto_switch: bool,
    pub default_profile: Option<String>,
    pub profiles: Vec<ProfileInfo>,
    pub assignments: Vec<Assignment>,
    pub live: Live,
}

pub fn snapshot(
    cfg: &AppConfig,
    active_profile: Option<String>,
    auto_switch: bool,
    live: Live,
) -> Snapshot {
    Snapshot {
        active_profile,
        auto_switch,
        default_profile: cfg
            .auto
            .default_profile
            .as_deref()
            .map(|n| cfg.profile_name(n)),
        profiles: cfg
            .profiles
            .iter()
            .map(|p| ProfileInfo {
                name: p.name.clone(),
                hotkey: p.hotkey.clone(),
                hdr: p.uses_hdr(),
            })
            .collect(),
        assignments: cfg
            .auto
            .rules
            .iter()
            .filter(|r| r.assigned)
            .map(|r| Assignment {
                app: r.name.clone(),
                profile: cfg.profile_name(&r.profile),
                hold: r.hold,
                profile_exists: cfg.find_profile(&r.profile).is_some(),
            })
            .collect(),
        live,
    }
}

/// Prefix of the pipe command that carries an `Action` as JSON.
const ACTION: &str = "action ";

/// Everything the palette and `--mcp` can change. There is no way to send raw monitor
/// commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Apply { profile: String },
    SetAuto { on: bool },
    PauseAuto { minutes: u64 },
    Assign { app: String, profile: String },
    Unassign { app: String },
    SetHold { app: String, on: bool },
}

impl Action {
    /// The pipe command that asks the tray to do this.
    pub fn command(&self) -> String {
        format!("{ACTION}{}", serde_json::json!(self))
    }

    /// `None` if `cmd` is another pipe command.
    pub fn from_command(cmd: &str) -> Option<Result<Self, String>> {
        let json = cmd.strip_prefix(ACTION)?;
        Some(serde_json::from_str(json).map_err(|e| format!("Invalid action: {e}")))
    }
}

/// What the window thread of the tray still has to do after `perform`.
#[derive(Debug, Clone, PartialEq)]
pub enum Followup {
    /// Apply this profile as a choice by hand.
    Apply(String),
    /// The auto switch was turned on or off.
    Auto(bool),
    /// Temporarily pause auto switch (`0` clears the pause).
    Pause(u64),
    /// The assignment of this app changed.
    Rules(String),
}

/// Checks `action` and saves what it changes. Returns the answer for the sender and what
/// is left to do. Nothing touches a monitor here.
pub fn perform(engine: &Engine, action: &Action) -> Result<(String, Followup), String> {
    match action {
        Action::Apply { profile } => {
            let cfg = engine.config.read().map_err(|_| "config lock poisoned")?;
            let name = match cfg.find_profile(profile) {
                Some(p) => p.name.clone(),
                None => return Err(assign::unknown_profile(&cfg, profile)),
            };
            Ok((format!("Switching to {name}."), Followup::Apply(name)))
        }
        Action::SetAuto { on } => {
            // Not saved means not changed, and the sender hears about it.
            engine
                .save_auto_enabled(*on)
                .map_err(|e| format!("Auto switch not changed: {e}"))?;
            let state = if *on { "on" } else { "off" };
            Ok((format!("Auto switch is {state}."), Followup::Auto(*on)))
        }
        Action::PauseAuto { minutes } => {
            if *minutes > 480 {
                return Err("minutes must be between 0 and 480.".into());
            }
            if *minutes == 0 {
                Ok(("Auto switch pause cleared.".into(), Followup::Pause(0)))
            } else {
                Ok((
                    format!("Auto switch paused for {minutes} minutes."),
                    Followup::Pause(*minutes),
                ))
            }
        }
        Action::Assign { app, profile } => {
            let done = engine.try_change_config(|cfg| {
                assign::assign(cfg, app, profile)?;
                let rule = assign::assigned_rule(cfg, app).ok_or("The rule was not added.")?;
                Ok(format!("{app} now uses {}.", rule.profile))
            })?;
            Ok((done, Followup::Rules(app.clone())))
        }
        Action::Unassign { app } => {
            engine.try_change_config(|cfg| assign::unassign(cfg, app))?;
            let done = format!("Removed the assignment for {app}.");
            Ok((done, Followup::Rules(app.clone())))
        }
        Action::SetHold { app, on } => {
            engine.try_change_config(|cfg| assign::set_hold(cfg, app, *on))?;
            let done = if *on {
                format!("{app} keeps its profile while it is running.")
            } else {
                format!("{app} no longer keeps its profile.")
            };
            Ok((done, Followup::Rules(app.clone())))
        }
    }
}

/// An entry of the command palette for the actions shared with `--mcp`.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub label: String,
    /// `Err`: why it is not possible now.
    pub run: Result<Action, &'static str>,
}

/// The shared palette entries, in the order of the palette. Without a tray, build the
/// snapshot from the configuration; the app used last is unknown then.
pub fn palette(snap: &Snapshot, tray_running: bool) -> Vec<Entry> {
    let entry = |label: String, run| Entry { label, run };
    let mut entries: Vec<Entry> = snap
        .profiles
        .iter()
        .map(|p| {
            let profile = p.name.clone();
            entry(
                format!("Switch to {profile}"),
                Ok(Action::Apply { profile }),
            )
        })
        .collect();
    let on = !snap.auto_switch;
    let word = if on { "on" } else { "off" };
    entries.push(entry(
        format!("Turn auto switch {word}"),
        Ok(Action::SetAuto { on }),
    ));

    let app = snap.live.last_app.as_ref().filter(|_| tray_running);
    let name = app.map_or("app", |a| a.exe.as_str());
    let blocked = match app {
        _ if !tray_running => Some("Tray not running"),
        None => Some("No app seen yet"),
        Some(a) => assign::not_assignable(&a.exe).map(|_| "This app cannot be assigned"),
    };
    if let Some(why) = blocked {
        entries.push(entry(format!("Assign {name} to a profile"), Err(why)));
    } else {
        entries.extend(snap.profiles.iter().map(|p| {
            let run = Action::Assign {
                app: name.to_string(),
                profile: p.name.clone(),
            };
            entry(format!("Assign {name} to {}", p.name), Ok(run))
        }));
    }
    let current = snap
        .assignments
        .iter()
        .find(|a| app.is_some() && a.app.eq_ignore_ascii_case(name));
    let missing = blocked.unwrap_or("Not assigned");
    let remove = current.map(|_| Action::Unassign {
        app: name.to_string(),
    });
    entries.push(entry(
        format!("Remove assignment for {name}"),
        remove.ok_or(missing),
    ));
    let keeping = current.is_some_and(|a| a.hold);
    let hold = current.map(|_| Action::SetHold {
        app: name.to_string(),
        on: !keeping,
    });
    let label = if keeping {
        format!("Stop keeping {name}’s profile")
    } else {
        format!("Keep {name}’s profile while running")
    };
    entries.push(entry(label, hold.ok_or(missing)));
    entries
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Text,
    Flag,
    Integer,
}

pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub about: &'static str,
}

/// A tool of `--mcp`.
pub struct Tool {
    pub name: &'static str,
    pub about: &'static str,
    /// All of them are required.
    pub params: &'static [Param],
    pub read_only: bool,
}

const PROFILE: Param = Param {
    name: "profile",
    kind: Kind::Text,
    about: "Profile name exactly as list_profiles returns it",
};
const APP: Param = Param {
    name: "app",
    kind: Kind::Text,
    about: "File name of the program, for example game.exe",
};

pub const TOOLS: [Tool; 8] = [
    Tool {
        name: "get_status",
        about: "Active profile, auto switch, app assignments, last switch and the state of the displays",
        params: &[],
        read_only: true,
    },
    Tool {
        name: "get_display_info",
        about: "Anonymized EDID primaries, checksum status and CTA-861.3 HDR metadata (no serial numbers)",
        params: &[],
        read_only: true,
    },
    Tool {
        name: "list_profiles",
        about: "The profiles that can be applied",
        params: &[],
        read_only: true,
    },
    Tool {
        name: "apply_profile",
        about: "Switch to a profile. This changes the settings of the monitors",
        params: &[PROFILE],
        read_only: false,
    },
    Tool {
        name: "set_auto_switch",
        about: "Turn the automatic profile switching on or off",
        params: &[Param {
            name: "enabled",
            kind: Kind::Flag,
            about: "true turns it on",
        }],
        read_only: false,
    },
    Tool {
        name: "pause_auto",
        about: "Temporarily pause automatic profile switching (0 clears pause, max 480 minutes)",
        params: &[Param {
            name: "minutes",
            kind: Kind::Integer,
            about: "Minutes to pause (0..=480)",
        }],
        read_only: false,
    },
    Tool {
        name: "assign_app",
        about: "Use a profile whenever this program is in front",
        params: &[APP, PROFILE],
        read_only: false,
    },
    Tool {
        name: "remove_assignment",
        about: "Remove the profile assignment of a program",
        params: &[APP],
        read_only: false,
    },
];

/// What a tool call asks for.
#[derive(Debug, PartialEq)]
pub enum Request {
    Status,
    DisplayInfo,
    Profiles,
    Do(Action),
}

/// Missing, unknown and wrongly typed arguments are errors; nothing is filled in.
pub fn tool_request(tool: &Tool, args: &Map<String, Value>) -> Result<Request, String> {
    if let Some(extra) = args
        .keys()
        .find(|k| !tool.params.iter().any(|p| p.name == **k))
    {
        return Err(format!("{}: unknown argument \"{extra}\".", tool.name));
    }
    for p in tool.params {
        let fits = match (p.kind, args.get(p.name)) {
            (_, None) => return Err(format!("{}: \"{}\" is missing.", tool.name, p.name)),
            (Kind::Text, Some(v)) => v.as_str().is_some_and(|s| !s.is_empty()),
            (Kind::Flag, Some(v)) => v.is_boolean(),
            (Kind::Integer, Some(v)) => v.as_u64().is_some(),
        };
        if !fits {
            let kind = match p.kind {
                Kind::Text => "a non-empty string",
                Kind::Flag => "true or false",
                Kind::Integer => "a non-negative integer",
            };
            return Err(format!("{}: \"{}\" must be {kind}.", tool.name, p.name));
        }
    }
    let text = |name: &str| {
        args.get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(match tool.name {
        "get_status" => Request::Status,
        "get_display_info" => Request::DisplayInfo,
        "list_profiles" => Request::Profiles,
        "apply_profile" => Request::Do(Action::Apply {
            profile: text("profile"),
        }),
        "set_auto_switch" => Request::Do(Action::SetAuto {
            on: args.get("enabled") == Some(&Value::Bool(true)),
        }),
        "pause_auto" => {
            let minutes = args.get("minutes").and_then(Value::as_u64).unwrap_or(0);
            if minutes > 480 {
                return Err("pause_auto: \"minutes\" must be between 0 and 480.".into());
            }
            Request::Do(Action::PauseAuto { minutes })
        }
        "assign_app" => Request::Do(Action::Assign {
            app: text("app"),
            profile: text("profile"),
        }),
        "remove_assignment" => Request::Do(Action::Unassign { app: text("app") }),
        other => return Err(format!("Unknown tool: {other}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assign::assign;
    use crate::config::{AppPaths, MonitorSettings, PROFILE_DESKTOP, PROFILE_HDR, PROFILE_VIVID};
    use serde_json::json;

    /// An engine on a configuration file in its own temporary folder.
    fn engine(name: &str) -> Engine {
        let dir = std::env::temp_dir().join(format!("mp-test-{name}-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = std::fs::remove_dir_all(&paths.dir);
        let cfg = AppConfig::default_with_monitors(Vec::new());
        paths.save_config(&cfg).unwrap();
        Engine::for_test(paths, cfg)
    }

    fn assigned(engine: &Engine) -> Option<(String, bool)> {
        let saved = engine.paths.current_config().unwrap().unwrap();
        assign::assigned_rule(&saved, "game.exe").map(|r| (r.profile.clone(), r.hold))
    }

    #[test]
    fn every_action_survives_the_pipe_and_nothing_else_is_one() {
        for action in [
            Action::Apply {
                profile: "A \"b\"\nc".into(),
            },
            Action::SetAuto { on: false },
            Action::PauseAuto { minutes: 30 },
            Action::Assign {
                app: "game.exe".into(),
                profile: PROFILE_HDR.into(),
            },
            Action::Unassign {
                app: "game.exe".into(),
            },
            Action::SetHold {
                app: "game.exe".into(),
                on: true,
            },
        ] {
            let command = action.command();
            assert!(!command.contains('\n'));
            assert_eq!(Action::from_command(&command), Some(Ok(action)));
        }
        assert_eq!(Action::from_command("reload"), None);
        for bad in [
            "action {}",
            r#"action {"action":"write_vcp","code":16}"#,
            r#"action {"action":"set_auto"}"#,
            r#"action {"action":"set_auto","on":"yes"}"#,
            r#"action {"action":"set_auto","on":true,"x":1}"#,
        ] {
            assert!(Action::from_command(bad).unwrap().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_tray_checks_and_saves_what_an_action_changes() {
        let engine = engine("actions");
        let run = |a: Action| perform(&engine, &a);
        let app = || "game.exe".to_string();

        let (_, next) = run(Action::Assign {
            app: app(),
            profile: PROFILE_VIVID.into(),
        })
        .unwrap();
        assert_eq!(next, Followup::Rules(app()));
        assert_eq!(assigned(&engine), Some((PROFILE_VIVID.into(), false)));
        run(Action::SetHold {
            app: app(),
            on: true,
        })
        .unwrap();
        assert_eq!(assigned(&engine), Some((PROFILE_VIVID.into(), true)));
        run(Action::Unassign { app: app() }).unwrap();
        assert_eq!(assigned(&engine), None);
        assert!(run(Action::Unassign { app: app() }).is_err());

        let (_, next) = run(Action::Apply {
            profile: PROFILE_HDR.into(),
        })
        .unwrap();
        assert_eq!(next, Followup::Apply(PROFILE_HDR.into()));
        let error = run(Action::Apply {
            profile: "Nope".into(),
        })
        .unwrap_err();
        assert!(error.contains("Nope") && error.contains(PROFILE_HDR));

        let (_, next) = run(Action::PauseAuto { minutes: 45 }).unwrap();
        assert_eq!(next, Followup::Pause(45));
        let (_, next) = run(Action::PauseAuto { minutes: 0 }).unwrap();
        assert_eq!(next, Followup::Pause(0));
        assert!(run(Action::PauseAuto { minutes: 481 }).is_err());

        run(Action::SetAuto { on: false }).unwrap();
        assert!(!engine.auto_enabled());
        let (_, next) = run(Action::SetAuto { on: true }).unwrap();
        assert_eq!(next, Followup::Auto(true));
        assert!(engine.auto_enabled());
        let _ = std::fs::remove_dir_all(&engine.paths.dir);
    }

    #[test]
    fn a_change_that_cannot_be_written_is_reported_and_not_done() {
        let engine = engine("actions-blocked");
        // A folder in the place of a file can neither be read nor written.
        for file in [engine.paths.state(), engine.paths.config()] {
            let _ = std::fs::remove_file(&file);
            std::fs::create_dir_all(&file).unwrap();
        }
        let error = perform(&engine, &Action::SetAuto { on: false }).unwrap_err();
        assert!(error.starts_with("Auto switch not changed:"), "{error}");
        assert!(engine.auto_enabled());

        let assign = Action::Assign {
            app: "game.exe".into(),
            profile: PROFILE_VIVID.into(),
        };
        assert!(perform(&engine, &assign).is_err());
        let cfg = engine.config.read().unwrap();
        assert!(assign::assigned_rule(&cfg, "game.exe").is_none());
        drop(cfg);
        let _ = std::fs::remove_dir_all(&engine.paths.dir);
    }

    #[test]
    fn an_assignment_never_replaces_a_config_that_became_unusable() {
        let engine = engine("actions-unusable");
        let assign = Action::Assign {
            app: "game.exe".into(),
            profile: PROFILE_VIVID.into(),
        };
        let file = engine.paths.config();
        for unusable in ["{ \"Version\": ", "{ \"Version\": 3 }"] {
            std::fs::write(&file, unusable).unwrap();
            let error = perform(&engine, &assign).unwrap_err();
            assert!(error.contains("config.json"), "{error}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), unusable);
        }

        // Held by another program.
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file)
                .unwrap()
        };
        let error = perform(&engine, &assign).unwrap_err();
        assert!(error.contains("cannot be read"), "{error}");
        drop(lock);
        let cfg = engine.config.read().unwrap().clone();
        assert!(assign::assigned_rule(&cfg, "game.exe").is_none());

        // Without a file there is nothing to lose: what is in memory is saved.
        std::fs::remove_file(&file).unwrap();
        perform(&engine, &assign).unwrap();
        assert_eq!(assigned(&engine), Some((PROFILE_VIVID.into(), false)));
        let _ = std::fs::remove_dir_all(&engine.paths.dir);
    }

    #[test]
    fn an_old_profile_name_from_outside_means_the_profile_that_replaced_it() {
        let engine = engine("actions-old-name");
        let old = || "Spiel (SDR)".to_string();
        let (_, next) = perform(&engine, &Action::Apply { profile: old() }).unwrap();
        assert_eq!(next, Followup::Apply(PROFILE_VIVID.into()));
        let assign = Action::Assign {
            app: "game.exe".into(),
            profile: old(),
        };
        perform(&engine, &assign).unwrap();
        assert_eq!(assigned(&engine), Some((PROFILE_VIVID.into(), false)));
        let _ = std::fs::remove_dir_all(&engine.paths.dir);
    }

    fn call(name: &str, args: Value) -> Result<Request, String> {
        let tool = TOOLS.iter().find(|t| t.name == name).unwrap();
        tool_request(tool, args.as_object().unwrap())
    }

    #[test]
    fn every_tool_turns_into_a_request() {
        assert_eq!(call("get_status", json!({})), Ok(Request::Status));
        assert_eq!(
            call("get_display_info", json!({})),
            Ok(Request::DisplayInfo)
        );
        assert_eq!(call("list_profiles", json!({})), Ok(Request::Profiles));
        assert_eq!(
            call("set_auto_switch", json!({"enabled": false})),
            Ok(Request::Do(Action::SetAuto { on: false }))
        );
        assert_eq!(
            call("pause_auto", json!({"minutes": 30})),
            Ok(Request::Do(Action::PauseAuto { minutes: 30 }))
        );
        assert_eq!(
            call("pause_auto", json!({"minutes": 0})),
            Ok(Request::Do(Action::PauseAuto { minutes: 0 }))
        );
        assert_eq!(
            call("pause_auto", json!({"minutes": 480})),
            Ok(Request::Do(Action::PauseAuto { minutes: 480 }))
        );
        assert_eq!(
            call("assign_app", json!({"app": "a.exe", "profile": "P"})),
            Ok(Request::Do(Action::Assign {
                app: "a.exe".into(),
                profile: "P".into()
            }))
        );
        assert!(matches!(
            call("apply_profile", json!({"profile": "P"})),
            Ok(Request::Do(Action::Apply { .. }))
        ));
        assert!(matches!(
            call("remove_assignment", json!({"app": "a.exe"})),
            Ok(Request::Do(Action::Unassign { .. }))
        ));
    }

    #[test]
    fn a_wrong_argument_is_an_error_and_never_a_default() {
        for (name, args) in [
            ("set_auto_switch", json!({})),
            ("set_auto_switch", json!({"enabled": "true"})),
            ("set_auto_switch", json!({"enabled": null})),
            ("apply_profile", json!({"profile": ""})),
            ("apply_profile", json!({"profile": 1})),
            ("apply_profile", json!({"Profile": "P"})),
            ("assign_app", json!({"app": "a.exe"})),
            ("pause_auto", json!({})),
            ("pause_auto", json!({"minutes": 481})),
            ("pause_auto", json!({"minutes": -1})),
            ("pause_auto", json!({"minutes": "30"})),
            ("get_status", json!({"verbose": true})),
        ] {
            assert!(call(name, args.clone()).is_err(), "{name} {args}");
        }
    }

    fn shown(entries: &[Entry]) -> Vec<(&str, Option<&str>)> {
        entries
            .iter()
            .map(|e| (e.label.as_str(), e.run.as_ref().err().copied()))
            .collect()
    }

    #[test]
    fn the_palette_lists_what_is_not_possible_with_its_reason() {
        let mut cfg = AppConfig::default_with_monitors(Vec::new());
        let snap = |cfg: &AppConfig, app: Option<&str>| {
            let last_app = app.map(|exe| LastApp {
                exe: exe.into(),
                path: String::new(),
                title: String::new(),
            });
            let live = Live {
                last_app,
                ..Default::default()
            };
            snapshot(cfg, None, true, live)
        };
        let tail = |s: &Snapshot, tray| {
            let all = palette(s, tray);
            all[s.profiles.len() + 1..].to_vec()
        };

        let first = palette(&snap(&cfg, None), false);
        assert_eq!(first[0].label, format!("Switch to {PROFILE_DESKTOP}"));
        assert_eq!(first[3].label, "Turn auto switch off");
        assert_eq!(first[3].run, Ok(Action::SetAuto { on: false }));
        for (tray, app, why) in [
            (false, Some("game.exe"), "Tray not running"),
            (true, None, "No app seen yet"),
            (true, Some("chrome.exe"), "This app cannot be assigned"),
        ] {
            let rows = tail(&snap(&cfg, app), tray);
            assert!(rows.iter().all(|e| e.run == Err(why)), "{why}");
        }

        let free = tail(&snap(&cfg, Some("game.exe")), true);
        assert_eq!(free.len(), 5);
        assert_eq!(
            shown(&free[3..]),
            [
                ("Remove assignment for game.exe", Some("Not assigned")),
                (
                    "Keep game.exe’s profile while running",
                    Some("Not assigned")
                ),
            ]
        );

        assign(&mut cfg, "game.exe", PROFILE_VIVID).unwrap();
        assign::set_hold(&mut cfg, "game.exe", true).unwrap();
        let taken = tail(&snap(&cfg, Some("GAME.exe")), true);
        assert_eq!(
            taken[3].run,
            Ok(Action::Unassign {
                app: "GAME.exe".into()
            })
        );
        assert_eq!(taken[4].label, "Stop keeping GAME.exe’s profile");
        assert_eq!(
            taken[4].run,
            Ok(Action::SetHold {
                app: "GAME.exe".into(),
                on: false
            })
        );
    }

    #[test]
    fn a_snapshot_names_the_profiles_that_old_references_mean() {
        let mut cfg = AppConfig::default_with_monitors(Vec::new());
        assign(&mut cfg, "game.exe", PROFILE_VIVID).unwrap();
        cfg.auto.rules[0].profile = "Spiel (SDR)".into();
        cfg.auto.default_profile = Some("Spiel (SDR)".into());
        let snap = snapshot(&cfg, None, true, Live::default());
        assert_eq!(snap.default_profile.as_deref(), Some(PROFILE_VIVID));
        assert_eq!(snap.assignments[0].profile, PROFILE_VIVID);
        assert!(snap.assignments[0].profile_exists);
    }

    #[test]
    fn a_snapshot_survives_the_pipe() {
        let mut cfg = AppConfig::default_with_monitors(Vec::new());
        let hdr = MonitorSettings {
            hdr: Some(true),
            ..Default::default()
        };
        cfg.profiles[2].settings.insert("a".into(), hdr);
        assign(&mut cfg, "game.exe", PROFILE_HDR).unwrap();
        assign(&mut cfg, "old.exe", PROFILE_DESKTOP).unwrap();
        cfg.auto.rules[0].profile = "Gone".into();
        let live = Live {
            last_app: Some(LastApp {
                exe: "game.exe".into(),
                path: r"X:\g\game.exe".into(),
                title: "Level “1”\nline".into(),
            }),
            last_switch: Some(LastSwitch {
                profile: PROFILE_HDR.into(),
                at: Local::now(),
                reason: "hotkey".into(),
            }),
            held_by: Some("game.exe".into()),
            paused_remaining_secs: Some(900),
        };
        let sent = snapshot(&cfg, Some(PROFILE_DESKTOP.into()), true, live);
        let wire = serde_json::to_string(&sent).unwrap();
        assert!(!wire.contains('\n'));
        assert_eq!(serde_json::from_str::<Snapshot>(&wire).unwrap(), sent);

        let apps: Vec<(&str, bool)> = sent
            .assignments
            .iter()
            .map(|a| (a.app.as_str(), a.profile_exists))
            .collect();
        assert_eq!(apps, [("old.exe", false), ("game.exe", true)]);
        assert_eq!(sent.profiles.len(), 3);
        assert!(sent.profiles.iter().any(|p| p.name == PROFILE_HDR && p.hdr));
    }
}

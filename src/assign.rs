//! "Assign this app to a profile": rules with `Assigned` set, one per app file name.
//! The functions change a configuration in memory; save it with `Engine::try_change_config`.

use crate::config::{AppConfig, AutoRule};

/// A browser shows many kinds of content, so its profile cannot follow from the app.
const BROWSERS: [&str; 13] = [
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "chromium.exe",
    "iexplore.exe",
    "librewolf.exe",
    "waterfox.exe",
    "floorp.exe",
    "zen.exe",
    "arc.exe",
];

/// Start, Search and this program: the automatic never looks at their windows.
/// The former exe name stays, because an older install may still run.
const NEVER_WATCHED: [&str; 5] = [
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "SearchApp.exe",
    "Colorway.exe",
    "MonitorProfile.exe",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NotAssignable {
    Browser,
    Explorer,
    StoreHost,
    NeverWatched,
}

impl NotAssignable {
    pub fn message(self, app: &str) -> String {
        match self {
            Self::Browser => format!(
                "{app} is a browser. It shows many kinds of content, so it cannot be \
                 assigned as a whole."
            ),
            Self::Explorer => {
                "File Explorer cannot be assigned. Switch to another app first.".into()
            }
            Self::StoreHost => {
                "This Store app runs inside a shared Windows host, so it cannot be assigned.".into()
            }
            Self::NeverWatched => {
                format!("{app} is not watched by the auto switch, so it cannot be assigned.")
            }
        }
    }
}

pub fn not_assignable(app: &str) -> Option<NotAssignable> {
    let is = |name: &str| app.eq_ignore_ascii_case(name);
    if BROWSERS.iter().any(|b| is(b)) {
        Some(NotAssignable::Browser)
    } else if is("explorer.exe") {
        Some(NotAssignable::Explorer)
    } else if is("ApplicationFrameHost.exe") {
        Some(NotAssignable::StoreHost)
    } else if NEVER_WATCHED.iter().any(|n| is(n)) {
        Some(NotAssignable::NeverWatched)
    } else {
        None
    }
}

pub fn unknown_profile(cfg: &AppConfig, name: &str) -> String {
    let names: Vec<&str> = cfg.profiles.iter().map(|p| p.name.as_str()).collect();
    format!("Unknown profile \"{name}\". Profiles: {}", names.join(", "))
}

/// An app is given by its file name, e.g. `game.exe`.
fn check_name(app: &str) -> Result<(), String> {
    let bad = |c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c);
    let ok = app.len() > 4
        && app.len() <= 255
        && app.trim() == app
        && !app.chars().any(bad)
        && app.to_ascii_lowercase().ends_with(".exe");
    if ok {
        Ok(())
    } else {
        Err(format!(
            "\"{app}\" is not a program file name such as game.exe."
        ))
    }
}

fn is_assignment_of(rule: &AutoRule, app: &str) -> bool {
    rule.assigned && rule.processes.iter().any(|p| p.eq_ignore_ascii_case(app))
}

pub fn assigned_rule<'a>(cfg: &'a AppConfig, app: &str) -> Option<&'a AutoRule> {
    cfg.auto.rules.iter().find(|r| is_assignment_of(r, app))
}

/// The general (not assigned) rule that matches today; an assignment would go before it.
pub fn general_rule<'a>(
    cfg: &'a AppConfig,
    exe: &str,
    path: &str,
    title: &str,
) -> Option<&'a AutoRule> {
    cfg.auto
        .rules
        .iter()
        .find(|r| !r.assigned && r.matches(exe, path, title))
}

const MAX_ASSIGNED_RULES: usize = 256;

/// Gives `app` a profile, before all general rules. Returns the assignment it had before,
/// for an undo. `Keep while running` stays as it was.
pub fn assign(cfg: &mut AppConfig, app: &str, profile: &str) -> Result<Option<AutoRule>, String> {
    check_name(app)?;
    if let Some(why) = not_assignable(app) {
        return Err(why.message(app));
    }
    let Some(profile) = cfg.find_profile(profile).map(|p| p.name.clone()) else {
        return Err(unknown_profile(cfg, profile));
    };
    let rules = &mut cfg.auto.rules;
    let at = rules.iter().position(|r| is_assignment_of(r, app));
    if at.is_none() && rules.iter().filter(|r| r.assigned).count() >= MAX_ASSIGNED_RULES {
        return Err(format!(
            "Too many app assignments (limit {MAX_ASSIGNED_RULES}). Remove one first."
        ));
    }
    let previous = at.map(|i| rules[i].clone());
    let rule = AutoRule {
        name: app.to_string(),
        profile,
        processes: vec![app.to_string()],
        assigned: true,
        hold: previous.as_ref().is_some_and(|r| r.hold),
        ..Default::default()
    };
    match at {
        // Keeps its place in the list, unless a general rule stands before it.
        Some(i) if rules[..i].iter().all(|r| r.assigned) => rules[i] = rule,
        _ => {
            if let Some(i) = at {
                rules.remove(i);
            }
            rules.insert(0, rule);
        }
    }
    Ok(previous)
}

/// Removes the assignment of `app` and returns it, for an undo.
pub fn unassign(cfg: &mut AppConfig, app: &str) -> Result<AutoRule, String> {
    let Some(removed) = assigned_rule(cfg, app).cloned() else {
        return Err(format!("{app} has no assignment."));
    };
    cfg.auto.rules.retain(|r| !is_assignment_of(r, app));
    Ok(removed)
}

/// "Keep while running" of an assigned app.
pub fn set_hold(cfg: &mut AppConfig, app: &str, on: bool) -> Result<(), String> {
    let rule = cfg
        .auto
        .rules
        .iter_mut()
        .find(|r| is_assignment_of(r, app))
        .ok_or_else(|| format!("{app} has no assignment."))?;
    rule.hold = on;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PROFILE_DESKTOP, PROFILE_HDR, PROFILE_VIVID};

    fn config() -> AppConfig {
        AppConfig::default_with_monitors(Vec::new())
    }

    fn assigned_names(cfg: &AppConfig) -> Vec<&str> {
        cfg.auto
            .rules
            .iter()
            .filter(|r| r.assigned)
            .map(|r| r.name.as_str())
            .collect()
    }

    #[test]
    fn an_assignment_wins_over_the_general_rules() {
        let mut cfg = config();
        let steam = r"X:\steamapps\common\g\game.exe";
        assert_eq!(
            general_rule(&cfg, "game.exe", steam, "").map(|r| r.name.as_str()),
            Some("Games")
        );
        assert_eq!(assign(&mut cfg, "game.exe", PROFILE_HDR), Ok(None));

        let rule = &cfg.auto.rules[0];
        assert!(rule.assigned && !rule.hold);
        assert_eq!(rule.name, "game.exe");
        assert_eq!(rule.processes, ["game.exe"]);
        let counting = cfg.auto.rule_for("game.exe", steam, "").unwrap();
        assert_eq!(counting.profile, PROFILE_HDR);
        assert!(general_rule(&cfg, "game.exe", steam, "").is_some());
    }

    #[test]
    fn assigning_again_changes_the_profile_and_returns_the_old_one() {
        let mut cfg = config();
        assign(&mut cfg, "game.exe", PROFILE_HDR).unwrap();
        assign(&mut cfg, "other.exe", PROFILE_HDR).unwrap();
        cfg.auto.rules[1].hold = true;
        let rules = cfg.auto.rules.len();

        let before = assign(&mut cfg, "GAME.exe", PROFILE_VIVID)
            .unwrap()
            .unwrap();
        assert_eq!(before.profile, PROFILE_HDR);
        assert_eq!(cfg.auto.rules.len(), rules);
        assert_eq!(assigned_names(&cfg), ["other.exe", "GAME.exe"]);
        let now = assigned_rule(&cfg, "game.exe").unwrap();
        assert_eq!(now.profile, PROFILE_VIVID);
        assert!(now.hold, "keep while running stays");
    }

    #[test]
    fn removing_takes_only_the_assignment() {
        let mut cfg = config();
        let general = cfg.auto.rules.len();
        assign(&mut cfg, "vlc.exe", PROFILE_DESKTOP).unwrap();
        assert_eq!(
            unassign(&mut cfg, "VLC.EXE").unwrap().profile,
            PROFILE_DESKTOP
        );
        assert_eq!(cfg.auto.rules.len(), general);
        // vlc.exe is also part of a general rule, which cannot be removed this way.
        assert!(unassign(&mut cfg, "vlc.exe").is_err());
        assert_eq!(cfg.auto.rules.len(), general);
    }

    #[test]
    fn keep_while_running_is_off_until_it_is_turned_on() {
        let mut cfg = config();
        assert!(set_hold(&mut cfg, "game.exe", true).is_err());
        assign(&mut cfg, "game.exe", PROFILE_VIVID).unwrap();
        assert!(!assigned_rule(&cfg, "game.exe").unwrap().hold);
        set_hold(&mut cfg, "GAME.exe", true).unwrap();
        assert!(assigned_rule(&cfg, "game.exe").unwrap().hold);
        set_hold(&mut cfg, "game.exe", false).unwrap();
        assert!(!assigned_rule(&cfg, "game.exe").unwrap().hold);
    }

    #[test]
    fn browsers_explorer_and_the_store_host_cannot_be_assigned() {
        let mut cfg = config();
        for (app, why) in [
            ("chrome.exe", NotAssignable::Browser),
            ("MSEdge.exe", NotAssignable::Browser),
            ("firefox.exe", NotAssignable::Browser),
            ("brave.exe", NotAssignable::Browser),
            ("Explorer.EXE", NotAssignable::Explorer),
            ("ApplicationFrameHost.exe", NotAssignable::StoreHost),
            ("SearchHost.exe", NotAssignable::NeverWatched),
            ("Colorway.exe", NotAssignable::NeverWatched),
            ("MonitorProfile.exe", NotAssignable::NeverWatched),
        ] {
            assert_eq!(not_assignable(app), Some(why), "{app}");
            assert_eq!(
                assign(&mut cfg, app, PROFILE_DESKTOP),
                Err(why.message(app))
            );
        }
        assert!(assigned_names(&cfg).is_empty());
        assert_eq!(not_assignable("game.exe"), None);
    }

    #[test]
    fn bad_names_and_unknown_profiles_are_refused() {
        let mut cfg = config();
        for app in [
            "",
            "game",
            ".exe",
            " game.exe",
            r"X:\games\game.exe",
            "a/b.exe",
            "*.exe",
            "game.exe\n",
        ] {
            assert!(assign(&mut cfg, app, PROFILE_DESKTOP).is_err(), "{app:?}");
        }
        for profile in ["", "desktop", "Nothing"] {
            let e = assign(&mut cfg, "game.exe", profile).unwrap_err();
            assert!(e.contains(PROFILE_DESKTOP), "{e}");
        }
        assert!(assigned_names(&cfg).is_empty());
    }
}

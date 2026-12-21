//! OSD mode detection: three read-only learn scans (one mode, another mode, the first one
//! again) become a signature in `MonitorDef::mode_signatures`. Nothing here talks to the
//! monitor.

use std::collections::{BTreeMap, HashMap};

use crate::config::{AppConfig, ModeSignature, MonitorDef};
use crate::display::parse_hex_u8;

/// One scan as `Display::scan_all_vcp` returns it: code → (current, maximum).
pub type Scan = BTreeMap<u8, (u32, u32)>;

/// Message for a scan that came back empty.
pub const NO_ANSWER: &str =
    "The display did not answer over DDC/CI. Check that DDC/CI is on in the monitor’s menu.";

/// Codes that say nothing about the mode.
const IGNORED: [u8; 17] = [
    // Brightness, backlight and contrast belong to the profiles.
    0x10, 0x12, 0x13, 0x6B, //
    // They change on their own: control flags, frequencies, usage time.
    0x02, 0x03, 0x52, 0xAC, 0xAE, 0xC0, //
    // Actions, not states.
    0x01, 0x04, 0x05, 0x06, 0x08, 0x1E, 0x1F,
];

/// A code that reads differently in the two modes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CodeDiff {
    pub code: u8,
    pub before: u32,
    pub after: u32,
}

/// The codes that changed with the mode and came back with it. An empty list is a valid
/// result: this display does not report the mode.
pub fn differing_codes(
    before: &Scan,
    other: &Scan,
    back: &Scan,
) -> Result<Vec<CodeDiff>, &'static str> {
    if before.is_empty() || other.is_empty() || back.is_empty() {
        return Err(NO_ANSWER);
    }
    Ok(before
        .iter()
        .filter(|(code, _)| !IGNORED.contains(code))
        .filter_map(|(&code, &(first, _))| {
            let (changed, _) = *other.get(&code)?;
            let (again, _) = *back.get(&code)?;
            (first == again && first != changed).then_some(CodeDiff {
                code,
                before: first,
                after: changed,
            })
        })
        .collect())
}

/// A code the way the configuration writes it.
pub fn code_key(code: u8) -> String {
    format!("0x{code:02X}")
}

/// The names of the two modes; empty fields get `before` and `after`.
pub fn mode_names(before: &str, after: &str) -> (String, String) {
    let or = |name: &str, empty: &str| match name.trim() {
        "" => empty.to_string(),
        name => name.to_string(),
    };
    (or(before, "before"), or(after, "after"))
}

fn monitor<'a>(cfg: &'a mut AppConfig, key: &str) -> Result<&'a mut MonitorDef, String> {
    cfg.monitors
        .iter_mut()
        .find(|m| m.key == key)
        .ok_or_else(|| "This display is not in the configuration.".to_string())
}

/// Saves both modes as the signature of the display `key`. Returns what it replaced.
pub fn save_signature(
    cfg: &mut AppConfig,
    key: &str,
    before: &str,
    after: &str,
    codes: &[CodeDiff],
) -> Result<Vec<ModeSignature>, String> {
    if codes.is_empty() {
        return Err("No code tells these modes apart.".into());
    }
    let (before, after) = mode_names(before, after);
    if before.eq_ignore_ascii_case(&after) {
        return Err("The two modes need different names.".into());
    }
    let signature = |name: String, value: fn(&CodeDiff) -> u32| ModeSignature {
        name,
        codes: codes.iter().map(|c| (code_key(c.code), value(c))).collect(),
    };
    let next = vec![
        signature(before, |c| c.before),
        signature(after, |c| c.after),
    ];
    Ok(std::mem::replace(
        &mut monitor(cfg, key)?.mode_signatures,
        next,
    ))
}

/// "Remove detection". Returns the removed signatures for `restore_signatures`.
pub fn remove_signatures(cfg: &mut AppConfig, key: &str) -> Result<Vec<ModeSignature>, String> {
    Ok(std::mem::take(&mut monitor(cfg, key)?.mode_signatures))
}

/// Undo of `remove_signatures`.
pub fn restore_signatures(
    cfg: &mut AppConfig,
    key: &str,
    signatures: Vec<ModeSignature>,
) -> Result<(), String> {
    monitor(cfg, key)?.mode_signatures = signatures;
    Ok(())
}

/// The name of the first signature whose codes all read back, `unknown` if none does.
/// Each code is read once.
pub fn match_signature(
    signatures: &[ModeSignature],
    mut read: impl FnMut(u8) -> Option<u32>,
) -> String {
    let mut seen: HashMap<u8, Option<u32>> = HashMap::new();
    signatures
        .iter()
        .find(|s| {
            !s.codes.is_empty()
                && s.codes.iter().all(|(key, &want)| {
                    parse_hex_u8(key).is_ok_and(|code| {
                        *seen.entry(code).or_insert_with(|| read(code)) == Some(want)
                    })
                })
        })
        .map_or_else(|| "unknown".to_string(), |s| s.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_signature_never_matches() {
        let sigs = [ModeSignature {
            name: "Creator".into(),
            codes: BTreeMap::new(),
        }];
        assert_eq!(match_signature(&sigs, |_| Some(1)), "unknown");
    }

    fn scan(values: &[(u8, u32)]) -> Scan {
        values.iter().map(|&(c, v)| (c, (v, 255))).collect()
    }

    fn config() -> AppConfig {
        let mut cfg = AppConfig::default_with_monitors(Vec::new());
        cfg.monitors.push(MonitorDef {
            key: "a".into(),
            name: "A".into(),
            match_str: "A".into(),
            primaries: None,
            six_axis: false,
            mode_signatures: Vec::new(),
            ddc_delay_ms: 50,
            brightness_min: 0,
            brightness_max: 100,
            allow_input_switch: false,
        });
        cfg
    }

    const DIFF: [CodeDiff; 2] = [
        CodeDiff {
            code: 0x14,
            before: 5,
            after: 11,
        },
        CodeDiff {
            code: 0xDC,
            before: 0,
            after: 3,
        },
    ];

    #[test]
    fn only_codes_that_change_with_the_mode_and_come_back_count() {
        let before = scan(&[(0x14, 5), (0xDC, 0), (0xE0, 1), (0xE1, 7), (0xE2, 9)]);
        // 0xE1 stays the same, 0xE2 is not read in the other mode.
        let other = scan(&[(0x14, 11), (0xDC, 3), (0xE0, 2), (0xE1, 7)]);
        // 0xE0 does not come back: it only drifts.
        let back = scan(&[(0x14, 5), (0xDC, 0), (0xE0, 3), (0xE1, 7), (0xE2, 9)]);
        assert_eq!(differing_codes(&before, &other, &back).unwrap(), DIFF);
    }

    #[test]
    fn brightness_contrast_and_volatile_codes_are_ignored() {
        let a: Vec<(u8, u32)> = IGNORED.iter().map(|&c| (c, 1)).collect();
        let b: Vec<(u8, u32)> = IGNORED.iter().map(|&c| (c, 2)).collect();
        assert_eq!(
            differing_codes(&scan(&a), &scan(&b), &scan(&a)),
            Ok(Vec::new())
        );
        for code in [0x10, 0x12] {
            assert!(IGNORED.contains(&code));
        }
    }

    #[test]
    fn an_empty_scan_is_no_answer_not_no_code() {
        let some = scan(&[(0x14, 5)]);
        let none = Scan::new();
        for (a, b, c) in [
            (&none, &some, &some),
            (&some, &none, &some),
            (&some, &some, &none),
        ] {
            assert_eq!(differing_codes(a, b, c), Err(NO_ANSWER));
        }
        assert_eq!(differing_codes(&some, &some, &some), Ok(Vec::new()));
    }

    #[test]
    fn a_saved_signature_recognizes_both_modes() {
        let mut cfg = config();
        let replaced = save_signature(&mut cfg, "a", " Standard ", "Creator", &DIFF).unwrap();
        assert!(replaced.is_empty());
        let signatures = &cfg.monitors[0].mode_signatures;
        assert_eq!(signatures[0].codes["0x14"], 5);
        assert_eq!(signatures[1].codes["0xDC"], 3);
        let of = |values: [(u8, u32); 2]| {
            match_signature(signatures, |c| {
                values.iter().find(|v| v.0 == c).map(|v| v.1)
            })
        };
        assert_eq!(of([(0x14, 5), (0xDC, 0)]), "Standard");
        assert_eq!(of([(0x14, 11), (0xDC, 3)]), "Creator");
        assert_eq!(of([(0x14, 11), (0xDC, 0)]), "unknown");
    }

    #[test]
    fn each_code_is_read_once_while_matching() {
        let mut cfg = config();
        save_signature(&mut cfg, "a", "", "", &DIFF).unwrap();
        let signatures = &cfg.monitors[0].mode_signatures;
        assert_eq!(signatures[0].name, "before");
        assert_eq!(signatures[1].name, "after");
        let mut reads = Vec::new();
        match_signature(signatures, |c| {
            reads.push(c);
            Some(if c == 0x14 { 11 } else { 3 })
        });
        assert_eq!(reads, [0x14, 0xDC]);
    }

    #[test]
    fn nothing_is_saved_without_a_code_two_names_and_a_known_display() {
        let mut cfg = config();
        save_signature(&mut cfg, "a", "One", "Two", &DIFF).unwrap();
        assert!(save_signature(&mut cfg, "a", "x", "y", &[]).is_err());
        assert!(save_signature(&mut cfg, "a", "Same", "same", &DIFF).is_err());
        assert!(save_signature(&mut cfg, "missing", "x", "y", &DIFF).is_err());
        assert_eq!(cfg.monitors[0].mode_signatures[0].name, "One");
    }

    #[test]
    fn a_new_signature_replaces_and_a_removed_one_can_come_back() {
        let mut cfg = config();
        save_signature(&mut cfg, "a", "One", "Two", &DIFF).unwrap();
        let replaced = save_signature(&mut cfg, "a", "Three", "Four", &DIFF[..1]).unwrap();
        assert_eq!(replaced[0].name, "One");
        assert_eq!(cfg.monitors[0].mode_signatures.len(), 2);

        let removed = remove_signatures(&mut cfg, "a").unwrap();
        assert!(cfg.monitors[0].mode_signatures.is_empty());
        restore_signatures(&mut cfg, "a", removed).unwrap();
        assert_eq!(cfg.monitors[0].mode_signatures[0].name, "Three");
    }
}

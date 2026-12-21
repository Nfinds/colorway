//! The states of the monitor learn scan (SPEC 6.4): three read-only scans, then a detection
//! signature. Reading and saving happen outside; this only says what comes next.

use crate::modesig::{self, CodeDiff, Scan};

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Step {
    #[default]
    Idle,
    Scanning(u8),
    WaitChange,
    WaitReturn,
    Found,
    Saved,
    NoCode,
    /// The scan of this step came back empty.
    NoAnswer(u8),
    Gone,
    SaveFailed(String),
}

#[derive(Debug, Clone, Default)]
pub struct Learn {
    pub step: Step,
    /// The two OSD modes as typed.
    pub before: String,
    pub after: String,
    a: Scan,
    b: Scan,
    pub codes: Vec<CodeDiff>,
    /// What went into the scan notes.
    pub notes: String,
    /// Why the notes are not in the file.
    pub notes_error: Option<String>,
    /// Number of the running scan; a result of an abandoned one is ignored.
    ticket: u64,
}

impl Learn {
    /// "New scan", and what a change of the display does.
    pub fn restart(&mut self) {
        self.step = Step::Idle;
        self.codes.clear();
        self.notes.clear();
        self.notes_error = None;
        self.a.clear();
        self.b.clear();
        self.ticket += 1;
    }

    /// The number of "Step {n} of 3".
    pub fn number(&self) -> u8 {
        match self.step {
            Step::Idle | Step::Gone => 1,
            Step::Scanning(n) | Step::NoAnswer(n) => n,
            Step::WaitChange => 2,
            _ => 3,
        }
    }

    pub fn scanning(&self) -> bool {
        matches!(self.step, Step::Scanning(_))
    }

    pub fn names(&self) -> (String, String) {
        modesig::mode_names(&self.before, &self.after)
    }

    /// Starts scan 1, 2 or 3. Hand the returned number back with the result.
    pub fn start(&mut self, step: u8) -> u64 {
        self.step = Step::Scanning(step);
        self.ticket += 1;
        self.ticket
    }

    /// Takes the result of a scan; `None` means the display is gone. Returns `true` if the
    /// first two scans are now to be written into the scan notes.
    pub fn scanned(&mut self, ticket: u64, scan: Option<Scan>) -> bool {
        let Step::Scanning(step) = self.step else {
            return false;
        };
        if ticket != self.ticket {
            return false;
        }
        let Some(scan) = scan else {
            self.step = Step::Gone;
            return false;
        };
        if scan.is_empty() {
            self.step = Step::NoAnswer(step);
            return false;
        }
        match step {
            1 => {
                self.a = scan;
                self.step = Step::WaitChange;
                false
            }
            2 => {
                self.b = scan;
                self.step = Step::WaitReturn;
                true
            }
            _ => {
                match modesig::differing_codes(&self.a, &self.b, &scan) {
                    Ok(codes) if !codes.is_empty() => {
                        self.codes = codes;
                        self.step = Step::Found;
                    }
                    Ok(_) => self.step = Step::NoCode,
                    Err(_) => self.step = Step::NoAnswer(3),
                }
                false
            }
        }
    }

    pub fn scans(&self) -> (&Scan, &Scan) {
        (&self.a, &self.b)
    }

    pub fn notes_written(&mut self, text: String, written: Result<(), String>) {
        self.notes = text;
        self.notes_error = written.err();
    }

    pub fn saved(&mut self, saved: Result<(), String>) {
        self.step = match saved {
            Ok(()) => Step::Saved,
            Err(e) => Step::SaveFailed(e),
        };
    }

    pub fn codes_sentence(&self) -> String {
        let (before, after) = self.names();
        match self.codes.len() {
            1 => format!("1 code tells {before} and {after} apart."),
            n => format!("{n} codes tell {before} and {after} apart."),
        }
    }

    pub fn first_count(&self) -> usize {
        self.a.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(values: &[(u8, u32)]) -> Option<Scan> {
        Some(values.iter().map(|&(c, v)| (c, (v, 255))).collect())
    }

    fn run(learn: &mut Learn, step: u8, result: Option<Scan>) -> bool {
        let ticket = learn.start(step);
        assert_eq!(learn.number(), step);
        assert!(learn.scanning());
        learn.scanned(ticket, result)
    }

    #[test]
    fn three_scans_lead_to_a_saved_signature() {
        let mut learn = Learn::default();
        assert_eq!(learn.number(), 1);
        assert!(!run(&mut learn, 1, scan(&[(0x14, 5), (0xDC, 0)])));
        assert_eq!(learn.step, Step::WaitChange);
        assert_eq!((learn.number(), learn.first_count()), (2, 2));
        assert!(run(&mut learn, 2, scan(&[(0x14, 11), (0xDC, 0)])));
        assert_eq!(learn.step, Step::WaitReturn);
        learn.notes_written("notes".into(), Ok(()));
        assert_eq!(learn.notes_error, None);
        run(&mut learn, 3, scan(&[(0x14, 5), (0xDC, 0)]));
        assert_eq!(learn.step, Step::Found);
        assert_eq!(
            learn.codes_sentence(),
            "1 code tells before and after apart."
        );
        learn.saved(Ok(()));
        assert_eq!((learn.step.clone(), learn.number()), (Step::Saved, 3));
    }

    #[test]
    fn a_display_that_disappears_during_a_scan_saves_nothing() {
        for step in 1..=3 {
            let mut learn = Learn::default();
            run(&mut learn, 1, scan(&[(0x14, 5)]));
            let write = run(&mut learn, step, None);
            assert!(!write, "step {step}");
            assert_eq!(learn.step, Step::Gone);
        }
    }

    #[test]
    fn no_answer_and_no_code_are_different_states() {
        let mut learn = Learn::default();
        run(&mut learn, 1, scan(&[]));
        assert_eq!(learn.step, Step::NoAnswer(1));
        run(&mut learn, 1, scan(&[(0x14, 5)]));
        assert!(!run(&mut learn, 2, scan(&[])));
        assert_eq!((learn.step.clone(), learn.number()), (Step::NoAnswer(2), 2));
        run(&mut learn, 2, scan(&[(0x14, 5)]));
        run(&mut learn, 3, scan(&[(0x14, 5)]));
        assert_eq!(learn.step, Step::NoCode);
    }

    #[test]
    fn notes_and_signature_that_cannot_be_written_are_reported() {
        let mut learn = Learn::default();
        run(&mut learn, 1, scan(&[(0x14, 5)]));
        run(&mut learn, 2, scan(&[(0x14, 7)]));
        learn.notes_written("notes".into(), Err("disk full".into()));
        assert_eq!(learn.notes_error.as_deref(), Some("disk full"));
        run(&mut learn, 3, scan(&[(0x14, 5)]));
        learn.saved(Err("read only".into()));
        assert_eq!(learn.step, Step::SaveFailed("read only".into()));
    }

    #[test]
    fn the_result_of_an_abandoned_scan_is_ignored() {
        let mut learn = Learn::default();
        let old = learn.start(1);
        learn.restart();
        assert!(!learn.scanned(old, scan(&[(0x14, 5)])));
        assert_eq!(learn.step, Step::Idle);
        let new = learn.start(1);
        learn.scanned(old, None);
        assert_eq!(learn.step, Step::Scanning(1));
        learn.scanned(new, scan(&[(0x14, 5)]));
        assert_eq!(learn.step, Step::WaitChange);
    }
}

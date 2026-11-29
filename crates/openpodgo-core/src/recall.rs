//! Preset recall with verification and fallback (pure logic, no USB).
//!
//! The pedal can be told to load a preset in two ways: a MIDI Program Change
//! (CC32 + PC, see [`crate::midi`]) or the vendor op `change_preset` over USB.
//! Neither reports whether the pedal actually switched, so after each attempt
//! the active slot is polled; if it does not match, the other path is tried.

use std::fmt;

use crate::error::Result;

/// What a recall needs from the device side (implemented by the app's worker
/// over `PodGo` + `MidiOut`, and by fakes in tests).
pub trait RecallTarget {
    /// Send CC32 + PC. `None` = no MIDI port available.
    fn send_midi(&mut self, setlist: u8, slot: u8) -> Option<Result<()>>;
    /// Send the vendor `change_preset` op; `false` = the pedal rejected it.
    fn send_vendor(&mut self, setlist: u8, slot: u8) -> bool;
    /// Slot of the preset the pedal currently has active.
    fn active_slot(&mut self) -> Result<i64>;
    /// Wait for the pedal to load (called before every poll).
    fn settle(&mut self);
}

/// Which way the preset change was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallPath {
    Midi,
    Usb,
}

impl fmt::Display for RecallPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RecallPath::Midi => "MIDI",
            RecallPath::Usb => "USB",
        })
    }
}

/// Result of [`recall`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallOutcome {
    /// The pedal reports the requested slot, reached via this path.
    Changed(RecallPath),
    /// No path made the pedal switch.
    NotChanged,
}

/// How to recall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecallPolicy {
    /// Try USB before MIDI (e.g. after MIDI had no effect in this session).
    pub prefer_usb: bool,
    /// Polls of the active slot per path (each after [`RecallTarget::settle`]).
    pub retries: usize,
}

/// Recall `slot` of `setlist`: send via the preferred path, poll until the
/// pedal reports the slot, otherwise fall back to the other path.
pub fn recall(target: &mut impl RecallTarget, setlist: u8, slot: u8, policy: &RecallPolicy) -> Result<RecallOutcome> {
    let order =
        if policy.prefer_usb { [RecallPath::Usb, RecallPath::Midi] } else { [RecallPath::Midi, RecallPath::Usb] };
    for path in order {
        let sent = match path {
            RecallPath::Midi => match target.send_midi(setlist, slot) {
                None => {
                    log::info!("recall {setlist}/{slot}: no MIDI port");
                    false
                }
                Some(Err(e)) => {
                    log::warn!("recall {setlist}/{slot}: MIDI send failed: {e}");
                    false
                }
                Some(Ok(())) => true,
            },
            RecallPath::Usb => {
                let ok = target.send_vendor(setlist, slot);
                if !ok {
                    log::warn!("recall {setlist}/{slot}: USB change_preset rejected");
                }
                ok
            }
        };
        if !sent {
            continue;
        }
        for _ in 0..policy.retries {
            target.settle();
            if target.active_slot()? == i64::from(slot) {
                log::info!("recall {setlist}/{slot}: pedal switched via {path}");
                return Ok(RecallOutcome::Changed(path));
            }
        }
        log::warn!("recall {setlist}/{slot}: pedal did not switch via {path}");
    }
    log::warn!("recall {setlist}/{slot}: pedal did not switch (tried MIDI and USB)");
    Ok(RecallOutcome::NotChanged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;

    /// Fake pedal: records every call; the active slot only changes when the
    /// selected path is "effective".
    struct Fake {
        midi_port: bool,
        midi_send_fails: bool,
        midi_works: bool,
        usb_send_ok: bool,
        usb_works: bool,
        active: i64,
        target: i64,
        log: Vec<&'static str>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                midi_port: true,
                midi_send_fails: false,
                midi_works: true,
                usb_send_ok: true,
                usb_works: true,
                active: 0,
                target: 0,
                log: Vec::new(),
            }
        }
        fn count(&self, what: &str) -> usize {
            self.log.iter().filter(|e| **e == what).count()
        }
        /// Polls before the first USB send.
        fn polls_before_usb(&self) -> usize {
            self.log.iter().take_while(|e| **e != "usb").filter(|e| **e == "poll").count()
        }
    }

    impl RecallTarget for Fake {
        fn send_midi(&mut self, _setlist: u8, slot: u8) -> Option<Result<()>> {
            if !self.midi_port {
                return None;
            }
            self.log.push("midi");
            if self.midi_send_fails {
                return Some(Err(Error::Midi("Cannot get card index for 5".into())));
            }
            self.target = slot as i64;
            if self.midi_works {
                self.active = self.target;
            }
            Some(Ok(()))
        }
        fn send_vendor(&mut self, _setlist: u8, slot: u8) -> bool {
            self.log.push("usb");
            if self.usb_send_ok && self.usb_works {
                self.active = slot as i64;
            }
            self.usb_send_ok
        }
        fn active_slot(&mut self) -> Result<i64> {
            self.log.push("poll");
            Ok(self.active)
        }
        fn settle(&mut self) {
            self.log.push("settle");
        }
    }

    const POLICY: RecallPolicy = RecallPolicy { prefer_usb: false, retries: 4 };

    #[test]
    fn midi_success_skips_usb() {
        let mut f = Fake::new();
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::Changed(RecallPath::Midi));
        assert_eq!(f.count("usb"), 0);
        assert_eq!(f.count("poll"), 1);
    }

    #[test]
    fn midi_no_change_falls_back_to_usb() {
        let mut f = Fake { midi_works: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::Changed(RecallPath::Usb));
        assert_eq!(f.polls_before_usb(), 4, "MIDI gets exactly `retries` polls");
        assert_eq!(f.count("settle"), f.count("poll"), "every poll waits first");
    }

    #[test]
    fn midi_error_falls_back_immediately() {
        let mut f = Fake { midi_send_fails: true, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::Changed(RecallPath::Usb));
        assert_eq!(f.polls_before_usb(), 0);
    }

    #[test]
    fn no_midi_uses_usb() {
        let mut f = Fake { midi_port: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::Changed(RecallPath::Usb));
        assert_eq!(f.count("midi"), 0);
        assert_eq!(f.count("usb"), 1);
    }

    #[test]
    fn nothing_changes_reports_not_changed() {
        let mut f = Fake { midi_works: false, usb_works: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::NotChanged);
        assert_eq!(f.count("poll"), 8, "both paths polled `retries` times");
        // USB op rejected by the pedal: no polling for that path.
        let mut f = Fake { midi_works: false, usb_send_ok: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &POLICY).unwrap(), RecallOutcome::NotChanged);
        assert_eq!(f.count("poll"), 4);
    }

    #[test]
    fn prefer_usb_skips_midi() {
        let usb_first = RecallPolicy { prefer_usb: true, ..POLICY };
        let mut f = Fake { midi_works: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &usb_first).unwrap(), RecallOutcome::Changed(RecallPath::Usb));
        assert_eq!(f.count("midi"), 0);
        // USB without effect: MIDI is still tried as second path.
        let mut f = Fake { usb_works: false, ..Fake::new() };
        assert_eq!(recall(&mut f, 1, 5, &usb_first).unwrap(), RecallOutcome::Changed(RecallPath::Midi));
        assert_eq!(f.log.first(), Some(&"usb"));
    }

    #[test]
    fn poll_error_is_returned() {
        struct Broken;
        impl RecallTarget for Broken {
            fn send_midi(&mut self, _: u8, _: u8) -> Option<Result<()>> {
                Some(Ok(()))
            }
            fn send_vendor(&mut self, _: u8, _: u8) -> bool {
                true
            }
            fn active_slot(&mut self) -> Result<i64> {
                Err(Error::Session("gone".into()))
            }
            fn settle(&mut self) {}
        }
        assert!(recall(&mut Broken, 1, 5, &POLICY).is_err());
    }
}

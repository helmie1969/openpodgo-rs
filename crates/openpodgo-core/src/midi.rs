//! MIDI to the POD Go via ALSA's `amidi -S` (no native dependencies).
//!
//! Official POD Go MIDI table: PC (channel 1) = preset 0-127 of the active
//! setlist; CC32 = setlist; CC69 = snapshot; CC49-56 = FS1-FS8; CC68 = tap.

use std::process::Command;

use crate::error::{Error, Result};

pub const PORT_NAME_HINT: &str = "POD Go";
pub const PROGRAM_CHANGE: u8 = 0xC0;
pub const CONTROL_CHANGE: u8 = 0xB0;
pub const CC_SETLIST: u8 = 32;
pub const CC_SNAPSHOT: u8 = 69;
pub const CC_TAP_TEMPO: u8 = 68;
pub const CC_FS_BASE: u8 = 49;
pub const CC_EXP1: u8 = 1;
pub const CC_EXP2: u8 = 2;

fn midi_err(msg: impl Into<String>) -> Error {
    Error::Midi(msg.into())
}

/// Parse `amidi -l` output and return the first `hw:` port matching `hint`.
pub fn parse_port_list(output: &str, hint: &str) -> Option<String> {
    output
        .lines()
        .filter(|l| l.to_lowercase().contains(&hint.to_lowercase()))
        .find_map(|l| l.split_whitespace().find(|w| w.starts_with("hw:")).map(str::to_string))
}

/// ALSA port (e.g. `hw:2,0,0`) of the POD Go, or `None`.
pub fn find_port(hint: &str) -> Result<Option<String>> {
    let out =
        Command::new("amidi").arg("-l").output().map_err(|_| midi_err("'amidi' not found (install alsa-utils)"))?;
    Ok(parse_port_list(&String::from_utf8_lossy(&out.stdout), hint))
}

/// MIDI output to the POD Go via an ALSA port.
#[derive(Clone, Debug)]
pub struct MidiOut {
    pub port: String,
}

impl MidiOut {
    pub fn new(port: Option<String>) -> Result<Self> {
        let port = match port {
            Some(p) => p,
            None => {
                find_port(PORT_NAME_HINT)?.ok_or_else(|| midi_err("POD Go MIDI port not found. Is it connected?"))?
            }
        };
        Ok(Self { port })
    }

    fn send(&self, data: &[u8]) -> Result<()> {
        let hex = data.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
        let res = Command::new("amidi")
            .args(["-p", &self.port, "-S", &hex])
            .output()
            .map_err(|e| midi_err(format!("amidi failed: {e}")))?;
        if !res.status.success() {
            return Err(midi_err(format!(
                "amidi failed sending {hex:?}: {}",
                String::from_utf8_lossy(&res.stderr).trim()
            )));
        }
        log::debug!("MIDI -> {}: {hex}", self.port);
        Ok(())
    }

    fn check(v: u8, max: u8, what: &str) -> Result<()> {
        if v > max {
            return Err(midi_err(format!("{what} out of range 0-{max}: {v}")));
        }
        Ok(())
    }

    /// Recall preset 0-127 of the active setlist.
    pub fn program_change(&self, preset: u8) -> Result<()> {
        Self::check(preset, 127, "preset")?;
        self.send(&[PROGRAM_CHANGE, preset])
    }

    pub fn control_change(&self, cc: u8, value: u8) -> Result<()> {
        self.send(&[CONTROL_CHANGE, cc & 0x7F, value & 0x7F])
    }

    /// Select the setlist (CC32): 0=Factory, 1=User.
    pub fn select_setlist(&self, setlist: u8) -> Result<()> {
        Self::check(setlist, 127, "setlist")?;
        self.control_change(CC_SETLIST, setlist)
    }

    /// CC32 (setlist) + PC in one message to guarantee ordering.
    pub fn recall(&self, setlist: u8, preset: u8) -> Result<()> {
        Self::check(setlist, 127, "setlist")?;
        Self::check(preset, 127, "preset")?;
        self.send(&[CONTROL_CHANGE, CC_SETLIST, setlist, PROGRAM_CHANGE, preset])
    }

    /// Select snapshot 0-3 (CC 69).
    pub fn snapshot(&self, n: u8) -> Result<()> {
        Self::check(n, 3, "snapshot")?;
        self.control_change(CC_SNAPSHOT, n)
    }

    /// Emulate FS1-FS8 (CC 49-56).
    pub fn footswitch(&self, fs: u8, on: bool) -> Result<()> {
        if !(1..=8).contains(&fs) {
            return Err(midi_err(format!("footswitch out of range 1-8: {fs}")));
        }
        self.control_change(CC_FS_BASE + fs - 1, if on { 127 } else { 0 })
    }

    pub fn tap_tempo(&self) -> Result<()> {
        self.control_change(CC_TAP_TEMPO, 127)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amidi_listing() {
        let out = "Dir Device    Name\nIO  hw:1,0,0  Scarlett\nIO  hw:3,0,0  POD Go MIDI 1\n";
        assert_eq!(parse_port_list(out, "pod go").as_deref(), Some("hw:3,0,0"));
        assert_eq!(parse_port_list(out, "Helix"), None);
    }
}

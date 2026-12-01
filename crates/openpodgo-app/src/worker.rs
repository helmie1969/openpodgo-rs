//! Device thread: the single owner of the USB handle and the MIDI port.
//!
//! The UI sends [`Cmd`]s over a channel; the thread executes them strictly in
//! order and replies with [`Msg`]s. While idle it polls the pedal's event
//! channel (live sync). Because only this thread touches USB, commands and
//! event polling can never contend for the IN endpoint — the Python version
//! needed a transport lock plus pause/resume for the same guarantee.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use eframe::egui;
use openpodgo_core::midi::MidiOut;
use openpodgo_core::notifications::parse_notification;
use openpodgo_core::recall::{self, RecallOutcome, RecallPath, RecallPolicy, RecallTarget};
use openpodgo_core::{ActiveState, DeviceEvent, DeviceInfo, PodGo, Preset, PresetEntry};

use crate::i18n::{tr, trf};

/// Pause between event polls while idle.
const POLL_INTERVAL: Duration = Duration::from_millis(30);
/// Wait after a MIDI recall before reading the active state (× retries).
const RECALL_SETTLE: Duration = Duration::from_millis(300);
const RECALL_RETRIES: usize = 4;

/// Commands from the UI.
#[derive(Debug)]
pub enum Cmd {
    Connect,
    Disconnect,
    ListPresets {
        setlist: u8,
        sync_pedal: bool,
    },
    /// Recall a preset (MIDI CC32+PC, fallback: vendor change_preset) and read it.
    Recall {
        setlist: u8,
        slot: u8,
    },
    /// Re-read the active preset (objects 23 + 22).
    ReadActive {
        keep_selection: bool,
    },
    SetParam {
        block: usize,
        param: usize,
        value: f64,
    },
    SetModel {
        block: usize,
        wire_id: i64,
    },
    WriteChain {
        blob: Vec<u8>,
        block: Option<usize>,
    },
    Save {
        setlist: i64,
        slot: i64,
        name: String,
    },
    /// Import of a .pgp into a slot: dump the blob into the edit buffer
    /// (op 21), save it to the slot, then recall it.
    Import {
        blob: Vec<u8>,
        setlist: i64,
        slot: i64,
        name: String,
    },
    Snapshot {
        index: u8,
    },
    Footswitch {
        fs: u8,
        on: bool,
    },
    SetLiveSync(bool),
}

/// Kind of write operation, for result messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Param,
    Model,
    Chain,
    Save,
    Import,
    Snapshot,
}

/// Messages to the UI.
#[derive(Debug)]
pub enum Msg {
    Busy(bool),
    Status(String),
    Connected {
        info: DeviceInfo,
        setlists: Vec<String>,
        current: u8,
        presets: Vec<PresetEntry>,
        state: ActiveState,
        preset: Box<Preset>,
        midi: Option<String>,
        live_sync: bool,
    },
    Failed(String),
    Disconnected,
    Presets {
        setlist: u8,
        presets: Vec<PresetEntry>,
    },
    Active {
        state: ActiveState,
        preset: Box<Preset>,
        keep_selection: bool,
    },
    OpDone {
        op: Op,
        ok: bool,
    },
    Event(DeviceEvent),
    /// Live sync was switched on while connected: the event channel was
    /// re-opened (`active`) or could not be (`error`).
    LiveSync {
        active: bool,
        error: Option<String>,
    },
}

/// Handle held by the UI.
pub struct Worker {
    pub tx: Sender<Cmd>,
    pub rx: Receiver<Msg>,
}

impl Worker {
    pub fn spawn(ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (msg_tx, msg_rx) = std::sync::mpsc::channel();
        thread::Builder::new()
            .name("podgo-device".into())
            .spawn(move || DeviceThread::new(cmd_rx, msg_tx, ctx).run())
            .expect("spawn device thread");
        Self { tx: cmd_tx, rx: msg_rx }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
}

struct DeviceThread {
    rx: Receiver<Cmd>,
    tx: Sender<Msg>,
    ctx: egui::Context,
    dev: Option<PodGo>,
    midi: Option<MidiOut>,
    /// MIDI did not switch the pedal in this connection: recall via USB first.
    midi_failed: bool,
    live: bool,
    /// The last event poll failed (log the first failure of a series only).
    poll_failing: bool,
}

/// [`RecallTarget`] over the open device and the (optional) MIDI port.
struct RecallVia<'a> {
    dev: &'a mut PodGo,
    midi: Option<&'a MidiOut>,
    midi_send_failed: bool,
}

impl RecallTarget for RecallVia<'_> {
    fn send_midi(&mut self, setlist: u8, slot: u8) -> Option<openpodgo_core::Result<()>> {
        let res = self.midi?.recall(setlist, slot);
        self.midi_send_failed |= res.is_err();
        Some(res)
    }
    fn send_vendor(&mut self, setlist: u8, slot: u8) -> bool {
        self.dev.change_preset(i64::from(setlist), i64::from(slot))
    }
    fn active_slot(&mut self) -> openpodgo_core::Result<i64> {
        self.dev.active_state().map(|s| s.slot)
    }
    fn settle(&mut self) {
        thread::sleep(RECALL_SETTLE);
    }
}

type R<T> = Result<T, String>;

impl DeviceThread {
    fn new(rx: Receiver<Cmd>, tx: Sender<Msg>, ctx: egui::Context) -> Self {
        Self { rx, tx, ctx, dev: None, midi: None, midi_failed: false, live: true, poll_failing: false }
    }

    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }

    fn status(&self, s: impl Into<String>) {
        self.send(Msg::Status(s.into()));
    }

    fn run(mut self) {
        loop {
            match self.rx.recv_timeout(POLL_INTERVAL) {
                Ok(cmd) => {
                    self.send(Msg::Busy(true));
                    self.handle(cmd);
                    self.send(Msg::Busy(false));
                }
                Err(RecvTimeoutError::Timeout) => self.poll_events(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.dev = None; // releases the interface
    }

    fn poll_events(&mut self) {
        if !self.live {
            return;
        }
        let Some(dev) = self.dev.as_mut().filter(|d| d.event_channel_open()) else { return };
        match dev.poll_event() {
            Ok(frames) => {
                self.poll_failing = false;
                for f in frames {
                    if let Some(ev) = parse_notification(&f) {
                        log::info!("Pedal event: {ev:?}");
                        self.send(Msg::Event(ev));
                    }
                }
            }
            Err(e) => {
                if !self.poll_failing {
                    log::warn!("event poll failed: {e}");
                }
                self.poll_failing = true;
            }
        }
    }

    /// Re-open the event channel (fresh handshake, cursor and sequence at
    /// rest). A no-op while disconnected; `connect()` opens it anyway.
    fn reopen_events(&mut self) -> R<()> {
        let Some(dev) = self.dev.as_mut() else { return Ok(()) };
        dev.open_event_channel().map_err(|e| e.to_string())?;
        self.poll_failing = false;
        log::info!("Event channel re-opened (live sync on)");
        Ok(())
    }

    fn dev(&mut self) -> R<&mut PodGo> {
        self.dev.as_mut().ok_or_else(|| "not connected".to_string())
    }

    fn handle(&mut self, cmd: Cmd) {
        let res: R<()> = match cmd {
            Cmd::Connect => self.connect(),
            Cmd::Disconnect => {
                self.dev = None;
                self.midi = None;
                self.send(Msg::Disconnected);
                Ok(())
            }
            Cmd::ListPresets { setlist, sync_pedal } => {
                if sync_pedal {
                    self.midi_select_setlist(setlist);
                }
                self.status(trf("status.reading_setlist", &[("setlist", &setlist)]));
                let presets = self.dev().and_then(|d| d.list_presets(setlist).map_err(|e| e.to_string()));
                presets.map(|presets| self.send(Msg::Presets { setlist, presets }))
            }
            Cmd::Recall { setlist, slot } => self.recall(setlist, slot),
            Cmd::ReadActive { keep_selection } => self.read_active(keep_selection),
            Cmd::SetParam { block, param, value } => {
                let ok = self.dev().and_then(|d| d.set_param(block, param, value).map_err(|e| e.to_string()));
                ok.map(|ok| self.send(Msg::OpDone { op: Op::Param, ok }))
            }
            Cmd::SetModel { block, wire_id } => {
                let ok = self.dev().and_then(|d| d.set_model(block, wire_id, false).map_err(|e| e.to_string()));
                ok.map(|ok| self.send(Msg::OpDone { op: Op::Model, ok }))
            }
            Cmd::WriteChain { blob, block } => {
                self.status(tr("status.applying"));
                let ok = self.dev().and_then(|d| d.write_chain_blob(&blob, block).map_err(|e| e.to_string()));
                ok.map(|ok| self.send(Msg::OpDone { op: Op::Chain, ok }))
            }
            Cmd::Save { setlist, slot, name } => {
                self.status(tr("status.saving"));
                let ok = self.dev().and_then(|d| d.save_preset(setlist, slot, &name).map_err(|e| e.to_string()));
                ok.map(|ok| self.send(Msg::OpDone { op: Op::Save, ok }))
            }
            Cmd::Import { blob, setlist, slot, name } => {
                self.status(tr("status.importing"));
                // NOTE: the Python app only calls save_preset here, which stores
                // the pedal's *current* edit buffer — the imported content never
                // reaches the pedal. We first dump the imported blob (op 21).
                let ok = self.dev().and_then(|d| {
                    if !d.write_chain_blob(&blob, None).map_err(|e| e.to_string())? {
                        return Ok(false);
                    }
                    d.save_preset(setlist, slot, &name).map_err(|e| e.to_string())
                });
                match ok {
                    Ok(true) => {
                        self.send(Msg::OpDone { op: Op::Import, ok: true });
                        self.recall(setlist as u8, slot as u8)
                    }
                    Ok(false) => {
                        self.send(Msg::OpDone { op: Op::Import, ok: false });
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            Cmd::Snapshot { index } => self.snapshot(index),
            Cmd::Footswitch { fs, on } => {
                if let Some(m) = &self.midi
                    && let Err(e) = m.footswitch(fs, on)
                {
                    log::warn!("MIDI FS{fs} failed: {e}");
                }
                Ok(())
            }
            Cmd::SetLiveSync(on) => {
                self.live = on;
                // Without polling the pedal drops (or desyncs) the event
                // channel, so switching live sync back on starts it afresh.
                if on && self.dev.is_some() {
                    match self.reopen_events() {
                        Ok(()) => self.send(Msg::LiveSync { active: true, error: None }),
                        Err(e) => {
                            log::warn!("Could not re-open the event channel: {e}");
                            self.send(Msg::LiveSync { active: false, error: Some(e) });
                        }
                    }
                }
                Ok(())
            }
        };
        if let Err(e) = res {
            log::warn!("device command failed: {e}");
            self.send(Msg::Failed(e));
        }
    }

    fn connect(&mut self) -> R<()> {
        self.status(tr("status.connecting_reading"));
        self.dev = None;
        self.midi_failed = false;
        self.poll_failing = false;
        self.midi = match MidiOut::new(None) {
            Ok(m) => Some(m),
            Err(e) => {
                log::warn!("MIDI not available: {e}");
                None
            }
        };
        let mut dev = PodGo::connect().map_err(|e| e.to_string())?;
        let info = dev.info().cloned().ok_or("no device info")?;
        dev.write_connect().map_err(|e| e.to_string())?;
        let mut setlists = dev.list_setlists().map_err(|e| e.to_string())?;
        if setlists.is_empty() {
            setlists = vec!["Factory".into(), "User".into()];
        }
        let state = dev.active_state().map_err(|e| e.to_string())?;
        let current = if (state.setlist as usize) < setlists.len() {
            state.setlist as u8
        } else {
            setlists.iter().position(|n| n.eq_ignore_ascii_case("user")).unwrap_or(0) as u8
        };
        let presets = dev.list_presets(current).map_err(|e| e.to_string())?;
        let preset = dev.active_preset().map_err(|e| e.to_string())?;
        // Opened last to minimize the un-polled window (best-effort).
        let live_sync = match dev.open_event_channel() {
            Ok(()) => true,
            Err(e) => {
                log::warn!("Could not open the event channel (live sync off): {e}");
                false
            }
        };
        self.dev = Some(dev);
        self.midi_select_setlist(current);
        self.send(Msg::Connected {
            info,
            setlists,
            current,
            presets,
            state,
            preset: Box::new(preset),
            midi: self.midi.as_ref().map(|m| m.port.clone()),
            live_sync,
        });
        Ok(())
    }

    fn midi_select_setlist(&self, setlist: u8) {
        if let Some(m) = &self.midi
            && let Err(e) = m.select_setlist(setlist)
        {
            log::warn!("could not select setlist over MIDI: {e}");
        }
    }

    /// Recall a preset, verify the pedal switched (MIDI, then USB as fallback,
    /// see [`recall::recall`]) and show whatever the pedal has active afterwards.
    fn recall(&mut self, setlist: u8, slot: u8) -> R<()> {
        self.status(tr("status.loading_preset"));
        let policy = RecallPolicy { prefer_usb: self.midi_failed, retries: RECALL_RETRIES };
        let had_midi = self.midi.is_some();
        let dev = self.dev.as_mut().ok_or_else(|| "not connected".to_string())?;
        let mut via = RecallVia { dev, midi: self.midi.as_ref(), midi_send_failed: false };
        let outcome = recall::recall(&mut via, setlist, slot, &policy).map_err(|e| e.to_string())?;
        let midi_send_failed = via.midi_send_failed;
        if midi_send_failed {
            // The ALSA card may have been re-created (e.g. new card index).
            self.midi = MidiOut::new(None).ok();
            log::info!("MIDI port re-detected: {:?}", self.midi.as_ref().map(|m| &m.port));
        }
        if had_midi {
            self.midi_failed = outcome != RecallOutcome::Changed(RecallPath::Midi);
        }
        let dev = self.dev()?;
        let state = dev.active_state().map_err(|e| e.to_string())?;
        let preset = dev.active_preset().map_err(|e| e.to_string())?;
        self.send(Msg::Active { state, preset: Box::new(preset), keep_selection: false });
        if outcome == RecallOutcome::NotChanged {
            // After Msg::Active, which sets its own status line.
            self.status(tr("status.recall_not_changed"));
        }
        Ok(())
    }

    fn read_active(&mut self, keep_selection: bool) -> R<()> {
        self.status(tr("status.reading_active"));
        let dev = self.dev()?;
        let state = dev.active_state().map_err(|e| e.to_string())?;
        let preset = dev.active_preset().map_err(|e| e.to_string())?;
        self.send(Msg::Active { state, preset: Box::new(preset), keep_selection });
        Ok(())
    }

    fn snapshot(&mut self, index: u8) -> R<()> {
        if let Some(m) = &self.midi {
            m.snapshot(index).map_err(|e| e.to_string())?;
            self.send(Msg::OpDone { op: Op::Snapshot, ok: true });
            return Ok(());
        }
        let ok = self.dev()?.set_snapshot(index as i64).map_err(|e| e.to_string())?;
        self.send(Msg::OpDone { op: Op::Snapshot, ok });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread_without_device() -> (DeviceThread, Receiver<Msg>) {
        let (_cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (msg_tx, msg_rx) = std::sync::mpsc::channel();
        let t = DeviceThread::new(cmd_rx, msg_tx, egui::Context::default());
        (t, msg_rx)
    }

    #[test]
    fn reopen_events_without_device_is_a_no_op() {
        let (mut t, _rx) = thread_without_device();
        assert_eq!(t.reopen_events(), Ok(()));
    }

    #[test]
    fn live_sync_toggle_while_disconnected_sends_nothing() {
        let (mut t, rx) = thread_without_device();
        t.handle(Cmd::SetLiveSync(false));
        assert!(!t.live);
        t.handle(Cmd::SetLiveSync(true));
        assert!(t.live);
        assert!(rx.try_iter().next().is_none(), "no status, no error, no USB access");
    }
}

//! High-level API for the POD Go: the entry point for the UI and tools.
//!
//! [`PodGo`] owns the transport and the three protocol sessions. It is
//! generic over [`Transport`] so it can run against a scripted mock offline.

use std::sync::atomic::{AtomicI64, Ordering};

use crate::error::{Error, Result};
use crate::l6helix::{self, Preset};
use crate::mp::{self, Value, map};
use crate::packets;
use crate::preset::{self, ActiveState, PresetEntry};
use crate::session::{EventSession, Session, WriteSession};
use crate::usb_transport::{DeviceInfo, EventDemux, OP_TIMEOUT_MS, Transport, UsbTransport};

/// Is the object-14 checksum formula confirmed live? While `false`,
/// [`PodGo::active_preset_is_edited`] never risks a false positive.
/// See docs/specs/06-lab-notes.md ("Finding A").
pub const OBJ14_CRC_CONFIRMED: bool = false;

static TX_COUNTER: AtomicI64 = AtomicI64::new(1000);

/// Next write transaction id (key 102), echoed by the device.
pub fn next_tx_id() -> i64 {
    TX_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// `set_param`/`save` echo `{103: 0}` on success.
pub fn write_ok(resp: &[u8]) -> bool {
    packets::decode_open_body(resp).and_then(|b| mp::get(&b, 103).and_then(mp::as_int)) == Some(0)
}

/// The chain dump (op 21) echoes `{103: 1}` when applied; accept 0 or 1.
pub fn chain_write_ok(resp: &[u8]) -> bool {
    matches!(packets::decode_open_body(resp).and_then(|b| mp::get(&b, 103).and_then(mp::as_int)), Some(0 | 1))
}

/// Active blob seal in the object-14 format (HYPOTHESIS, ruled out offline).
pub fn blob_crc_for_obj14(active_blob: &[u8]) -> u32 {
    crc32fast::hash(active_blob)
}

/// Connected POD Go with an open application session.
pub struct PodGo<T: Transport = UsbTransport> {
    /// Keeps event frames that other requests read off the shared IN endpoint (#17).
    t: EventDemux<T>,
    info: Option<DeviceInfo>,
    session: Session,
    write: Option<WriteSession>,
    events: Option<EventSession>,
    read_since_write: bool,
}

impl PodGo<UsbTransport> {
    /// Open USB and execute the handshake.
    pub fn connect() -> Result<Self> {
        let t = UsbTransport::open()?;
        let info = t.info().clone();
        let dev = PodGo::with_transport(t, Some(info))?;
        log::info!("Connected to {}", dev.info.as_ref().map(|i| i.to_string()).unwrap_or_default());
        Ok(dev)
    }
}

impl<T: Transport> PodGo<T> {
    /// Wrap an already-open transport and run the read-channel handshake.
    pub fn with_transport(t: T, info: Option<DeviceInfo>) -> Result<Self> {
        let mut dev = Self {
            t: EventDemux::new(t),
            info,
            session: Session::new(),
            write: None,
            events: None,
            read_since_write: false,
        };
        dev.session.handshake(&mut dev.t)?;
        Ok(dev)
    }

    pub fn info(&self) -> Option<&DeviceInfo> {
        self.info.as_ref()
    }

    pub fn connected(&self) -> bool {
        self.session.is_open()
    }

    /// Access to the raw transport (tools, tests).
    pub fn transport_mut(&mut self) -> &mut T {
        self.t.inner_mut()
    }

    fn require_session(&self) -> Result<()> {
        if self.connected() { Ok(()) } else { Err(Error::NotConnected) }
    }

    /// Names of the pedal setlists.
    pub fn list_setlists(&mut self) -> Result<Vec<String>> {
        self.require_session()?;
        self.read_since_write = true;
        preset::read_setlists(&mut self.t, &mut self.session)
    }

    /// The 128 presets of a setlist (0=Factory, 1=User).
    pub fn list_presets(&mut self, setlist: u8) -> Result<Vec<PresetEntry>> {
        self.require_session()?;
        self.read_since_write = true;
        let stream = preset::stream_presets(&mut self.t, &mut self.session, setlist)?;
        preset::parse_preset_list(&stream.raw)
    }

    /// Setlist/slot/name of the active preset (object 23).
    pub fn active_state(&mut self) -> Result<ActiveState> {
        self.require_session()?;
        self.read_since_write = true;
        preset::read_active_state(&mut self.t, &mut self.session)
    }

    /// Full content of the active preset (object 22).
    pub fn active_preset(&mut self) -> Result<Preset> {
        self.require_session()?;
        self.read_since_write = true;
        preset::read_active_preset(&mut self.t, &mut self.session)
    }

    /// Is the active preset edited-unsaved? Conservative `false` while the
    /// object-14 formula is unconfirmed (no spurious "●").
    pub fn active_preset_is_edited(&mut self) -> Result<bool> {
        self.require_session()?;
        self.read_since_write = true;
        if !OBJ14_CRC_CONFIRMED {
            log::info!("active_preset_is_edited: pending live RE of the object-14 formula; returning false");
            return Ok(false);
        }
        let state = preset::read_active_state(&mut self.t, &mut self.session)?;
        let sums = preset::read_slot_checksums(&mut self.t, &mut self.session, state.setlist)?;
        let buf = preset::read_object(&mut self.t, &mut self.session, preset::OBJ_ACTIVE_PRESET, None)?;
        let blob = l6helix::extract_blob(&buf)?;
        Ok(match sums.get(&state.slot).copied().flatten() {
            Some(stored) => blob_crc_for_obj14(&blob) as i64 != stored,
            None => false,
        })
    }

    /// Open the event channel (spec 04 live sync).
    pub fn open_event_channel(&mut self) -> Result<()> {
        self.require_session()?;
        let mut ev = EventSession::new();
        ev.handshake(&mut self.t)?;
        self.t.clear_kept(); // frames of the old channel must not be ACKed
        self.events = Some(ev);
        Ok(())
    }

    pub fn event_channel_open(&self) -> bool {
        self.events.as_ref().is_some_and(EventSession::is_open)
    }

    /// Poll the event channel once; returns raw frames of pending events.
    pub fn poll_event(&mut self) -> Result<Vec<Vec<u8>>> {
        match self.events.as_mut() {
            Some(ev) => {
                let kept = self.t.take_kept();
                ev.poll(&mut self.t, kept)
            }
            None => Ok(Vec::new()),
        }
    }

    /// Open the write channel (src=0x1080, dst=0x03ED) with its handshake.
    pub fn write_connect(&mut self) -> Result<()> {
        self.require_session()?;
        let mut ws = WriteSession::new();
        ws.handshake(&mut self.t)?;
        self.write = Some(ws);
        self.read_since_write = false;
        log::info!("Write channel opened");
        Ok(())
    }

    fn ensure_write(&mut self) -> Result<()> {
        if self.write.is_none() || self.read_since_write {
            self.write_connect()?;
        }
        Ok(())
    }

    fn send_write(&mut self, payload: &Value) -> Result<Vec<u8>> {
        self.ensure_write()?;
        let ws = self.write.as_mut().expect("ensured");
        ws.send_write(&mut self.t, payload, 0x04)
    }

    /// Run a write op with one forced-reconnect retry.
    fn write_with_retry(&mut self, what: &str, payload: impl Fn() -> Value) -> Result<bool> {
        for attempt in 0..2 {
            let resp = self.send_write(&payload())?;
            if write_ok(&resp) {
                log::info!("{what} → true");
                return Ok(true);
            }
            log::warn!("{what} → attempt {} failed", attempt + 1);
            self.read_since_write = true; // force reconnect on retry
        }
        log::warn!("{what} → false (after retry)");
        Ok(false)
    }

    /// Switch to another preset (read channel).
    pub fn change_preset(&mut self, setlist: i64, slot: i64) -> bool {
        let seq = self.session.advance_seq();
        let payload = map([
            (102, Value::from(next_tx_id())),
            (100, Value::from(1)),
            (101, map([(107, Value::from(setlist)), (101, Value::from(slot))])),
        ]);
        let res = packets::build_vendor_open(packets::OPEN_PRESETS, &payload, seq)
            .and_then(|pkt| self.t.request(&pkt, OP_TIMEOUT_MS).map_err(Error::from));
        if let Err(e) = res {
            log::warn!("change_preset: error (setlist={setlist} slot={slot}): {e}");
            return false;
        }
        true
    }

    /// Switch to snapshot `idx` (0-3).
    pub fn set_snapshot(&mut self, idx: i64) -> Result<bool> {
        let resp = self.send_write(&map([
            (102, Value::from(next_tx_id())),
            (100, Value::from(88)),
            (101, map([(92, Value::from(idx))])),
        ]))?;
        Ok(write_ok(&resp))
    }

    /// Set a continuous parameter. `block_index` = raw DSP_CHAIN index;
    /// `param_idx` travels in key 28 (key 26 is constant 0).
    pub fn set_param(&mut self, block_index: usize, param_idx: usize, value: f64) -> Result<bool> {
        self.write_with_retry(&format!("set_param(blk={block_index}, idx={param_idx}, val={value:.4})"), || {
            map([
                (102, Value::from(next_tx_id())),
                (100, Value::from(30)),
                (
                    101,
                    map([
                        (98, Value::from(block_index as i64)),
                        (29, Value::Boolean(true)),
                        (26, Value::from(0)),
                        (28, Value::from(param_idx as i64)),
                        (119, Value::F64(value)),
                    ]),
                ),
            ])
        })
    }

    /// Change the model of the block at `block_index` (op 40).
    pub fn set_model(&mut self, block_index: usize, wire_id: i64, no_snapshot_bypass: bool) -> Result<bool> {
        self.write_with_retry(&format!("set_model(blk={block_index}, wire_id={wire_id})"), || {
            map([
                (102, Value::from(next_tx_id())),
                (100, Value::from(40)),
                (
                    101,
                    map([
                        (98, Value::from(block_index as i64)),
                        (
                            100,
                            map([
                                (23, Value::Boolean(no_snapshot_bypass)),
                                (25, Value::from(wire_id)),
                                (26, Value::from(-1)),
                            ]),
                        ),
                    ]),
                ),
            ])
        })
    }

    /// Dump the full chain (op 21) — structural edits (move/add/remove).
    /// A fresh write session is forced before each dump.
    pub fn write_chain_blob(&mut self, blob: &[u8], block_index: Option<usize>) -> Result<bool> {
        self.read_since_write = true;
        for attempt in 0..2 {
            self.ensure_write()?;
            let payload = map([
                (102, Value::from(next_tx_id())),
                (100, Value::from(21)),
                (101, map([(110, Value::Binary(blob.to_vec()))])),
            ]);
            let ws = self.write.as_mut().expect("ensured");
            let resp = ws.send_write_chunked(&mut self.t, &payload, 0x04)?;
            if chain_write_ok(&resp) {
                self.apply_edit(block_index);
                log::info!("write_chain_blob({} B) → true", blob.len());
                return Ok(true);
            }
            log::warn!("write_chain_blob({} B) → attempt {} failed", blob.len(), attempt + 1);
            self.read_since_write = true;
        }
        Ok(false)
    }

    /// Save the edit buffer to `slot` of `setlist` under `name`.
    pub fn save_preset(&mut self, setlist: i64, slot: i64, name: &str) -> Result<bool> {
        self.write_with_retry(&format!("save_preset(setlist={setlist}, slot={slot}, name={name:?})"), || {
            map([
                (102, Value::from(next_tx_id())),
                (100, Value::from(71)),
                (101, map([(107, Value::from(setlist)), (108, Value::from(slot)), (109, mp::nul_str(name))])),
            ])
        })
    }

    /// Post-edit "apply/refresh" (ops 33, 23, 22) that POD Go Edit sends so
    /// the pedal refreshes footswitch LEDs. Best-effort.
    fn apply_edit(&mut self, block_index: Option<usize>) {
        let Some(ws) = self.write.as_mut() else { return };
        if let Some(b) = block_index {
            let p = map([
                (102, Value::from(next_tx_id())),
                (100, Value::from(33)),
                (101, map([(102, Value::from(b as i64))])),
            ]);
            if let Err(e) = ws.send_write(&mut self.t, &p, 0x04) {
                log::warn!("apply_edit op 33 failed: {e}");
            }
        }
        for op in [23, 22] {
            let p = map([(102, Value::from(next_tx_id())), (100, Value::from(op)), (101, Value::Nil)]);
            if let Err(e) = ws.send_write(&mut self.t, &p, 0x04) {
                log::warn!("apply_edit op {op} failed: {e}");
            }
        }
    }
}

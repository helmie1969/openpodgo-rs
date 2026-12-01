//! Application-level sessions: handshakes, sequence numbers and stream cursors.
//!
//! Three logical channels share the USB endpoints:
//! - [`Session`]       read channel  0x1001 → 0x03EF (preset operations)
//! - [`WriteSession`]  write channel 0x1080 → 0x03ED (own cursor)
//! - [`EventSession`]  event channel 0x1002 → 0x03F0 (polled notifications)
//!
//! Sessions hold only protocol state; the transport is passed per call so a
//! single owner ([`crate::device::PodGo`]) controls the USB handle.

use std::thread::sleep;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::mp::Value;
use crate::packets;
use crate::usb_transport::{DRAIN_TIMEOUT_MS, OP_TIMEOUT_MS, Transport, TransportError, is_event_data};

pub const MAX_INIT_ATTEMPTS: u32 = 5;
pub const BACKOFF_BASE_MS: u64 = 300;

/// Summary of a write channel frame for debug logs.
pub fn frame_desc(p: &[u8]) -> String {
    if p.len() < 16 {
        return format!("len={} <16B {:02x?}", p.len(), p);
    }
    let cursor = u32::from_le_bytes(p[12..16].try_into().unwrap());
    format!(
        "len={:4} cmd={:#04x} seq={:3} cursor={:#08x} src={:02x?}->{:02x?} sub={:02x?}",
        p.len(),
        p[11],
        p[9],
        cursor,
        &p[4..6],
        &p[6..8],
        p.get(16..20).unwrap_or(&[])
    )
}

fn with_retries<F>(what: &str, mut attempt_fn: F) -> Result<()>
where
    F: FnMut() -> std::result::Result<(), TransportError>,
{
    let mut last: Option<TransportError> = None;
    for attempt in 0..MAX_INIT_ATTEMPTS {
        match attempt_fn() {
            Ok(()) => {
                log::info!("{what} completed (attempt {})", attempt + 1);
                return Ok(());
            }
            Err(e) => {
                let wait = BACKOFF_BASE_MS * (1 << attempt);
                log::warn!("{what} attempt {} failed ({e}); retrying in {wait} ms", attempt + 1);
                last = Some(e);
                sleep(Duration::from_millis(wait));
            }
        }
    }
    Err(Error::Session(format!(
        "{what} failed after {MAX_INIT_ATTEMPTS} attempts: {}",
        last.map(|e| e.to_string()).unwrap_or_default()
    )))
}

/// Read-channel session state.
#[derive(Debug)]
pub struct Session {
    seq: u8,
    open: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    /// Short handshake timeout: the device ignores the first post-connection
    /// attempt, so we fail fast and retry instead of waiting 2 s per packet.
    pub const HANDSHAKE_TIMEOUT_MS: u64 = 300;

    pub fn new() -> Self {
        Self { seq: packets::FIRST_APP_SEQ, open: false }
    }

    pub fn seq(&self) -> u8 {
        self.seq
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Return the current seq and advance the counter (wraps 0xFF→0x00).
    pub fn advance_seq(&mut self) -> u8 {
        let cur = self.seq;
        self.seq = packets::next_seq(self.seq);
        cur
    }

    /// 5-packet init with drain + exponential backoff. Required before each
    /// major operation (list_setlists, stream_presets, read_object).
    pub fn handshake(&mut self, t: &mut dyn Transport) -> Result<()> {
        with_retries("Handshake", || {
            t.drain(DRAIN_TIMEOUT_MS);
            for pkt in packets::HANDSHAKE_SEQUENCE {
                t.request(pkt, Self::HANDSHAKE_TIMEOUT_MS)?;
            }
            Ok(())
        })?;
        self.seq = packets::FIRST_APP_SEQ;
        self.open = true;
        Ok(())
    }
}

/// Write-channel session (src=0x1080, dst=0x03ED) with its own cursor.
#[derive(Debug, Default)]
pub struct WriteSession {
    seq: u8,
    open: bool,
    /// Position in the write stream. The device validates the cursor against
    /// its own position and discards (ACKing) mispositioned commands.
    cursor: u32,
}

impl WriteSession {
    pub const WRITE_HANDSHAKE: &'static [u8] = &[
        0x0c, 0x00, 0x00, 0x28, 0x80, 0x10, 0xed, 0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x21, 0x00, 0x10,
        0x00, 0x00,
    ];
    /// byte[18]=0x06: POD Go session type; byte[24]=0x06: msgpack body.
    pub const WRITE_OPEN_1: &'static [u8] = &[
        0x11, 0x00, 0x00, 0x18, 0x80, 0x10, 0xed, 0x03, 0x00, 0x02, 0x00, 0x04, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
        0x06, 0x00, 0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    ];
    pub const WRITE_CHUNK_1: &'static [u8] =
        &[0x08, 0x00, 0x00, 0x18, 0x80, 0x10, 0xed, 0x03, 0x00, 0x03, 0x00, 0x08, 0x09, 0x10, 0x00, 0x00];
    pub const WRITE_OPEN_2: &'static [u8] = &[
        0x19, 0x00, 0x00, 0x18, 0x80, 0x10, 0xed, 0x03, 0x00, 0x04, 0x00, 0x04, 0x09, 0x10, 0x00, 0x00, 0x01, 0x00,
        0x06, 0x00, 0x09, 0x00, 0x00, 0x00, 0x83, 0x66, 0xcd, 0x03, 0xe8, 0x64, 0x4c, 0x65, 0x80, 0x00, 0x00, 0x00,
    ];
    /// Per-read timeout when draining write command responses.
    pub const WRITE_DRAIN_MS: u64 = 250;
    /// Shorter timeout between fragmented frames (op 21 flow-control grants).
    pub const WRITE_CHUNK_DRAIN_MS: u64 = 80;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn seq(&self) -> u8 {
        self.seq
    }

    pub fn cursor(&self) -> u32 {
        self.cursor
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn advance_seq(&mut self) -> u8 {
        let cur = self.seq;
        self.seq = self.seq.wrapping_add(1);
        cur
    }

    /// 4-packet handshake; the cursor settles at WRITE_OPEN_2's cursor plus
    /// the advance of its response (object 76).
    pub fn handshake(&mut self, t: &mut dyn Transport) -> Result<()> {
        let open2_cursor = u32::from_le_bytes(Self::WRITE_OPEN_2[12..16].try_into().unwrap());
        let mut last_resp = Vec::new();
        with_retries("Write handshake", || {
            t.drain(DRAIN_TIMEOUT_MS); // clear residual keepalives from the read channel
            for pkt in [Self::WRITE_HANDSHAKE, Self::WRITE_OPEN_1, Self::WRITE_CHUNK_1, Self::WRITE_OPEN_2] {
                last_resp = t.request(pkt, OP_TIMEOUT_MS)?;
            }
            Ok(())
        })?;
        self.seq = 0x05;
        self.cursor = open2_cursor + packets::write_cursor_advance(&last_resp);
        self.open = true;
        log::info!("write channel cursor={:#06x}", self.cursor);
        Ok(())
    }

    /// Send a write command at the current cursor and return its framed echo.
    ///
    /// The device answers with several frames (16 B acks and a framed echo
    /// `{102, 103, 104}` carrying the status). ALL must be drained: leaving
    /// one unread desynchronizes the next command.
    pub fn send_write(&mut self, t: &mut dyn Transport, payload: &Value, cmd: u8) -> Result<Vec<u8>> {
        let seq = self.advance_seq();
        let pkt = packets::build_vendor_write(payload, seq, cmd, self.cursor)?;
        t.write(&pkt, OP_TIMEOUT_MS)?;
        self.cursor = self.cursor.wrapping_add(8 + u16::from_le_bytes([pkt[20], pkt[21]]) as u32);
        let mut echo = Vec::new();
        while let Ok(resp) = t.read(Self::WRITE_DRAIN_MS) {
            if resp.len() > 24 && packets::is_framed_write_response(&resp) {
                echo = resp;
            }
        }
        Ok(echo)
    }

    /// Send a large fragmented payload (op 21, dump the chain).
    pub fn send_write_chunked(&mut self, t: &mut dyn Transport, payload: &Value, cmd: u8) -> Result<Vec<u8>> {
        let body_len = crate::mp::pack(payload, crate::mp::PACK_F32_RAW).len();
        let frames = packets::build_vendor_write_chunked(payload, self.seq, self.cursor, cmd);
        self.seq = self.seq.wrapping_add(frames.len() as u8);
        log::debug!("send_write_chunked: {} frames, {body_len} B body, cursor={:#08x}", frames.len(), self.cursor);
        let mut echo = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            log::debug!("  OUT[{i}] {}", frame_desc(frame));
            t.write(frame, OP_TIMEOUT_MS)?;
            while let Ok(resp) = t.read(Self::WRITE_CHUNK_DRAIN_MS) {
                log::debug!("  IN      {}", frame_desc(&resp));
                if resp.len() > 24 && packets::is_framed_write_response(&resp) {
                    echo = resp;
                }
            }
        }
        self.cursor = self.cursor.wrapping_add(8 + body_len as u32);
        Ok(echo)
    }
}

/// Pedal event channel (src=0x1002, dst=0x03F0) — spec 04 live sync.
///
/// Polled: `poll()` sends a cmd=0x10 keepalive; if the device has an event it
/// answers with a cmd=0x04 data frame, which is ACKed with cmd=0x08 to advance
/// the cursor. Without polling the device pushes nothing.
#[derive(Debug)]
pub struct EventSession {
    seq: u8,
    cursor: u32,
    open: bool,
}

impl Default for EventSession {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSession {
    pub const POLL_TIMEOUT_MS: u64 = 200;

    pub fn new() -> Self {
        Self { seq: 0, cursor: packets::EVENT_REST_CURSOR, open: false }
    }

    pub fn cursor(&self) -> u32 {
        self.cursor
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn advance_seq(&mut self) -> u8 {
        let cur = self.seq;
        self.seq = self.seq.wrapping_add(1);
        cur
    }

    /// Open the event channel (3 packets) and leave the cursor at rest.
    pub fn handshake(&mut self, t: &mut dyn Transport) -> Result<()> {
        with_retries("Event channel open", || {
            t.drain(DRAIN_TIMEOUT_MS);
            for pkt in [packets::EVENT_HANDSHAKE, packets::EVENT_OPEN, packets::EVENT_CHUNK] {
                t.request(pkt, OP_TIMEOUT_MS)?;
            }
            Ok(())
        })?;
        self.seq = 0x04;
        self.cursor = packets::EVENT_REST_CURSOR;
        self.open = true;
        Ok(())
    }

    /// Poll the event channel and drain the burst of pending events.
    /// Returns the raw data frames (empty if only a keepalive was received).
    ///
    /// `kept` are event frames that other requests read off the shared IN
    /// endpoint since the last poll (see [`EventDemux`](crate::usb_transport::EventDemux)).
    /// They come first: the cursor advances over all of them and one ACK
    /// confirms them, which also asks the pedal for the next event. Without
    /// kept frames a cmd=0x10 keepalive starts the poll as before.
    pub fn poll(&mut self, t: &mut dyn Transport, kept: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>> {
        if !self.open {
            return Ok(Vec::new());
        }
        let mut frames = Vec::new();
        if kept.is_empty() {
            let poll = packets::build_event_poll(self.advance_seq(), self.cursor);
            t.write(&poll, OP_TIMEOUT_MS)?;
        } else {
            for f in kept {
                self.cursor = self.cursor.wrapping_add(packets::event_cursor_advance(&f));
                frames.push(f);
            }
            let ack = packets::build_event_ack(self.advance_seq(), self.cursor);
            t.write(&ack, OP_TIMEOUT_MS)?;
        }
        while let Ok(resp) = t.read(Self::POLL_TIMEOUT_MS) {
            // Only data frames from the event channel (src=0x03F0, cmd=0x04).
            if !is_event_data(&resp) {
                break;
            }
            self.cursor = self.cursor.wrapping_add(packets::event_cursor_advance(&resp));
            frames.push(resp);
            let ack = packets::build_event_ack(self.advance_seq(), self.cursor);
            t.write(&ack, OP_TIMEOUT_MS)?;
        }
        Ok(frames)
    }
}

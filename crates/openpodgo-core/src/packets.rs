//! Packet templates for the Helix/HX family vendor protocol.
//!
//! Templates come from the reverse engineering published by openhx (HX Stomp
//! XL) and were adjusted for POD Go. All multibyte integers are little-endian.
//!
//! Every packet shares an 8-byte transport header:
//!
//! ```text
//! byte 0     body length after the fixed offset
//! byte 1-2   0x00 0x00
//! byte 3     "magic": 0x18 standard Line 6, 0x28 only in HANDSHAKE
//! byte 4-5   source   (0x1001  -> 01 10)
//! byte 6-7   dest     (0x03EF  -> EF 03)
//! byte 9     sequence number (seq)
//! byte 11    command code (cmd)
//! ```
//!
//! Only the fields known to vary (seq, cursor, offset) are parameterized.

use crate::error::{Result, invalid};
use crate::mp::{self, PACK_F32, PACK_F32_RAW, PACK_PLAIN, Value};

pub const SRC: u16 = 0x1001;
pub const DST: u16 = 0x03EF;

// --- Session handshake (5 packets) ---

pub const HANDSHAKE: &[u8] = &[
    0x0c, 0x00, 0x00, 0x28, 0x01, 0x10, 0xef, 0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x21,
    0x00, 0x10, 0x00, 0x00,
];
pub const SESSION_OPEN_1: &[u8] = &[
    0x11, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x02, 0x00, 0x04, 0x00, 0x10, 0x00, 0x00,
    0x01, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
];
pub const SESSION_CHUNK_1: &[u8] = &[
    0x08, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x03, 0x00, 0x08, 0x09, 0x10, 0x00, 0x00,
];
pub const SESSION_OPEN_2: &[u8] = &[
    0x1a, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x04, 0x00, 0x04, 0x09, 0x10, 0x00, 0x00,
    0x01, 0x00, 0x02, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x83, 0x66, 0xcd, 0x03, 0xe8, 0x64, 0xcc, 0xfe,
    0x65, 0x80, 0x00, 0x00,
];
pub const SESSION_CHUNK_2: &[u8] = &[
    0x08, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x05, 0x00, 0x08, 0x1a, 0x10, 0x00, 0x00,
];

/// The 5 init packets in order; a response is read (and discarded) after each.
pub const HANDSHAKE_SEQUENCE: [&[u8]; 5] =
    [HANDSHAKE, SESSION_OPEN_1, SESSION_CHUNK_1, SESSION_OPEN_2, SESSION_CHUNK_2];

/// First seq available for application commands after the handshake.
pub const FIRST_APP_SEQ: u8 = 0x06;

// --- Preset listing / streaming ---

pub const OPEN_PRESETS: &[u8] = &[
    0x19, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x06, 0x00, 0x04, 0x1a, 0x10, 0x00, 0x00,
    0x01, 0x00, 0x02, 0x00, 0x09, 0x00, 0x00, 0x00, 0x83, 0x66, 0xcd, 0x03, 0xe9, 0x64, 0x00, 0x65,
    0xc0, 0x00, 0x00, 0x00,
];
pub const OPEN_STREAM: &[u8] = &[
    0x1d, 0x00, 0x00, 0x18, 0x01, 0x10, 0xef, 0x03, 0x00, 0x07, 0x00, 0x0c, 0x38, 0x10, 0x00, 0x00,
    0x01, 0x00, 0x02, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x83, 0x66, 0xcd, 0x03, 0xea, 0x64, 0x01, 0x65,
    0x82, 0x6b, 0x00, 0x65, 0x02, 0x00, 0x00, 0x00,
];
/// Byte of OPEN_STREAM that selects the setlist (0=Factory, 1=User).
pub const OPEN_STREAM_SETLIST_BYTE: usize = 34;

/// OPEN_STREAM pointing to a specific setlist (0=Factory, 1=User).
pub fn build_open_stream(setlist: u8) -> Vec<u8> {
    let mut pkt = OPEN_STREAM.to_vec();
    pkt[OPEN_STREAM_SETLIST_BYTE] = setlist;
    pkt
}

pub const CHUNK_FIRST_SEQ: u8 = 0x08;
/// Base offset of the preset stream (POD Go starts at 0x1000).
pub const CHUNK_FIRST_OFFSET: u32 = 0x0000_1000;
pub const CHUNK_OFFSET_STEP: u32 = 0x0100;
/// Bytes of "fresh window" per chunk (the rest of a 512 B transfer repeats).
pub const CHUNK_WINDOW: usize = CHUNK_OFFSET_STEP as usize;
/// Expected number of preset slots per setlist.
pub const PRESET_COUNT: usize = 128;
/// Maximum chunks to request as a safeguard.
pub const MAX_CHUNKS: usize = 64;
/// Header of data responses; the payload starts at this byte.
pub const RESPONSE_HEADER_LEN: usize = 16;
/// Header of the FIRST packet of a data message (16 transport + 8 sub-header).
pub const FIRST_DATA_HEADER_LEN: usize = 24;
/// MessagePack array16 marker for 128 elements.
pub const PRESET_ARRAY_MARKER: [u8; 3] = [0xDC, 0x00, 0x80];
/// Key of the internal map of each preset that contains the name.
pub const PRESET_NAME_KEY: u8 = 109;

/// 16-byte chunk request packet on the read channel.
pub fn build_chunk_request(seq: u8, offset: u32) -> [u8; 16] {
    let o = offset.to_le_bytes();
    [0x08, 0x00, 0x00, 0x18, 0x01, 0x10, 0xEF, 0x03, 0x00, seq, 0x00, 0x08, o[0], o[1], o[2], o[3]]
}

/// Next sequence number, wrapping 0xFF -> 0x00.
pub fn next_seq(seq: u8) -> u8 {
    seq.wrapping_add(1)
}

// --- Generic builder for "open" packets ---

/// Constant sub-header of open packets: `01 00 02 00` + len LE u16 + `00 00`.
pub const VENDOR_OPEN_SUBHEADER: [u8; 4] = [0x01, 0x00, 0x02, 0x00];

/// OPEN_*-style packet (cmd 0x04/0x0C) with a different MessagePack payload.
///
/// Keeps the template's cmd (byte 11) and cursor (bytes 12-15); recalculates
/// byte 0, seq, the sub-header length and the zero padding to a multiple of 4.
/// Map order is preserved on the wire: use `{102, 100, 101}` like the templates.
pub fn build_vendor_open(template: &[u8], payload: &Value, seq: u8) -> Result<Vec<u8>> {
    let body = mp::pack(payload, PACK_PLAIN);
    if 16 + body.len() > 0xFF {
        return Err(invalid(format!("payload too long for byte 0: {} B", body.len())));
    }
    let pad = (4 - body.len() % 4) % 4;
    let mut pkt = template[..16].to_vec();
    pkt[0] = (16 + body.len()) as u8;
    pkt[9] = seq;
    pkt.extend_from_slice(&VENDOR_OPEN_SUBHEADER);
    pkt.extend_from_slice(&(body.len() as u16).to_le_bytes());
    pkt.extend_from_slice(&[0, 0]);
    pkt.extend_from_slice(&body);
    pkt.extend(std::iter::repeat_n(0u8, pad));
    Ok(pkt)
}

/// Known OUT templates, for labeling captures.
pub const KNOWN_TEMPLATES: &[(&str, &[u8])] = &[
    ("HANDSHAKE", HANDSHAKE),
    ("SESSION_OPEN_1", SESSION_OPEN_1),
    ("SESSION_CHUNK_1", SESSION_CHUNK_1),
    ("SESSION_OPEN_2", SESSION_OPEN_2),
    ("SESSION_CHUNK_2", SESSION_CHUNK_2),
    ("OPEN_PRESETS", OPEN_PRESETS),
    ("OPEN_STREAM", OPEN_STREAM),
];

fn mask_variable_bytes(pkt: &[u8], name: &str) -> Vec<u8> {
    let mut b = pkt.to_vec();
    if b.len() > 9 {
        b[9] = 0;
    }
    if name == "OPEN_STREAM" && b.len() > OPEN_STREAM_SETLIST_BYTE {
        b[OPEN_STREAM_SETLIST_BYTE] = 0;
    }
    b
}

/// Label a captured OUT packet: known template or description.
pub fn identify_command(payload: &[u8]) -> String {
    for (name, tpl) in KNOWN_TEMPLATES {
        if mask_variable_bytes(payload, name) == mask_variable_bytes(tpl, name) {
            return name.to_string();
        }
    }
    if payload.len() == 16 && payload[11] == 0x08 {
        let offset = u32::from_le_bytes(payload[12..16].try_into().unwrap());
        return format!("CHUNK_REQUEST(offset={offset:#x})");
    }
    if payload.len() > 11 {
        return format!("UNKNOWN(cmd={:#04x}, len={})", payload[11], payload.len());
    }
    format!("SHORT(len={})", payload.len())
}

/// MessagePack body of an open-style packet, or `None` if not applicable.
///
/// Accepts sub-header `01 00` (requests) and `00 00` (write channel responses).
pub fn decode_open_body(payload: &[u8]) -> Option<Value> {
    if payload.len() < 24 || !(payload[16..18] == [0x01, 0x00] || payload[16..18] == [0x00, 0x00]) {
        return None;
    }
    let body_len = u16::from_le_bytes([payload[20], payload[21]]) as usize;
    let body = payload.get(24..24 + body_len)?;
    mp::unpack(body).ok()
}

// --- Device write (spec 03, channel 0x1080 → 0x03ED) ---

pub const WRITE_SRC: u16 = 0x1080;
pub const WRITE_DST: u16 = 0x03ED;
pub const WRITE_SUBHEADER: [u8; 4] = [0x01, 0x00, 0x06, 0x00];
pub const WRITE_FIRST_APP_SEQ: u8 = 0x06;
/// Default "warm" write cursor (from captures). Tracked per session in practice.
pub const WRITE_DEFAULT_CURSOR: u32 = 0x0000_203F;
/// Sub-headers that mark a framed response (with body_len in 20:22).
pub const WRITE_FRAMED_SUBHEADERS: [[u8; 4]; 2] = [[0x00, 0x00, 0x06, 0x00], [0x01, 0x00, 0x06, 0x00]];

pub fn is_framed_write_response(resp: &[u8]) -> bool {
    resp.len() >= 20 && WRITE_FRAMED_SUBHEADERS.iter().any(|s| resp[16..20] == *s)
}

fn write_header(pkt: &mut [u8], seq: u8, cmd: u8, cursor: u32, src: u16, dst: u16) {
    pkt[3] = 0x18;
    pkt[4..6].copy_from_slice(&src.to_le_bytes());
    pkt[6..8].copy_from_slice(&dst.to_le_bytes());
    pkt[9] = seq;
    pkt[11] = cmd;
    pkt[12..16].copy_from_slice(&cursor.to_le_bytes());
}

/// Single-frame write command on the write channel.
pub fn build_vendor_write(payload: &Value, seq: u8, cmd: u8, cursor: u32) -> Result<Vec<u8>> {
    let body = mp::pack(payload, PACK_F32);
    if 16 + body.len() > 0xFF {
        return Err(invalid(format!("payload too long: {} B", body.len())));
    }
    let pad = (4 - body.len() % 4) % 4;
    let mut pkt = vec![0u8; 16];
    pkt[0] = (16 + body.len()) as u8;
    write_header(&mut pkt, seq, cmd, cursor, WRITE_SRC, WRITE_DST);
    pkt.extend_from_slice(&WRITE_SUBHEADER);
    pkt.extend_from_slice(&(body.len() as u16).to_le_bytes());
    pkt.extend_from_slice(&[0, 0]);
    pkt.extend_from_slice(&body);
    pkt.extend(std::iter::repeat_n(0u8, pad));
    Ok(pkt)
}

/// Max bytes per fragmented write frame.
pub const WRITE_FRAME_MAX: usize = 512;

/// Fragment a large payload into write channel frames (op 21, chain dump).
///
/// The first frame carries header(16) + sub-header `01 00 06 00` + total_len
/// (u32 LE) + data; continuation frames carry only header + data. All share
/// the same `cursor` with incremental `seq`, padded to a multiple of 4. Bytes
/// are packed with a raw/str header (`use_bin_type=False`) like the pedal does.
pub fn build_vendor_write_chunked(payload: &Value, seq: u8, cursor: u32, cmd: u8) -> Vec<Vec<u8>> {
    let body = mp::pack(payload, PACK_F32_RAW);
    let total = body.len();
    let mut frames = Vec::new();
    let mut pos = 0;
    let mut seq = seq;
    let mut first = true;
    while first || pos < total {
        let mut prefix = Vec::new();
        if first {
            prefix.extend_from_slice(&WRITE_SUBHEADER);
            prefix.extend_from_slice(&(total as u32).to_le_bytes());
        }
        let room = WRITE_FRAME_MAX - 16 - prefix.len();
        let end = (pos + room).min(total);
        let mut data = prefix;
        data.extend_from_slice(&body[pos..end]);
        let pad = (4 - data.len() % 4) % 4;
        data.extend(std::iter::repeat_n(0u8, pad));
        let mut frame = vec![0u8; 16];
        frame[0..2].copy_from_slice(&((8 + data.len()) as u16).to_le_bytes());
        write_header(&mut frame, seq, cmd, cursor, WRITE_SRC, WRITE_DST);
        frame.extend_from_slice(&data);
        frames.push(frame);
        pos = end;
        seq = seq.wrapping_add(1);
        first = false;
    }
    frames
}

/// 16 B chunk-read on the write channel (cmd=0x08).
pub fn build_write_chunk(seq: u8, cursor: u32) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = 0x08;
    write_header(&mut p, seq, 0x08, cursor, WRITE_SRC, WRITE_DST);
    p
}

/// How much the write stream cursor advances after a response.
pub fn write_cursor_advance(resp: &[u8]) -> u32 {
    if resp.len() <= 16 {
        return 0;
    }
    if is_framed_write_response(resp) {
        return 8 + u16::from_le_bytes([resp[20], resp[21]]) as u32;
    }
    (resp.len() - 16) as u32
}

// --- Event channel (spec 04, src=0x1002 → dst=0x03F0) ---

pub const EVENT_SRC: u16 = 0x1002;
pub const EVENT_DST: u16 = 0x03F0;

pub const EVENT_HANDSHAKE: &[u8] = &[
    0x0c, 0x00, 0x00, 0x28, 0x02, 0x10, 0xf0, 0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x21,
    0x00, 0x10, 0x00, 0x00,
];
pub const EVENT_OPEN: &[u8] = &[
    0x11, 0x00, 0x00, 0x18, 0x02, 0x10, 0xf0, 0x03, 0x00, 0x02, 0x00, 0x04, 0x00, 0x10, 0x00, 0x00,
    0x01, 0x00, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
];
pub const EVENT_CHUNK: &[u8] = &[
    0x08, 0x00, 0x00, 0x18, 0x02, 0x10, 0xf0, 0x03, 0x00, 0x03, 0x00, 0x08, 0x09, 0x10, 0x00, 0x00,
];
/// Rest cursor after opening (cursor field of EVENT_CHUNK).
pub const EVENT_REST_CURSOR: u32 = 0x1009;

fn event_packet(seq: u8, cmd: u8, cursor: u32) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = 0x08;
    write_header(&mut p, seq, cmd, cursor, EVENT_SRC, EVENT_DST);
    p
}

/// cmd=0x10 keepalive for the event channel (host → device).
pub fn build_event_poll(seq: u8, cursor: u32) -> [u8; 16] {
    event_packet(seq, 0x10, cursor)
}

/// cmd=0x08 ack that advances the cursor after receiving an event.
pub fn build_event_ack(seq: u8, cursor: u32) -> [u8; 16] {
    event_packet(seq, 0x08, cursor)
}

/// Event channel cursor advance after a received frame.
pub fn event_cursor_advance(resp: &[u8]) -> u32 {
    if resp.len() <= 16 {
        return 0;
    }
    8 + u16::from_le_bytes([resp[20], resp[21]]) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp::map;

    #[test]
    fn chunk_request_layout() {
        let p = build_chunk_request(0x08, 0x1000);
        assert_eq!(p[9], 0x08);
        assert_eq!(&p[12..16], &[0x00, 0x10, 0x00, 0x00]);
        assert_eq!(identify_command(&p), "CHUNK_REQUEST(offset=0x1000)");
    }

    #[test]
    fn vendor_open_reproduces_open_stream() {
        // OPEN_STREAM's body is {102: 1002, 100: 1, 101: {107: 0, 101: 2}}.
        let payload = map([
            (102, Value::from(1002)),
            (100, Value::from(1)),
            (101, map([(107, Value::from(0)), (101, Value::from(2))])),
        ]);
        let pkt = build_vendor_open(OPEN_STREAM, &payload, 0x07).unwrap();
        assert_eq!(pkt, OPEN_STREAM);
        assert_eq!(decode_open_body(&pkt).unwrap(), payload);
    }

    #[test]
    fn event_templates_match_builders() {
        assert_eq!(event_packet(0x03, 0x08, EVENT_REST_CURSOR), EVENT_CHUNK);
        assert_eq!(identify_command(OPEN_PRESETS), "OPEN_PRESETS");
        assert_eq!(identify_command(&build_open_stream(1)), "OPEN_STREAM");
    }

    #[test]
    fn chunked_roundtrip() {
        let blob = Value::Binary((0..3000u32).map(|i| i as u8).collect());
        let payload = map([(102, Value::from(1001)), (100, Value::from(21)), (101, map([(110, blob)]))]);
        let frames = build_vendor_write_chunked(&payload, 5, 0x2000, 0x04);
        assert!(frames.len() > 1);
        let body = mp::pack(&payload, PACK_F32_RAW);
        let mut data = Vec::new();
        for (i, f) in frames.iter().enumerate() {
            assert!(f.len() <= WRITE_FRAME_MAX);
            assert_eq!(f[9], 5u8.wrapping_add(i as u8));
            let start = if i == 0 { 24 } else { 16 };
            data.extend_from_slice(&f[start..]);
        }
        assert_eq!(&data[..body.len()], &body[..]);
        assert_eq!(u32::from_le_bytes(frames[0][20..24].try_into().unwrap()) as usize, body.len());
    }
}

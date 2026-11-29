//! Preset reading and decoding (device MessagePack stream).
//!
//! Paginated streaming of the 128-preset array, vendor object dumps (objects
//! 14/22/23) and the bridge to `.pgp` JSON files.

use std::collections::BTreeMap;
use std::path::Path;

use crate::error::{Result, decode_err};
use crate::l6helix;
use crate::mp::{self, Value};
use crate::packets;
use crate::session::Session;
use crate::usb_transport::{OP_TIMEOUT_MS, Transport};

/// A preset listing entry. `slot` = position in the setlist (= Program
/// Change); `index` = stable device ID (differs from slot in reordered User).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetEntry {
    pub index: u16,
    pub name: String,
    pub slot: usize,
}

/// Raw preset stream dump, not yet decoded.
#[derive(Clone, Debug, Default)]
pub struct PresetStream {
    pub raw: Vec<u8>,
    pub chunks: usize,
    pub chunk_payloads: Vec<Vec<u8>>,
}

/// Names of the pedal setlists (e.g. `["Factory", "User"]`).
pub fn read_setlists(t: &mut dyn Transport, s: &mut Session) -> Result<Vec<String>> {
    s.handshake(t)?;
    let resp = t.request(packets::OPEN_PRESETS, OP_TIMEOUT_MS)?;
    Ok(parse_setlists(&resp))
}

/// Extract setlist names from the OPEN_PRESETS response: a fixmap whose key
/// 104 is an array of maps `{0: "name\0"}`.
pub fn parse_setlists(resp: &[u8]) -> Vec<String> {
    let Some(start) = resp.windows(2).position(|w| w == [0x83, 0x66]) else {
        return Vec::new();
    };
    let Ok(outer) = mp::unpack(&resp[start..]) else { return Vec::new() };
    let Some(arr) = mp::get(&outer, 104).and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|el| el.as_map().and_then(|m| m.first()).map(|(_, v)| v))
        .filter(|v| mp::as_bytes(v).is_some())
        .map(mp::text)
        .collect()
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// Stream the presets of a setlist and return the raw reassembled buffer.
///
/// - OPEN_STREAM byte 34 selects the setlist (0=Factory, 1=User).
/// - Its response may already carry the first data window (User case).
/// - Chunks are placed at their ABSOLUTE offset so each next chunk overwrites
///   the repeated tail of the previous one; nothing is lost at boundaries.
pub fn stream_presets(t: &mut dyn Transport, s: &mut Session, setlist: u8) -> Result<PresetStream> {
    s.handshake(t)?;
    t.request(packets::OPEN_PRESETS, OP_TIMEOUT_MS)?;
    s.advance_seq();
    let ack = t.request(&packets::build_open_stream(setlist), OP_TIMEOUT_MS)?;
    s.advance_seq();

    let head: Vec<u8> = ack.get(packets::FIRST_DATA_HEADER_LEN..).unwrap_or(&[]).to_vec();
    let mut buf = head.clone();
    let mut payloads = Vec::new();
    let base = packets::CHUNK_FIRST_OFFSET;
    let mut seq = packets::CHUNK_FIRST_SEQ;
    let mut offset = base;
    let mut chunks = 0;
    for _ in 0..packets::MAX_CHUNKS {
        let resp = t.request(&packets::build_chunk_request(seq, offset), OP_TIMEOUT_MS)?;
        chunks += 1;
        let payload = resp.get(packets::RESPONSE_HEADER_LEN..).unwrap_or(&[]);
        if payload.is_empty() {
            break; // stream exhausted
        }
        payloads.push(payload.to_vec());
        let pos = head.len() + (offset - base) as usize;
        let end = pos + payload.len();
        if end > buf.len() {
            buf.resize(end, 0);
        }
        buf[pos..end].copy_from_slice(payload);
        // Stop once the full setlist is present: over-requesting misaligns
        // the device for the next operation.
        if scan_preset_entries(&buf).len() >= packets::PRESET_COUNT {
            break;
        }
        offset =
            offset.checked_add(packets::CHUNK_OFFSET_STEP).ok_or_else(|| decode_err("stream offset overflows u32"))?;
        seq = packets::next_seq(seq);
    }
    log::info!("Preset stream: {chunks} chunks, {} bytes", buf.len());
    Ok(PresetStream { raw: buf, chunks, chunk_payloads: payloads })
}

/// Name key (109) encoded as uint16 MessagePack: `cd 00 6d`.
const NAME_KEY_BYTES: [u8; 3] = [0xCD, 0x00, packets::PRESET_NAME_KEY];

/// Scan entries `(index, name)` by pattern, IN STREAM ORDER:
/// `81 cd HI LO 8N cd 00 6d <name\0>`.
pub fn scan_preset_entries(raw: &[u8]) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(j) = find(raw, &NAME_KEY_BYTES, i) {
        i = j + 3;
        let window = &raw[j + 3..(j + 3 + 80).min(raw.len())];
        let Ok(name) = mp::unpack(window) else { continue };
        if mp::as_bytes(&name).is_none() {
            continue;
        }
        let name = mp::text(&name);
        if j >= 5 && raw[j - 5] == 0x81 && raw[j - 4] == 0xCD {
            let index = ((raw[j - 3] as u16) << 8) | raw[j - 2] as u16;
            out.push((index, name));
        }
    }
    out
}

/// Preset list with slot = position in the stream.
pub fn parse_preset_list(raw: &[u8]) -> Result<Vec<PresetEntry>> {
    let entries = scan_preset_entries(raw);
    if entries.is_empty() {
        return Err(decode_err("No preset entries found in the stream"));
    }
    Ok(entries.into_iter().enumerate().map(|(slot, (index, name))| PresetEntry { index, name, slot }).collect())
}

// --- Vendor objects (key 100) ---

pub const OBJ_SLOT_CHECKSUMS: i64 = 14;
pub const OBJ_ACTIVE_PRESET: i64 = 22;
pub const OBJ_ACTIVE_STATE: i64 = 23;

/// Which preset is active on the pedal (object 23).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveState {
    pub setlist: i64,
    pub slot: i64,
    pub name: String,
    /// Reserved: no explicit "edited" flag is known in object 23.
    pub edited: Option<bool>,
}

/// Reassembled dump of a vendor object via open 0x0C. Returns the COMPLETE
/// message `{102, 103, 104}`; decode with `l6helix::extract_result/blob`.
pub fn read_object(t: &mut dyn Transport, s: &mut Session, k100: i64, k101: Option<Value>) -> Result<Vec<u8>> {
    let k101 = k101.unwrap_or_else(|| mp::map([(107, Value::from(0)), (101, Value::from(2))]));
    s.handshake(t)?;
    t.request(packets::OPEN_PRESETS, OP_TIMEOUT_MS)?;
    // Key 102 is a transaction id the device echoes; 1002 is the historical value.
    let payload = mp::map([(102, Value::from(1002)), (100, Value::from(k100)), (101, k101)]);
    let pkt = packets::build_vendor_open(packets::OPEN_STREAM, &payload, 0x07)?;
    let resp = t.request(&pkt, OP_TIMEOUT_MS)?;
    let mut buf = resp.get(packets::FIRST_DATA_HEADER_LEN..).unwrap_or(&[]).to_vec();
    let mut seq = packets::CHUNK_FIRST_SEQ;
    let mut offset = packets::CHUNK_FIRST_OFFSET;
    for _ in 0..packets::MAX_CHUNKS {
        let r = t.request(&packets::build_chunk_request(seq, offset), OP_TIMEOUT_MS)?;
        let payload = r.get(packets::RESPONSE_HEADER_LEN..).unwrap_or(&[]);
        if payload.is_empty() {
            break;
        }
        buf.extend_from_slice(&payload[..payload.len().min(packets::CHUNK_WINDOW)]);
        offset += packets::CHUNK_OFFSET_STEP;
        seq = packets::next_seq(seq);
    }
    log::info!("Object {k100}: {} bytes", buf.len());
    Ok(buf)
}

/// Read and decode the full active preset (object 22).
pub fn read_active_preset(t: &mut dyn Transport, s: &mut Session) -> Result<l6helix::Preset> {
    let buf = read_object(t, s, OBJ_ACTIVE_PRESET, None)?;
    l6helix::parse_blob(&l6helix::extract_blob(&buf)?)
}

/// Decode the per-slot checksum table (object 14): `{slot: crc32 | None}`.
pub fn parse_slot_checksums(buf: &[u8]) -> Result<BTreeMap<i64, Option<i64>>> {
    let result = l6helix::extract_result(buf)?;
    let mut out = BTreeMap::new();
    if let Some(list) = result.as_array() {
        for el in list {
            if let Some([(slot, crc)]) = el.as_map().map(Vec::as_slice) {
                let Some(slot) = mp::as_int(slot) else { continue };
                match crc {
                    Value::Nil => {
                        out.insert(slot, None);
                    }
                    v => {
                        if let Some(c) = mp::as_int(v) {
                            out.insert(slot, Some(c));
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

pub fn read_slot_checksums(t: &mut dyn Transport, s: &mut Session, setlist: i64) -> Result<BTreeMap<i64, Option<i64>>> {
    let k101 = mp::map([(107, Value::from(setlist)), (101, Value::from(2))]);
    parse_slot_checksums(&read_object(t, s, OBJ_SLOT_CHECKSUMS, Some(k101))?)
}

/// Decode the inline result of object 23.
pub fn parse_active_state(result: &Value) -> ActiveState {
    ActiveState {
        setlist: mp::get(result, 107).and_then(mp::as_int).unwrap_or(0),
        slot: mp::get(result, 108).and_then(mp::as_int).unwrap_or(0),
        name: mp::get(result, 109).map(mp::text).unwrap_or_default(),
        edited: None,
    }
}

pub fn read_active_state(t: &mut dyn Transport, s: &mut Session) -> Result<ActiveState> {
    let buf = read_object(t, s, OBJ_ACTIVE_STATE, None)?;
    Ok(parse_active_state(&l6helix::extract_result(&buf)?))
}

// --- .pgp files (JSON) ---

/// Load a `.pgp` preset (JSON) from disk.
pub fn load_pgp(path: &Path) -> Result<serde_json::Value> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// Save a preset as `.pgp` (2-space indented JSON, like the Python version).
pub fn save_pgp(data: &serde_json::Value, path: &Path) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(data)?)?;
    Ok(())
}

//! Decoding the `l6-helix` container of the active preset (object 22).
//!
//! Object 22 returns `{102: txn, 103: status, 104: blob}`. The blob is the
//! magic, an offset table and ONE MessagePack map with the block chain, snapshots and
//! metadata. Key mapping validated against `.pgp` files
//! (docs/specs/02-lab-notes.md, "blob ↔ .pgp mapping").

use crate::error::{Error, Result, decode_err};
use crate::mp::{self, PACK_F32, Value};

/// Container magic, NUL included (fixstr of 9 on the wire).
pub const MAGIC: &[u8] = b"l6-helix\0";

pub const KEY_STATUS: i64 = 103;
pub const KEY_RESULT: i64 = 104;
pub const KEY_ERROR_CODE: i64 = 111;

// --- Blob body keys ---
pub const BODY_DSP0: i64 = 0;
pub const BODY_FOOTSWITCH: i64 = 3;
pub const BODY_CONTROLLER: i64 = 4;
pub const BODY_GLOBAL: i64 = 5;
pub const BODY_META: i64 = 7;
pub const BODY_SNAPSHOTS: i64 = 10;

pub const DSP_CHAIN: i64 = 22;
pub const GLOBAL_TEMPO: i64 = 16;
pub const META_PRODUCT: i64 = 36;
pub const META_FIRMWARE: i64 = 37;

// Chain entries: {19: class, 20: payload}.
pub const ENTRY_CLASS: i64 = 19;
pub const ENTRY_PAYLOAD: i64 = 20;
pub const CLASS_INPUT: i64 = 0;
pub const CLASS_OUTPUT: i64 = 1;
pub const CLASS_BLOCK: i64 = 6;
/// The looper is a block of its own class.
pub const CLASS_LOOPER: i64 = 7;
pub const CLASS_EMPTY: i64 = 8;

/// Looper payload stores the model id directly at key 8.
pub const LOOPER_MODEL_ID: i64 = 8;

pub const BLK_CATEGORY: i64 = 9;
pub const BLK_ENABLED: i64 = 10;
pub const BLK_PARAMS: i64 = 11;
pub const BLK_MODEL: i64 = 24;
pub const MODEL_NO_SNAPSHOT_BYPASS: i64 = 23;
pub const MODEL_ID: i64 = 25;
pub const MODEL_UNKNOWN_26: i64 = 26;
pub const PARAMS_TOTAL: i64 = 2;
pub const PARAMS_SNAPSHOTTABLE: i64 = 3;
pub const PARAMS_VALUES: i64 = 4;
pub const IO_PARAMS: i64 = 7;
pub const IO_INPUT_SETTING: i64 = 5;
pub const IO_OUTPUT_SETTING: i64 = 6;

pub const SNAP_VALID: i64 = 0;
pub const SNAP_ENABLES: i64 = 3;
pub const SNAP_NAME: i64 = 4;
pub const SNAP_TEMPO: i64 = 5;
pub const SNAPS_CURRENT: i64 = 6;
pub const SNAPS_LIST: i64 = 10;

/// A processing block in the chain (params in model order).
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub model_id: i64,
    pub category: i64,
    pub enabled: bool,
    pub params: Vec<Value>,
    pub no_snapshot_bypass: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub name: String,
    pub valid: bool,
    pub tempo: Option<f64>,
    /// Per-chain-slot state: `[input, 10 blocks, output]` (12 bools).
    pub enables: Vec<bool>,
}

/// Decoded active preset. `chain` holds the 10 processing slots (`None` =
/// empty); `body` keeps the complete MessagePack map.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub chain: Vec<Option<Block>>,
    pub input_params: Vec<Value>,
    pub output_params: Vec<Value>,
    pub tempo: Option<f64>,
    pub current_snapshot: i64,
    pub snapshots: Vec<Snapshot>,
    pub product: String,
    pub firmware: String,
    pub body: Value,
}

/// Decode the `{102, 103, 104}` message, tolerating trailing padding.
pub fn unpack_message(buf: &[u8]) -> Result<Value> {
    let msg = mp::unpack(buf)?;
    if !mp::is_map(&msg) {
        return Err(decode_err("message is not a map"));
    }
    Ok(msg)
}

/// Validate the message status and return the result (key 104).
pub fn extract_result(buf: &[u8]) -> Result<Value> {
    let msg = unpack_message(buf)?;
    let status = mp::get(&msg, KEY_STATUS).and_then(mp::as_int);
    if status != Some(0) {
        let code = mp::get(&msg, KEY_RESULT).and_then(|d| mp::get(d, KEY_ERROR_CODE)).and_then(mp::as_int);
        return Err(Error::DeviceStatus { status, code });
    }
    Ok(mp::get(&msg, KEY_RESULT).cloned().unwrap_or(Value::Nil))
}

/// Extract the l6-helix blob from a dump message (object 22).
pub fn extract_blob(buf: &[u8]) -> Result<Vec<u8>> {
    let result = extract_result(buf)?;
    mp::as_bytes(&result).map(<[u8]>::to_vec).ok_or_else(|| decode_err("result is not a blob"))
}

/// Separate the container: validate the magic and return `(offsets, body)`.
pub fn split_container(blob: &[u8]) -> Result<(Vec<u32>, &[u8])> {
    let (magic, n1) = mp::unpack_one(blob)?;
    if mp::as_bytes(&magic) != Some(MAGIC) {
        return Err(decode_err(format!("not an l6-helix container: {magic:?}")));
    }
    let (table, n2) = mp::unpack_one(&blob[n1..])?;
    let table = mp::as_bytes(&table).ok_or_else(|| decode_err("invalid offset table"))?;
    if table.len() % 4 != 0 {
        return Err(decode_err(format!("invalid offset table length {}", table.len())));
    }
    let offsets = table.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    Ok((offsets, &blob[n1 + n2..]))
}

/// Order of top-level keys in the offset table (fixed POD Go Edit order).
const BLOB_TABLE_KEYS: [i64; 9] = [0, 1, 3, 4, 2, 5, 6, 7, 10];
const BLOB_TABLE_LEN: usize = BLOB_TABLE_KEYS.len() + 3;

/// Serialize a body into an l6-helix container ready for the pedal (inverse of
/// [`split_container`]). Floats go as float32; the offset table is recalculated.
pub fn build_blob(body: &Value) -> Result<Vec<u8>> {
    let entries = body.as_map().ok_or_else(|| decode_err("body is not a map"))?;
    if entries.len() > 15 {
        return Err(decode_err("body with >15 keys: map header is not 1 byte"));
    }
    let body_packed = mp::pack(body, PACK_F32);
    let mut magic_packed = vec![0xA0 | MAGIC.len() as u8];
    magic_packed.extend_from_slice(MAGIC);
    let body_start = (magic_packed.len() + 3 + BLOB_TABLE_LEN * 4) as u32;
    let blob_end = body_start + body_packed.len() as u32;

    // Byte offset of each top-level key inside the packed body.
    let mut keypos: Vec<(i64, u32)> = Vec::new();
    let mut pos = 1u32; // after the fixmap header
    for (k, v) in entries {
        if let Some(key) = k.as_i64() {
            keypos.push((key, pos));
        }
        pos += (mp::pack(k, PACK_F32).len() + mp::pack(v, PACK_F32).len()) as u32;
    }
    let mut table = vec![body_start];
    for key in BLOB_TABLE_KEYS {
        table.push(keypos.iter().find(|(k, _)| *k == key).map(|(_, p)| body_start + p).unwrap_or(blob_end));
    }
    table.extend([blob_end, blob_end]);

    let mut out = magic_packed;
    out.push(0xDA);
    out.extend_from_slice(&((table.len() * 4) as u16).to_be_bytes());
    for t in table {
        out.extend_from_slice(&t.to_le_bytes());
    }
    out.extend_from_slice(&body_packed);
    Ok(out)
}

/// Decode a complete l6-helix blob into a [`Preset`].
pub fn parse_blob(blob: &[u8]) -> Result<Preset> {
    let (_, body) = split_container(blob)?;
    parse_body(mp::unpack(body)?)
}

/// Decode only the body map of a blob.
pub fn blob_body(blob: &[u8]) -> Result<Value> {
    let (_, body) = split_container(blob)?;
    mp::unpack(body)
}

/// Do two blobs represent the SAME preset after normalization (key order,
/// f32 precision, string padding)? Falls back to byte equality.
pub fn blobs_equal_normalized(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    match (blob_body(a), blob_body(b)) {
        (Ok(da), Ok(db)) => mp::normalize(&da) == mp::normalize(&db),
        _ => false,
    }
}

fn need<'a>(v: &'a Value, key: i64, what: &str) -> Result<&'a Value> {
    mp::get(v, key).ok_or_else(|| decode_err(format!("missing key {key} in {what}")))
}

fn values_of(params_node: &Value) -> Result<Vec<Value>> {
    need(params_node, PARAMS_VALUES, "params node")?
        .as_array()
        .cloned()
        .ok_or_else(|| decode_err("param values are not an array"))
}

/// The DSP chain entries (`body[0][22]`).
pub fn chain_entries(body: &Value) -> Result<&Vec<Value>> {
    mp::path(body, &[BODY_DSP0, DSP_CHAIN])
        .and_then(Value::as_array)
        .ok_or_else(|| decode_err("body without DSP chain"))
}

/// Class of a chain entry.
pub fn entry_class(entry: &Value) -> Option<i64> {
    mp::get(entry, ENTRY_CLASS).and_then(mp::as_int)
}

/// Decoded chain: `(slots, input params, output params)`.
pub type ChainView = (Vec<Option<Block>>, Vec<Value>, Vec<Value>);

/// Decode only the DSP chain of a body.
pub fn parse_chain(body: &Value) -> Result<ChainView> {
    let mut chain = Vec::new();
    let mut input_params = Vec::new();
    let mut output_params = Vec::new();
    for entry in chain_entries(body)? {
        let cls = entry_class(entry).ok_or_else(|| decode_err("chain entry without class"))?;
        let payload = mp::get(entry, ENTRY_PAYLOAD).unwrap_or(&Value::Nil);
        match cls {
            CLASS_INPUT => input_params = values_of(need(payload, IO_PARAMS, "input")?)?,
            CLASS_OUTPUT => output_params = values_of(need(payload, IO_PARAMS, "output")?)?,
            CLASS_EMPTY => chain.push(None),
            CLASS_BLOCK => {
                let model = need(payload, BLK_MODEL, "block")?;
                chain.push(Some(Block {
                    model_id: mp::get(model, MODEL_ID).and_then(mp::as_int).unwrap_or(-1),
                    category: mp::get(payload, BLK_CATEGORY).and_then(mp::as_int).unwrap_or(0),
                    enabled: mp::get(payload, BLK_ENABLED).is_some_and(mp::truthy),
                    params: values_of(need(payload, BLK_PARAMS, "block")?)?,
                    no_snapshot_bypass: mp::get(model, MODEL_NO_SNAPSHOT_BYPASS).is_some_and(mp::truthy),
                }));
            }
            CLASS_LOOPER => chain.push(Some(Block {
                model_id: mp::get(payload, LOOPER_MODEL_ID).and_then(mp::as_int).unwrap_or(-1),
                category: mp::get(payload, BLK_CATEGORY).and_then(mp::as_int).unwrap_or(0),
                enabled: mp::get(payload, BLK_ENABLED).is_some_and(mp::truthy),
                params: values_of(need(payload, IO_PARAMS, "looper")?)?,
                no_snapshot_bypass: false,
            })),
            other => return Err(decode_err(format!("chain entry with unknown class: {other}"))),
        }
    }
    Ok((chain, input_params, output_params))
}

/// Build a [`Preset`] view from an already-decoded body.
pub fn parse_body(body: Value) -> Result<Preset> {
    let (chain, input_params, output_params) = parse_chain(&body)?;
    let snaps_node = mp::get(&body, BODY_SNAPSHOTS).filter(|v| mp::truthy(v));
    let mut snapshots = Vec::new();
    if let Some(list) = snaps_node.and_then(|n| mp::get(n, SNAPS_LIST)).and_then(Value::as_array) {
        for s in list {
            let enables = mp::get(s, SNAP_ENABLES)
                .and_then(Value::as_array)
                .map(|pairs| {
                    pairs
                        .iter()
                        .map(|p| p.as_array().and_then(|a| a.get(1)).is_some_and(mp::truthy))
                        .collect()
                })
                .unwrap_or_default();
            snapshots.push(Snapshot {
                name: mp::get(s, SNAP_NAME).map(mp::text).unwrap_or_default(),
                valid: mp::get(s, SNAP_VALID).is_some_and(mp::truthy),
                tempo: mp::get(s, SNAP_TEMPO).and_then(mp::as_f64),
                enables,
            });
        }
    }
    let current_snapshot = snaps_node.and_then(|n| mp::get(n, SNAPS_CURRENT)).and_then(mp::as_int).unwrap_or(0);
    let meta = mp::get(&body, BODY_META);
    let tempo = mp::path(&body, &[BODY_GLOBAL, GLOBAL_TEMPO]).and_then(mp::as_f64);
    Ok(Preset {
        chain,
        input_params,
        output_params,
        tempo,
        current_snapshot,
        snapshots,
        product: meta.and_then(|m| mp::get(m, META_PRODUCT)).map(mp::text).unwrap_or_default(),
        firmware: meta.and_then(|m| mp::get(m, META_FIRMWARE)).map(mp::text).unwrap_or_default(),
        body,
    })
}

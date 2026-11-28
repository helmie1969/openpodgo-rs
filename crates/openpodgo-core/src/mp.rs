//! MessagePack helpers on top of [`rmpv::Value`].
//!
//! The device speaks MessagePack maps with **integer keys** whose insertion
//! order matters (the l6-helix offset table points into the packed body). We
//! therefore work on the untyped `rmpv::Value` tree (maps are ordered
//! `Vec<(Value, Value)>`, F32/F64 and str/bin stay distinct) instead of typed
//! serde structs, which would drop unknown keys on re-serialization.
//!
//! The encoder mirrors `msgpack-python` byte-for-byte for the options the
//! Python implementation uses (`use_single_float`, `use_bin_type`), so packets
//! and blobs are identical to the reference implementation.

use crate::error::{Result, decode_err};
pub use rmpv::Value;

/// Packing options, named after their `msgpack.packb` counterparts.
#[derive(Clone, Copy, Debug)]
pub struct PackOpts {
    /// `use_single_float=True`: every float is packed as float32 (0xca).
    pub single_float: bool,
    /// `use_bin_type=True` (msgpack default). When `false`, binary values are
    /// packed with a *str/raw* header and str8 (0xd9) is never used — the
    /// classic "raw" format the pedal uses for the key-110 chain blob.
    pub use_bin_type: bool,
}

/// `msgpack.packb(x)` defaults.
pub const PACK_PLAIN: PackOpts = PackOpts { single_float: false, use_bin_type: true };
/// `msgpack.packb(x, use_single_float=True)`: blobs and write payloads.
pub const PACK_F32: PackOpts = PackOpts { single_float: true, use_bin_type: true };
/// `use_single_float=True, use_bin_type=False`: fragmented chain dump (op 21).
pub const PACK_F32_RAW: PackOpts = PackOpts { single_float: true, use_bin_type: false };

/// Serialize a value with the given options.
pub fn pack(v: &Value, opts: PackOpts) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    write_value(&mut out, v, opts);
    out
}

fn write_uint(out: &mut Vec<u8>, n: u64) {
    if n < 0x80 {
        out.push(n as u8);
    } else if n <= 0xFF {
        out.extend_from_slice(&[0xCC, n as u8]);
    } else if n <= 0xFFFF {
        out.push(0xCD);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= 0xFFFF_FFFF {
        out.push(0xCE);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(0xCF);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn write_sint(out: &mut Vec<u8>, n: i64) {
    if n >= 0 {
        write_uint(out, n as u64);
    } else if n >= -32 {
        out.push(n as i8 as u8);
    } else if n >= -128 {
        out.extend_from_slice(&[0xD0, n as i8 as u8]);
    } else if n >= -32768 {
        out.push(0xD1);
        out.extend_from_slice(&(n as i16).to_be_bytes());
    } else if n >= -2_147_483_648 {
        out.push(0xD2);
        out.extend_from_slice(&(n as i32).to_be_bytes());
    } else {
        out.push(0xD3);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn write_str_header(out: &mut Vec<u8>, n: usize, allow_str8: bool) {
    if n <= 31 {
        out.push(0xA0 | n as u8);
    } else if allow_str8 && n <= 0xFF {
        out.extend_from_slice(&[0xD9, n as u8]);
    } else if n <= 0xFFFF {
        out.push(0xDA);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0xDB);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    }
}

fn write_value(out: &mut Vec<u8>, v: &Value, o: PackOpts) {
    match v {
        Value::Nil => out.push(0xC0),
        Value::Boolean(b) => out.push(if *b { 0xC3 } else { 0xC2 }),
        Value::Integer(i) => {
            if let Some(n) = i.as_i64() {
                write_sint(out, n)
            } else {
                write_uint(out, i.as_u64().unwrap_or(0))
            }
        }
        Value::F32(f) => {
            out.push(0xCA);
            out.extend_from_slice(&f.to_be_bytes());
        }
        Value::F64(f) => {
            if o.single_float {
                out.push(0xCA);
                out.extend_from_slice(&(*f as f32).to_be_bytes());
            } else {
                out.push(0xCB);
                out.extend_from_slice(&f.to_be_bytes());
            }
        }
        Value::String(s) => {
            let b = s.as_bytes();
            write_str_header(out, b.len(), o.use_bin_type);
            out.extend_from_slice(b);
        }
        Value::Binary(b) => {
            if o.use_bin_type {
                let n = b.len();
                if n <= 0xFF {
                    out.extend_from_slice(&[0xC4, n as u8]);
                } else if n <= 0xFFFF {
                    out.push(0xC5);
                    out.extend_from_slice(&(n as u16).to_be_bytes());
                } else {
                    out.push(0xC6);
                    out.extend_from_slice(&(n as u32).to_be_bytes());
                }
            } else {
                write_str_header(out, b.len(), false);
            }
            out.extend_from_slice(b);
        }
        Value::Array(a) => {
            let n = a.len();
            if n <= 15 {
                out.push(0x90 | n as u8);
            } else if n <= 0xFFFF {
                out.push(0xDC);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            } else {
                out.push(0xDD);
                out.extend_from_slice(&(n as u32).to_be_bytes());
            }
            for x in a {
                write_value(out, x, o);
            }
        }
        Value::Map(m) => {
            let n = m.len();
            if n <= 15 {
                out.push(0x80 | n as u8);
            } else if n <= 0xFFFF {
                out.push(0xDE);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            } else {
                out.push(0xDF);
                out.extend_from_slice(&(n as u32).to_be_bytes());
            }
            for (k, x) in m {
                write_value(out, k, o);
                write_value(out, x, o);
            }
        }
        Value::Ext(ty, data) => {
            // Never produced by the device; encoded for completeness.
            let _ = rmp::encode::write_ext_meta(out, data.len() as u32, *ty);
            out.extend_from_slice(data);
        }
    }
}

/// Decode ONE value from the start of `buf`, tolerating trailing bytes
/// (4-byte padding after vendor bodies). Returns the value and bytes consumed.
pub fn unpack_one(buf: &[u8]) -> Result<(Value, usize)> {
    let mut rd: &[u8] = buf;
    let v = rmpv::decode::read_value(&mut rd).map_err(|e| decode_err(format!("msgpack: {e}")))?;
    Ok((v, buf.len() - rd.len()))
}

/// Decode one value, ignoring trailing data.
pub fn unpack(buf: &[u8]) -> Result<Value> {
    unpack_one(buf).map(|(v, _)| v)
}

// --- construction helpers ---------------------------------------------------

/// Build an int-keyed map preserving the given order.
pub fn map<I: IntoIterator<Item = (i64, Value)>>(pairs: I) -> Value {
    Value::Map(pairs.into_iter().map(|(k, v)| (Value::from(k), v)).collect())
}

/// Python-style string with trailing NUL (`name + "\x00"`).
pub fn nul_str(s: &str) -> Value {
    Value::from(format!("{s}\0"))
}

// --- access helpers ---------------------------------------------------------

fn key_eq(k: &Value, key: i64) -> bool {
    k.as_i64() == Some(key)
}

/// Map lookup by integer key (`d.get(key)`); `None` if not a map or absent.
pub fn get(v: &Value, key: i64) -> Option<&Value> {
    v.as_map()?.iter().find(|(k, _)| key_eq(k, key)).map(|(_, x)| x)
}

/// Mutable map lookup by integer key.
pub fn get_mut(v: &mut Value, key: i64) -> Option<&mut Value> {
    match v {
        Value::Map(m) => m.iter_mut().find(|(k, _)| key_eq(k, key)).map(|(_, x)| x),
        _ => None,
    }
}

/// `d[key] = val`: replace in place (keeping position) or append.
pub fn set(v: &mut Value, key: i64, val: Value) {
    if let Value::Map(m) = v {
        if let Some(slot) = m.iter_mut().find(|(k, _)| key_eq(k, key)) {
            slot.1 = val;
        } else {
            m.push((Value::from(key), val));
        }
    }
}

/// Whether the map contains `key`.
pub fn has(v: &Value, key: i64) -> bool {
    get(v, key).is_some()
}

/// Follow a path of integer keys.
pub fn path<'a>(v: &'a Value, keys: &[i64]) -> Option<&'a Value> {
    keys.iter().try_fold(v, |cur, k| get(cur, *k))
}

/// Mutable variant of [`path`].
pub fn path_mut<'a>(v: &'a mut Value, keys: &[i64]) -> Option<&'a mut Value> {
    let mut cur = v;
    for k in keys {
        cur = get_mut(cur, *k)?;
    }
    Some(cur)
}

/// Integer value (bools are NOT integers here).
pub fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Integer(i) => i.as_i64(),
        _ => None,
    }
}

/// Numeric value as f64 (ints, floats and bools like Python's `float(x)`).
pub fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => i.as_f64(),
        Value::F32(f) => Some(*f as f64),
        Value::F64(f) => Some(*f),
        Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Python truthiness (`bool(x)`).
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Nil => false,
        Value::Boolean(b) => *b,
        Value::Integer(i) => i.as_i64().map(|n| n != 0).unwrap_or(true),
        Value::F32(f) => *f != 0.0,
        Value::F64(f) => *f != 0.0,
        Value::String(s) => !s.as_bytes().is_empty(),
        Value::Binary(b) => !b.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Map(m) => !m.is_empty(),
        Value::Ext(_, d) => !d.is_empty(),
    }
}

/// Raw bytes of a str or bin value.
pub fn as_bytes(v: &Value) -> Option<&[u8]> {
    match v {
        Value::String(s) => Some(s.as_bytes()),
        Value::Binary(b) => Some(b),
        _ => None,
    }
}

/// Normalize device strings: NUL-terminated, sometimes bytes (`l6helix.text`).
pub fn text(v: &Value) -> String {
    match as_bytes(v) {
        Some(b) => String::from_utf8_lossy(b).trim_end_matches('\0').trim().to_string(),
        None => String::new(),
    }
}

/// Python `isinstance(x, dict)` and non-empty check helper.
pub fn is_map(v: &Value) -> bool {
    matches!(v, Value::Map(_))
}

/// Canonical form for comparing two bodies (`l6helix._normalize`): map keys
/// sorted, floats collapsed to f32 precision, binary NUL-stripped.
pub fn normalize(v: &Value) -> Value {
    match v {
        Value::Map(m) => {
            let mut items: Vec<(Value, Value)> =
                m.iter().map(|(k, x)| (normalize(k), normalize(x))).collect();
            items.sort_by_cached_key(|a| pack(&a.0, PACK_PLAIN));
            Value::Map(items)
        }
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::F32(f) => Value::F64(*f as f64),
        Value::F64(f) => Value::F64(*f as f32 as f64),
        Value::Binary(b) => {
            let end = b.iter().rposition(|&c| c != 0).map(|p| p + 1).unwrap_or(0);
            Value::Binary(b[..end].to_vec())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_minimal_like_python() {
        assert_eq!(pack(&Value::from(5), PACK_PLAIN), [0x05]);
        assert_eq!(pack(&Value::from(-1), PACK_PLAIN), [0xFF]);
        assert_eq!(pack(&Value::from(200), PACK_PLAIN), [0xCC, 200]);
        assert_eq!(pack(&Value::from(1002), PACK_PLAIN), [0xCD, 0x03, 0xEA]);
        assert_eq!(pack(&Value::from(-100), PACK_PLAIN), [0xD0, 0x9C]);
    }

    #[test]
    fn floats_single() {
        assert_eq!(pack(&Value::F64(0.5), PACK_F32), [0xCA, 0x3F, 0, 0, 0]);
        assert_eq!(pack(&Value::F64(0.5), PACK_PLAIN)[0], 0xCB);
    }

    #[test]
    fn raw_bin_mode() {
        let v = Value::Binary(vec![1; 40]);
        assert_eq!(pack(&v, PACK_F32)[..2], [0xC4, 40]);
        assert_eq!(pack(&v, PACK_F32_RAW)[..3], [0xDA, 0, 40]);
        let s = Value::from("x".repeat(40));
        assert_eq!(pack(&s, PACK_F32)[..2], [0xD9, 40]);
    }

    #[test]
    fn map_helpers() {
        let mut m = map([(102, Value::from(1)), (100, Value::from(30))]);
        set(&mut m, 100, Value::from(31));
        set(&mut m, 101, Value::Nil);
        assert_eq!(as_int(get(&m, 100).unwrap()), Some(31));
        assert_eq!(pack(&m, PACK_PLAIN), [0x83, 102, 1, 100, 31, 101, 0xC0]);
    }
}

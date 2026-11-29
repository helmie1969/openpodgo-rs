//! Decoding of pedal notifications (event channel 0x03F0 → 0x1002).
//!
//! When the user touches the POD Go (knobs, footswitches, snapshot, preset)
//! the device emits notifications shaped `{105: opcode, 106: data}`. The
//! MessagePack body offset inside the vendor packet varies (framed at 24 or
//! raw at 16), so several offsets are tried.

use crate::mp::{self, Value};

pub const NOTIF_SRC: u16 = 0x03F0;
pub const NOTIF_DST: u16 = 0x1002;

pub const OP_PRESET_SAVED: i64 = 4;
pub const OP_PRESET_NAME: i64 = 6;
pub const OP_PRESET_LOADED: i64 = 8;
pub const OP_CHAIN_CHANGED: i64 = 21;
pub const OP_TEMPO: i64 = 22;
pub const OP_SET_PARAM: i64 = 30;
pub const OP_FS_ASSIGN: i64 = 31;
pub const OP_CTRL_ASSIGN: i64 = 34;
pub const OP_BYPASS: i64 = 39;
pub const OP_SNAPSHOT_A: i64 = 42;
pub const OP_SNAPSHOT_B: i64 = 46;
pub const OP_BLOCK_STATE: i64 = 49;

const BODY_OFFSETS: [usize; 3] = [24, 16, 20];

/// A decoded pedal notification.
#[derive(Clone, Debug, PartialEq)]
pub enum DeviceEvent {
    SetParam {
        block: Option<i64>,
        param: Option<i64>,
        value: Option<f64>,
    },
    /// Bypass toggle (no value).
    Bypass {
        block: Option<i64>,
        param: Option<i64>,
    },
    /// ABSOLUTE block enabled state (op 49 with key 59) — authoritative.
    BypassState {
        block: Option<i64>,
        enabled: bool,
    },
    Snapshot {
        snapshot: Option<i64>,
    },
    /// Structural chain change (op 21, or op 49 with from/to slot).
    ChainChanged {
        from_slot: Option<i64>,
        to_slot: Option<i64>,
    },
    AssignmentChanged {
        block: Option<i64>,
        fs: Option<i64>,
        controller: Option<i64>,
    },
    PresetLoaded {
        setlist: Option<i64>,
        slot: Option<i64>,
    },
    PresetSaved {
        setlist: Option<i64>,
        slot: Option<i64>,
    },
    PresetName {
        setlist: Option<i64>,
        slot: Option<i64>,
        name: String,
    },
    Tempo {
        param_id: Option<i64>,
        value: Option<f64>,
    },
}

fn decode_body(raw: &[u8]) -> Option<Value> {
    BODY_OFFSETS
        .iter()
        .filter(|&&o| o < raw.len())
        .find_map(|&o| mp::unpack(&raw[o..]).ok().filter(|v| mp::has(v, 105)))
}

/// Decode a raw packet from the event channel; `None` if not a notification
/// or the opcode is unknown.
pub fn parse_notification(raw: &[u8]) -> Option<DeviceEvent> {
    if raw.len() < 16 {
        return None;
    }
    let src = u16::from_le_bytes([raw[4], raw[5]]);
    let dst = u16::from_le_bytes([raw[6], raw[7]]);
    if src != NOTIF_SRC || dst != NOTIF_DST {
        return None;
    }
    let body = decode_body(raw)?;
    let opcode = mp::get(&body, 105).and_then(mp::as_int);
    let empty = Value::Map(vec![]);
    let payload = mp::get(&body, 106).filter(|v| mp::is_map(v)).unwrap_or(&empty);
    // Outer payload carries metadata; the data is nested under another 106.
    let inner = match mp::get(payload, 106) {
        Some(v) if mp::is_map(v) => v,
        Some(_) => &empty,
        None => payload,
    };
    let int = |k: i64| mp::get(inner, k).and_then(mp::as_int);
    let float = |k: i64| mp::get(inner, k).and_then(mp::as_f64);

    let ev = match opcode? {
        OP_SET_PARAM => DeviceEvent::SetParam { block: int(98), param: int(26), value: float(119) },
        OP_BYPASS => DeviceEvent::Bypass { block: int(98), param: int(26) },
        OP_BLOCK_STATE if mp::has(inner, 75) || mp::has(inner, 76) => {
            // Reorder done ON the pedal (bursts of adjacent shifts).
            DeviceEvent::ChainChanged { from_slot: int(75), to_slot: int(76) }
        }
        OP_BLOCK_STATE if mp::has(inner, 59) => {
            DeviceEvent::BypassState { block: int(98), enabled: mp::get(inner, 59).is_some_and(mp::truthy) }
        }
        OP_SNAPSHOT_A | OP_SNAPSHOT_B => DeviceEvent::Snapshot { snapshot: int(92) },
        OP_CHAIN_CHANGED => DeviceEvent::ChainChanged { from_slot: None, to_slot: None },
        OP_FS_ASSIGN | OP_CTRL_ASSIGN => {
            DeviceEvent::AssignmentChanged { block: int(98), fs: int(70), controller: int(74) }
        }
        OP_PRESET_LOADED => DeviceEvent::PresetLoaded { setlist: int(107), slot: int(108) },
        OP_PRESET_SAVED => DeviceEvent::PresetSaved { setlist: int(107), slot: int(108) },
        OP_PRESET_NAME => DeviceEvent::PresetName {
            setlist: int(107),
            slot: int(108),
            name: mp::get(inner, 109)
                .and_then(mp::as_bytes)
                .map(|b| String::from_utf8_lossy(b).trim_end_matches('\0').to_string())
                .unwrap_or_default(),
        },
        OP_TEMPO => DeviceEvent::Tempo { param_id: int(118), value: float(119) },
        other => {
            log::info!("Notification with unknown opcode={other} body={body}");
            return None;
        }
    };
    Some(ev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp::{PACK_PLAIN, map, pack};

    fn frame(body: &Value) -> Vec<u8> {
        let b = pack(body, PACK_PLAIN);
        let mut f = vec![0u8; 24];
        f[4..6].copy_from_slice(&NOTIF_SRC.to_le_bytes());
        f[6..8].copy_from_slice(&NOTIF_DST.to_le_bytes());
        f[16..20].copy_from_slice(&[0, 0, 4, 0]);
        f[20..22].copy_from_slice(&(b.len() as u16).to_le_bytes());
        f.extend_from_slice(&b);
        f.extend_from_slice(&[0, 0, 0]);
        f
    }

    #[test]
    fn set_param_nested() {
        let inner = map([(98, Value::from(3)), (26, Value::from(1)), (119, Value::F32(0.5))]);
        let body = map([(105, Value::from(30)), (106, map([(82, Value::from(1)), (106, inner)]))]);
        assert_eq!(
            parse_notification(&frame(&body)),
            Some(DeviceEvent::SetParam { block: Some(3), param: Some(1), value: Some(0.5) })
        );
    }

    #[test]
    fn block_state_overloads() {
        let st = map([(105, Value::from(49)), (106, map([(98, Value::from(2)), (59, Value::Boolean(false))]))]);
        assert_eq!(parse_notification(&frame(&st)), Some(DeviceEvent::BypassState { block: Some(2), enabled: false }));
        let mv = map([(105, Value::from(49)), (106, map([(75, Value::from(1)), (76, Value::from(2))]))]);
        assert_eq!(
            parse_notification(&frame(&mv)),
            Some(DeviceEvent::ChainChanged { from_slot: Some(1), to_slot: Some(2) })
        );
    }

    #[test]
    fn rejects_other_channels_and_unknown_ops() {
        let body = map([(105, Value::from(999)), (106, Value::Nil)]);
        assert_eq!(parse_notification(&frame(&body)), None);
        let mut f = frame(&map([(105, Value::from(42)), (106, map([(92, Value::from(1))]))]));
        assert_eq!(parse_notification(&f), Some(DeviceEvent::Snapshot { snapshot: Some(1) }));
        f[4] = 0x01;
        assert_eq!(parse_notification(&f), None);
    }
}

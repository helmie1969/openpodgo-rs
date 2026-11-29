//! In-memory editing of the active preset and `.pgp` import/export.
//!
//! Mutations operate on the raw msgpack body to avoid losing any key on
//! re-serialization; the decoded view is re-derived with `l6helix`.
//! `to_pgp` is the inverse of the blob ↔ .pgp mapping
//! (docs/specs/02-lab-notes.md), validated against real POD Go Edit exports.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map as JMap, Value as Json, json};

use crate::catalog::{self, EqKind, ModelInfo};
use crate::error::{Error, Result, decode_err, invalid};
use crate::l6helix::{self as lh, Block, Preset};
use crate::mp::{self, Value, map, nul_str};

/// POD Go identity in official .pgp files.
pub const DEVICE_ID: i64 = 2162695;
pub const PGP_SCHEMA: &str = "L6Preset";
pub const PGP_VERSION: i64 = 6;
pub const APP_NAME: &str = "POD Go Edit";
pub const APP_VERSION: i64 = 33554432;

pub const INPUT_PARAM_NAMES: [&str; 3] = ["noiseGate", "threshold", "decay"];
pub const OUTPUT_PARAM_NAMES: [&str; 2] = ["pan", "gain"];
pub const INPUT_MODEL: &str = "P34_AppDSPFlowInput";
pub const OUTPUT_MODEL: &str = "P34_AppDSPFlowOutput";

/// Second params node of the block (key 12), always empty.
pub const BLK_PARAMS_AUX: i64 = 12;
/// On-wire category of amps.
pub const CATEGORY_AMP: i64 = 17;
/// The looper stores only the first 4 params of its catalog order.
pub const LOOPER_STORED_PARAMS: usize = 4;

const SLOT_CLASSES: [i64; 3] = [lh::CLASS_BLOCK, lh::CLASS_LOOPER, lh::CLASS_EMPTY];
const OCCUPIED_CLASSES: [i64; 2] = [lh::CLASS_BLOCK, lh::CLASS_LOOPER];

// Footswitch node keys (body[3]).
pub const FS_GROUPS: i64 = 8;
pub const FS_ORDER: i64 = 10;
pub const FS_TARGET: i64 = 11;
pub const FS_MOMENTARY: i64 = 12;
pub const FS_COLOR_CUSTOM: i64 = 15;
pub const FS_COLOR_INDEX: i64 = 16;
pub const FST_LABEL: i64 = 5;
pub const FST_LEDCOLOR: i64 = 6;
pub const FST_ENABLED: i64 = 7;
pub const FST_BLOCK: i64 = 8;

/// Footswitch LED color palette (order = on-wire index of key 16).
pub const FS_COLOR_NAMES: [&str; 12] = [
    "Auto",
    "White",
    "Red",
    "Dark Orange",
    "Light Orange",
    "Yellow",
    "Green",
    "Turquoise",
    "Blue",
    "Violet",
    "Pink",
    "Off",
];

// Controller keys (body[4]).
pub const CTL_DEF: i64 = 1;
pub const CTLD_NUM: i64 = 0;
pub const CTLD_MIN: i64 = 2;
pub const CTLD_MAX: i64 = 3;
pub const CTLD_PARAM: i64 = 4;

// Snapshot keys (body[10][10][i]).
pub const SNAP_CTL_VALUES: i64 = 2;
pub const SNAP_LEDCOLOR: i64 = 12;
pub const SNAPS_PEDALSTATE: i64 = 8;

/// Undo stack cap.
pub const MAX_UNDO: usize = 100;
/// Footswitch group reserved for the expression pedal toe switch.
pub const FS_GROUP_EXP_TOE: usize = 8;
/// Bypass target labels by group index: FS1-FS8, EXP Toe.
pub const BYPASS_TARGETS: [&str; 9] = ["FS1", "FS2", "FS3", "FS4", "FS5", "FS6", "FS7", "FS8", "EXP Toe"];
/// Default LED color for a new bypass assignment ("auto").
pub const DEFAULT_LED_COLOR: i64 = 0;
/// Controller number - 1 that marks an EMPTY per-snapshot controller slot.
pub const SNAP_CTL_NONE: i64 = 64;

/// Controller number → source label (only EXP1/EXP2 are known).
pub fn ctrl_source_label(num: i64) -> String {
    match num {
        1 => "EXP 1".into(),
        2 => "EXP 2".into(),
        n => format!("#{n}"),
    }
}

/// Input or Output endpoint of the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Io {
    Input,
    Output,
}

impl Io {
    fn class(self) -> i64 {
        match self {
            Io::Input => lh::CLASS_INPUT,
            Io::Output => lh::CLASS_OUTPUT,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Io::Input => "input",
            Io::Output => "output",
        }
    }
}

/// Coalescing tag for undo steps (slider drags).
#[derive(Clone, Debug, PartialEq)]
enum Gesture {
    Param(usize, usize),
    Io(Io, usize),
    Ctl(usize, usize),
}

/// Existing controller assignment of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct ControllerAssignment {
    pub source: String,
    pub num: i64,
    pub min: Value,
    pub max: Value,
}

/// Coerce a new value to the on-wire type of the old one (Python semantics).
fn coerce(old: &Value, new: &Value) -> Value {
    match old {
        Value::Boolean(_) => Value::Boolean(mp::truthy(new)),
        Value::Integer(_) if !matches!(new, Value::F32(_) | Value::F64(_)) => {
            Value::from(mp::as_f64(new).unwrap_or(0.0) as i64)
        }
        _ => Value::F64(mp::as_f64(new).unwrap_or(0.0)),
    }
}

/// JSON → msgpack value (Python keeps int/float/bool distinct the same way).
pub fn json_to_mp(j: &Json) -> Value {
    match j {
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                Value::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(a) => Value::Array(a.iter().map(json_to_mp).collect()),
        Json::Object(o) => Value::Map(o.iter().map(|(k, v)| (Value::from(k.as_str()), json_to_mp(v))).collect()),
    }
}

/// msgpack → JSON value (for .pgp export).
pub fn mp_to_json(v: &Value) -> Json {
    match v {
        Value::Nil => Json::Null,
        Value::Boolean(b) => Json::Bool(*b),
        Value::Integer(i) => {
            if let Some(n) = i.as_i64() {
                json!(n)
            } else {
                json!(i.as_u64().unwrap_or(0))
            }
        }
        Value::F32(f) => serde_json::Number::from_f64(*f as f64).map(Json::Number).unwrap_or(Json::Null),
        Value::F64(f) => serde_json::Number::from_f64(*f).map(Json::Number).unwrap_or(Json::Null),
        Value::String(_) | Value::Binary(_) => {
            Json::String(String::from_utf8_lossy(mp::as_bytes(v).unwrap_or(&[])).into_owned())
        }
        Value::Array(a) => Json::Array(a.iter().map(mp_to_json).collect()),
        Value::Map(m) => {
            let mut o = JMap::new();
            for (k, x) in m {
                let key = match k {
                    Value::String(_) | Value::Binary(_) => mp::text(k),
                    other => other.to_string(),
                };
                o.insert(key, mp_to_json(x));
            }
            Json::Object(o)
        }
        Value::Ext(_, _) => Json::Null,
    }
}

fn get_or_nil(v: &Value, key: i64) -> Value {
    mp::get(v, key).cloned().unwrap_or(Value::Nil)
}

fn int_or(v: Option<&Value>, default: i64) -> i64 {
    v.and_then(mp::as_int).unwrap_or(default)
}

/// Editor over the raw body of a decoded active preset.
#[derive(Clone, Debug)]
pub struct PresetEditor {
    pub body: Value,
    undo_stack: Vec<Value>,
    redo_stack: Vec<Value>,
    gesture: Option<Gesture>,
}

impl PresetEditor {
    pub fn new(preset: Preset) -> Self {
        Self::from_body(preset.body)
    }

    pub fn from_body(body: Value) -> Self {
        Self { body, undo_stack: Vec::new(), redo_stack: Vec::new(), gesture: None }
    }

    /// Decoded view of the current state (re-derived on each call).
    pub fn preset(&self) -> Result<Preset> {
        lh::parse_body(self.body.clone())
    }

    /// Decoded chain slots only (cheaper than [`Self::preset`]).
    pub fn chain(&self) -> Result<Vec<Option<Block>>> {
        lh::parse_chain(&self.body).map(|(c, _, _)| c)
    }

    // --- undo/redo ---

    fn checkpoint(&mut self, tag: Option<Gesture>) {
        if tag.is_some() && tag == self.gesture {
            return;
        }
        self.undo_stack.push(self.body.clone());
        if self.undo_stack.len() > MAX_UNDO {
            let excess = self.undo_stack.len() - MAX_UNDO;
            self.undo_stack.drain(..excess);
        }
        self.redo_stack.clear();
        self.gesture = tag;
    }

    /// End the current gesture: the next set_param opens a new step.
    pub fn end_gesture(&mut self) {
        self.gesture = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else { return false };
        self.redo_stack.push(std::mem::replace(&mut self.body, prev));
        self.gesture = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else { return false };
        self.undo_stack.push(std::mem::replace(&mut self.body, next));
        self.gesture = None;
        true
    }

    // --- chain access ---

    fn full_chain(&self) -> Result<&Vec<Value>> {
        lh::chain_entries(&self.body)
    }

    fn full_chain_mut(&mut self) -> Result<&mut Vec<Value>> {
        match mp::path_mut(&mut self.body, &[lh::BODY_DSP0, lh::DSP_CHAIN]) {
            Some(Value::Array(a)) => Ok(a),
            _ => Err(decode_err("body without DSP chain")),
        }
    }

    /// Raw DSP_CHAIN indices of the slotted entries (blocks, loopers, empties).
    fn slot_raw_indices(&self) -> Result<Vec<usize>> {
        Ok(self
            .full_chain()?
            .iter()
            .enumerate()
            .filter(|(_, e)| lh::entry_class(e).is_some_and(|c| SLOT_CLASSES.contains(&c)))
            .map(|(i, _)| i)
            .collect())
    }

    fn slot_entry(&self, slot: usize) -> Result<&Value> {
        let idx = *self.slot_raw_indices()?.get(slot).ok_or_else(|| invalid(format!("slot {slot} out of range")))?;
        Ok(&self.full_chain()?[idx])
    }

    fn slot_entry_mut(&mut self, slot: usize) -> Result<&mut Value> {
        let idx = *self.slot_raw_indices()?.get(slot).ok_or_else(|| invalid(format!("slot {slot} out of range")))?;
        Ok(&mut self.full_chain_mut()?[idx])
    }

    /// Number of chain slots (normally 10).
    pub fn slot_count(&self) -> usize {
        self.slot_raw_indices().map(|v| v.len()).unwrap_or(0)
    }

    fn occupied_entry_mut(&mut self, slot: usize) -> Result<&mut Value> {
        let e = self.slot_entry_mut(slot)?;
        if !lh::entry_class(e).is_some_and(|c| OCCUPIED_CLASSES.contains(&c)) {
            return Err(invalid(format!("slot {slot} is empty")));
        }
        Ok(e)
    }

    /// Params node `{2: n_total, 3: n_snapshot, 4: values}` of the block.
    pub fn params_node(&self, slot: usize) -> Result<&Value> {
        let e = self.slot_entry(slot)?;
        let cls = lh::entry_class(e);
        if !cls.is_some_and(|c| OCCUPIED_CLASSES.contains(&c)) {
            return Err(invalid(format!("slot {slot} is empty")));
        }
        let key = if cls == Some(lh::CLASS_LOOPER) { lh::IO_PARAMS } else { lh::BLK_PARAMS };
        mp::path(e, &[lh::ENTRY_PAYLOAD, key]).ok_or_else(|| decode_err("block without params node"))
    }

    fn param_values_mut(&mut self, slot: usize) -> Result<&mut Vec<Value>> {
        let e = self.occupied_entry_mut(slot)?;
        let key = if lh::entry_class(e) == Some(lh::CLASS_LOOPER) { lh::IO_PARAMS } else { lh::BLK_PARAMS };
        match mp::path_mut(e, &[lh::ENTRY_PAYLOAD, key, lh::PARAMS_VALUES]) {
            Some(Value::Array(a)) => Ok(a),
            _ => Err(decode_err("block without param values")),
        }
    }

    // --- mutations ---

    /// Change a parameter, preserving the on-wire type of the current value.
    pub fn set_param(&mut self, slot: usize, idx: usize, value: Value) -> Result<()> {
        // Validate before checkpointing so a failed call leaves no undo step.
        let old = self.params_node(slot)?.clone();
        let old = mp::get(&old, lh::PARAMS_VALUES)
            .and_then(Value::as_array)
            .and_then(|a| a.get(idx))
            .cloned()
            .ok_or_else(|| invalid(format!("param {idx} out of range")))?;
        self.checkpoint(Some(Gesture::Param(slot, idx)));
        self.param_values_mut(slot)?[idx] = coerce(&old, &value);
        Ok(())
    }

    pub fn set_bypass(&mut self, slot: usize, enabled: bool) -> Result<()> {
        self.occupied_entry_mut(slot)?;
        self.checkpoint(None);
        let e = self.occupied_entry_mut(slot)?;
        if let Some(p) = mp::get_mut(e, lh::ENTRY_PAYLOAD) {
            mp::set(p, lh::BLK_ENABLED, Value::Boolean(enabled));
        }
        Ok(())
    }

    /// Move the block from `from_slot` to `to_slot`, remapping footswitch
    /// targets (1-based) and per-snapshot bypass states by position.
    pub fn move_block(&mut self, from_slot: usize, to_slot: usize) -> Result<()> {
        let slot_idxs = self.slot_raw_indices()?;
        let n = slot_idxs.len();
        if from_slot >= n || to_slot >= n {
            return Err(invalid(format!("slots out of range (0-{}): from={from_slot} to={to_slot}", n as i64 - 1)));
        }
        let from_cls = lh::entry_class(&self.full_chain()?[slot_idxs[from_slot]]);
        if !from_cls.is_some_and(|c| OCCUPIED_CLASSES.contains(&c)) {
            return Err(invalid(format!("slot {from_slot} is empty: no block to move")));
        }
        if from_slot == to_slot {
            return Ok(());
        }
        self.checkpoint(None);
        let full = self.full_chain_mut()?;
        let mut entries: Vec<Value> = slot_idxs.iter().map(|&i| full[i].clone()).collect();
        let moved = entries.remove(from_slot);
        entries.insert(to_slot, moved);
        for (pos, &raw) in slot_idxs.iter().enumerate() {
            full[raw] = entries[pos].clone();
        }
        self.remap_slots_after_move(from_slot, to_slot, n);
        Ok(())
    }

    fn remap_slots_after_move(&mut self, from_slot: usize, to_slot: usize, n: usize) {
        let mut order: Vec<usize> = (0..n).collect();
        let x = order.remove(from_slot);
        order.insert(to_slot, x);
        let old_to_new: HashMap<i64, i64> =
            order.iter().enumerate().map(|(new, &old)| (old as i64, new as i64)).collect();

        if let Some(Value::Array(groups)) = mp::path_mut(&mut self.body, &[lh::BODY_FOOTSWITCH, FS_GROUPS]) {
            for group in groups.iter_mut() {
                let Value::Array(entries) = group else { continue };
                for entry in entries {
                    if let Some(target) = mp::get_mut(entry, FS_TARGET) {
                        let old = int_or(mp::get(target, FST_BLOCK), 0) - 1;
                        if let Some(new) = old_to_new.get(&old) {
                            mp::set(target, FST_BLOCK, Value::from(new + 1));
                        }
                    }
                }
            }
        }
        if let Some(Value::Array(snaps)) = mp::path_mut(&mut self.body, &[lh::BODY_SNAPSHOTS, lh::SNAPS_LIST]) {
            for snap in snaps {
                if let Some(Value::Array(enables)) = mp::get_mut(snap, lh::SNAP_ENABLES) {
                    if enables.len() < 1 + n {
                        continue;
                    }
                    let blocks: Vec<Value> = enables[1..1 + n].to_vec();
                    for (new, &old) in order.iter().enumerate() {
                        enables[1 + new] = blocks[old].clone();
                    }
                }
            }
        }
    }

    // --- input / output ---

    fn io_raw_index(&self, io: Io) -> Result<usize> {
        self.full_chain()?
            .iter()
            .position(|e| lh::entry_class(e) == Some(io.class()))
            .ok_or_else(|| invalid(format!("no {:?} entry in the chain", io.name())))
    }

    /// On-wire values of the Input/Output block.
    pub fn io_values(&self, io: Io) -> Result<Vec<Value>> {
        let e = &self.full_chain()?[self.io_raw_index(io)?];
        mp::path(e, &[lh::ENTRY_PAYLOAD, lh::IO_PARAMS, lh::PARAMS_VALUES])
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| decode_err("io entry without params"))
    }

    /// Change an Input/Output param, preserving its on-wire type.
    pub fn set_io_param(&mut self, io: Io, idx: usize, value: Value) -> Result<()> {
        let old = self.io_values(io)?.get(idx).cloned().ok_or_else(|| invalid(format!("param {idx} out of range")))?;
        self.checkpoint(Some(Gesture::Io(io, idx)));
        let raw = self.io_raw_index(io)?;
        let e = &mut self.full_chain_mut()?[raw];
        if let Some(Value::Array(vals)) = mp::path_mut(e, &[lh::ENTRY_PAYLOAD, lh::IO_PARAMS, lh::PARAMS_VALUES]) {
            vals[idx] = coerce(&old, &value);
        }
        Ok(())
    }

    /// Raw DSP_CHAIN index of the Input (0) / Output (last), for live writes.
    pub fn io_block_index(&self, io: Io) -> Result<usize> {
        self.io_raw_index(io)
    }

    /// Replace the slot block with `model_name` using its defaults.
    pub fn swap_model(&mut self, slot: usize, model_name: &str) -> Result<()> {
        let info = catalog::model_info(model_name).ok_or_else(|| invalid(format!("unknown model: {model_name}")))?;
        let (Some(wire_id), Some(order)) = (info.wire_id, info.param_order.as_ref()) else {
            return Err(invalid(format!(
                "{model_name}: no wire_id/param order in the catalog (pending harvest against the pedal)"
            )));
        };
        let Some(wire_category) = info.wire_category else {
            return Err(invalid(format!("{model_name}: no known on-wire category")));
        };
        self.check_swap_allowed(slot, model_name)?;
        let take = if catalog::display_category(model_name) == Some("Looper") {
            LOOPER_STORED_PARAMS.min(order.len())
        } else {
            order.len()
        };
        let values = order[..take]
            .iter()
            .map(|p| {
                info.defaults.get(p).map(json_to_mp).ok_or_else(|| invalid(format!("{model_name}: no default for {p}")))
            })
            .collect::<Result<Vec<_>>>()?;
        self.checkpoint(None);
        let entry = self.slot_entry_mut(slot)?;
        if catalog::display_category(model_name) == Some("Looper") {
            mp::set(entry, lh::ENTRY_CLASS, Value::from(lh::CLASS_LOOPER));
            let n = values.len() as i64;
            mp::set(
                entry,
                lh::ENTRY_PAYLOAD,
                map([
                    (lh::LOOPER_MODEL_ID, Value::from(wire_id)),
                    (lh::BLK_CATEGORY, Value::from(wire_category)),
                    (lh::BLK_ENABLED, Value::Boolean(true)),
                    (
                        lh::IO_PARAMS,
                        map([
                            (lh::PARAMS_TOTAL, Value::from(n)),
                            (lh::PARAMS_SNAPSHOTTABLE, Value::from(n)),
                            (lh::PARAMS_VALUES, Value::Array(values)),
                        ]),
                    ),
                ]),
            );
            return Ok(());
        }
        let n = values.len() as i64;
        let n_extras = order.iter().filter(|p| p.starts_with('@')).count() as i64;
        mp::set(entry, lh::ENTRY_CLASS, Value::from(lh::CLASS_BLOCK));
        mp::set(
            entry,
            lh::ENTRY_PAYLOAD,
            map([
                (lh::BLK_CATEGORY, Value::from(wire_category)),
                (lh::BLK_ENABLED, Value::Boolean(true)),
                (
                    lh::BLK_PARAMS,
                    map([
                        (lh::PARAMS_TOTAL, Value::from(n)),
                        (lh::PARAMS_SNAPSHOTTABLE, Value::from(n - n_extras)),
                        (lh::PARAMS_VALUES, Value::Array(values)),
                    ]),
                ),
                (
                    lh::BLK_MODEL,
                    map([
                        (lh::MODEL_NO_SNAPSHOT_BYPASS, Value::Boolean(false)),
                        (lh::MODEL_ID, Value::from(wire_id)),
                        (lh::MODEL_UNKNOWN_26, Value::from(-1)),
                    ]),
                ),
                (BLK_PARAMS_AUX, empty_params_node()),
            ]),
        );
        Ok(())
    }

    /// Model symbol of the block in the slot.
    pub fn slot_model_name(&self, slot: usize) -> Option<&'static str> {
        let blk = self.chain().ok()?.get(slot)?.clone()?;
        catalog::lookup(blk.model_id).map(|m| m.name.as_str())
    }

    /// UI category of the block in the slot (`None` if empty).
    pub fn slot_category(&self, slot: usize) -> Option<&'static str> {
        catalog::display_category(self.slot_model_name(slot)?)
    }

    fn check_swap_allowed(&self, slot: usize, model_name: &str) -> Result<()> {
        let current_name = self.slot_model_name(slot);
        let allowed = catalog::swap_group(self.slot_category(slot), current_name);
        let target = catalog::display_category(model_name);
        if !target.is_some_and(|t| allowed.contains(&t)) {
            return Err(invalid(format!(
                "{model_name} ({}) is not compatible with this slot; allowed: {allowed:?}",
                target.unwrap_or("None")
            )));
        }
        if target == Some("EQ") {
            let slot_kind = if current_name.and_then(catalog::eq_kind) == Some(EqKind::Preset) {
                EqKind::Preset
            } else {
                EqKind::Effects
            };
            if catalog::eq_kind(model_name) != Some(slot_kind) {
                return Err(invalid(format!("{model_name} is not a {slot_kind:?}-type EQ compatible with this slot")));
            }
        }
        Ok(())
    }

    /// Empty the slot and clear any controller/footswitch referencing it.
    pub fn clear_slot(&mut self, slot: usize) -> Result<()> {
        self.slot_entry(slot)?;
        self.checkpoint(None);
        let targets = self.controller_targets();
        let entry = self.slot_entry_mut(slot)?;
        mp::set(entry, lh::ENTRY_CLASS, Value::from(lh::CLASS_EMPTY));
        mp::set(entry, lh::ENTRY_PAYLOAD, Value::Nil);
        let nums: Vec<i64> = targets.iter().filter(|(_, s)| **s == slot).map(|(n, _)| *n).collect();
        if !nums.is_empty() {
            self.remove_controllers(&nums);
        }
        if let Some(Value::Array(groups)) = mp::path_mut(&mut self.body, &[lh::BODY_FOOTSWITCH, FS_GROUPS]) {
            for g in groups.iter_mut() {
                let Value::Array(entries) = g else { continue };
                if entries.is_empty() {
                    continue;
                }
                entries.retain(|e| fs_block(e) != Some(slot as i64 + 1));
                if entries.is_empty() {
                    *g = Value::Nil;
                }
            }
        }
        Ok(())
    }

    // --- footswitch (body[3]) ---

    fn fs_groups(&self) -> Vec<Vec<&Value>> {
        mp::path(&self.body, &[lh::BODY_FOOTSWITCH, FS_GROUPS])
            .and_then(Value::as_array)
            .map(|gs| gs.iter().map(|g| g.as_array().map(|a| a.iter().collect()).unwrap_or_default()).collect())
            .unwrap_or_default()
    }

    /// `slot → label` of the switch toggling its bypass ("FS2", "EXP Toe").
    pub fn bypass_assignments(&self) -> BTreeMap<i64, String> {
        let mut out = BTreeMap::new();
        for (gi, group) in self.fs_groups().iter().enumerate() {
            let label = if gi == FS_GROUP_EXP_TOE { "EXP Toe".to_string() } else { format!("FS{}", gi + 1) };
            for e in group {
                if let Some(b) = fs_block(e) {
                    out.insert(b - 1, label.clone());
                }
            }
        }
        out
    }

    fn fs_entry_pos(&self, slot: usize) -> Option<(usize, usize)> {
        for (gi, group) in self.fs_groups().iter().enumerate() {
            for (ei, e) in group.iter().enumerate() {
                if fs_block(e) == Some(slot as i64 + 1) {
                    return Some((gi, ei));
                }
            }
        }
        None
    }

    fn fs_entry(&self, slot: usize) -> Option<&Value> {
        let (gi, ei) = self.fs_entry_pos(slot)?;
        mp::path(&self.body, &[lh::BODY_FOOTSWITCH, FS_GROUPS])?.as_array()?.get(gi)?.as_array()?.get(ei)
    }

    fn fs_entry_mut(&mut self, slot: usize) -> Option<&mut Value> {
        let (gi, ei) = self.fs_entry_pos(slot)?;
        match mp::path_mut(&mut self.body, &[lh::BODY_FOOTSWITCH, FS_GROUPS])? {
            Value::Array(gs) => match gs.get_mut(gi)? {
                Value::Array(es) => es.get_mut(ei),
                _ => None,
            },
            _ => None,
        }
    }

    /// Label of the switch toggling the block bypass ("FS3"), or `None`.
    pub fn bypass_target(&self, slot: usize) -> Option<&'static str> {
        self.fs_entry_pos(slot).and_then(|(gi, _)| BYPASS_TARGETS.get(gi).copied())
    }

    /// Slots whose bypass hangs off `target`, in order.
    pub fn bypass_blocks_on(&self, target: &str) -> Vec<i64> {
        let Some(gi) = BYPASS_TARGETS.iter().position(|t| *t == target) else { return Vec::new() };
        self.fs_groups()
            .get(gi)
            .map(|g| g.iter().filter_map(|e| fs_block(e)).map(|b| b - 1).collect())
            .unwrap_or_default()
    }

    /// Customizable label of the FS assigned to the block.
    pub fn footswitch_label(&self, slot: usize) -> Option<String> {
        self.fs_entry(slot).map(|e| mp::path(e, &[FS_TARGET, FST_LABEL]).map(mp::text).unwrap_or_default())
    }

    /// Resolved Auto color (key 6) of the block FS.
    pub fn footswitch_color(&self, slot: usize) -> Option<i64> {
        self.fs_entry(slot).and_then(|e| mp::path(e, &[FS_TARGET, FST_LEDCOLOR])).and_then(mp::as_int)
    }

    /// FS palette color index (0=Auto … 11=Off).
    pub fn footswitch_color_index(&self, slot: usize) -> Option<i64> {
        let e = self.fs_entry(slot)?;
        Some(if mp::get(e, FS_COLOR_CUSTOM).is_some_and(mp::truthy) {
            int_or(mp::get(e, FS_COLOR_INDEX), 0)
        } else {
            0
        })
    }

    fn slots_on(&self, target: &str) -> Vec<usize> {
        self.bypass_blocks_on(target).into_iter().filter(|s| *s >= 0).map(|s| s as usize).collect()
    }

    /// Label of footswitch `target` ("Multiple" if it differs per block).
    pub fn footswitch_label_for(&self, target: &str) -> Option<String> {
        let labels: BTreeSet<Option<String>> =
            self.slots_on(target).iter().map(|s| self.footswitch_label(*s)).collect();
        match labels.len() {
            0 => None,
            1 => labels.into_iter().next().flatten(),
            _ => Some("Multiple".into()),
        }
    }

    /// Color index of footswitch `target` (0=Auto if none/differs).
    pub fn footswitch_color_index_for(&self, target: &str) -> i64 {
        let idxs: BTreeSet<Option<i64>> =
            self.slots_on(target).iter().map(|s| self.footswitch_color_index(*s)).collect();
        if idxs.len() == 1 { idxs.into_iter().next().flatten().unwrap_or(0) } else { 0 }
    }

    /// Rename ALL blocks hanging off footswitch `target`.
    pub fn set_fs_label_for(&mut self, target: &str, text: &str) -> Result<()> {
        let slots = self.slots_on(target);
        if slots.is_empty() {
            return Err(invalid(format!("footswitch {target} has no assignments")));
        }
        self.checkpoint(None);
        for s in slots {
            self.set_fs_entry_label(s, text);
        }
        Ok(())
    }

    /// Reset footswitch `target` label to the model name.
    pub fn reset_fs_label_for(&mut self, target: &str) {
        let slots = self.slots_on(target);
        if slots.is_empty() {
            return;
        }
        self.checkpoint(None);
        for s in slots {
            let name = self.model_display(s);
            self.set_fs_entry_label(s, &name);
        }
    }

    /// Set the LED color of ALL blocks on footswitch `target`.
    pub fn set_fs_color_index_for(&mut self, target: &str, index: i64) -> Result<()> {
        check_color(index)?;
        let slots = self.slots_on(target);
        if slots.is_empty() {
            return Err(invalid(format!("footswitch {target} has no assignments")));
        }
        self.checkpoint(None);
        for s in slots {
            self.set_fs_entry_color(s, index);
        }
        Ok(())
    }

    fn set_fs_entry_label(&mut self, slot: usize, text: &str) {
        if let Some(t) = self.fs_entry_mut(slot).and_then(|e| mp::get_mut(e, FS_TARGET)) {
            mp::set(t, FST_LABEL, nul_str(text));
        }
    }

    fn set_fs_entry_color(&mut self, slot: usize, index: i64) {
        if let Some(e) = self.fs_entry_mut(slot) {
            mp::set(e, FS_COLOR_INDEX, Value::from(index));
            mp::set(e, FS_COLOR_CUSTOM, Value::Boolean(index != 0));
        }
    }

    /// `{source, num, min, max}` of the parameter's controller.
    pub fn controller_assignment(&self, slot: usize, param_idx: usize) -> Option<ControllerAssignment> {
        self.controllers_in_order().into_iter().find(|c| c.0 == slot && c.1 == param_idx as i64).and_then(
            |(_, _, i, j)| {
                let d = self.ctl_def(i, j)?;
                let num = int_or(mp::get(d, CTLD_NUM), 0);
                Some(ControllerAssignment {
                    source: ctrl_source_label(num),
                    num,
                    min: get_or_nil(d, CTLD_MIN),
                    max: get_or_nil(d, CTLD_MAX),
                })
            },
        )
    }

    /// Display name of the model in the slot (default FS label).
    pub fn model_display(&self, slot: usize) -> String {
        self.slot_model_name(slot)
            .and_then(catalog::model_info)
            .and_then(|i| i.display_name.clone())
            .unwrap_or_else(|| format!("Block {}", slot + 1))
    }

    fn ensure_fs_groups(&mut self) -> &mut Vec<Value> {
        if !mp::get(&self.body, lh::BODY_FOOTSWITCH).is_some_and(mp::is_map) {
            let fs = map([(7, Value::from(2)), (FS_GROUPS, Value::Array(vec![Value::Nil; FS_GROUP_EXP_TOE + 1]))]);
            mp::set(&mut self.body, lh::BODY_FOOTSWITCH, fs);
        }
        let fs = mp::get_mut(&mut self.body, lh::BODY_FOOTSWITCH).expect("just ensured");
        if !matches!(mp::get(fs, FS_GROUPS), Some(Value::Array(_))) {
            mp::set(fs, FS_GROUPS, Value::Array(vec![Value::Nil; FS_GROUP_EXP_TOE + 1]));
        }
        let Some(Value::Array(groups)) = mp::get_mut(fs, FS_GROUPS) else { unreachable!() };
        while groups.len() <= FS_GROUP_EXP_TOE {
            groups.push(Value::Nil);
        }
        groups
    }

    fn detach_fs_entry(groups: &mut [Value], slot: usize) -> Option<Value> {
        let mut found = None;
        for g in groups.iter_mut() {
            let Value::Array(entries) = g else { continue };
            if entries.is_empty() {
                continue;
            }
            let mut kept = Vec::new();
            for e in entries.drain(..) {
                if fs_block(&e) == Some(slot as i64 + 1) {
                    found = Some(e);
                } else {
                    kept.push(e);
                }
            }
            *g = if kept.is_empty() { Value::Nil } else { Value::Array(kept) };
        }
        found
    }

    fn new_fs_entry(&self, slot: usize) -> Value {
        let enabled = self.chain().ok().and_then(|c| c.get(slot).cloned().flatten()).is_some_and(|b| b.enabled);
        map([
            (FS_ORDER, Value::from(0)),
            (
                FS_TARGET,
                map([
                    (0, Value::from(1)),
                    (FST_LABEL, nul_str(&self.model_display(slot))),
                    (FST_LEDCOLOR, Value::from(DEFAULT_LED_COLOR)),
                    (FST_ENABLED, Value::Boolean(enabled)),
                    (FST_BLOCK, Value::from(slot as i64 + 1)),
                ]),
            ),
            (FS_MOMENTARY, Value::Boolean(false)),
            (13, Value::Boolean(false)),
            (14, Value::from("\0")),
            (15, Value::Boolean(false)),
            (16, Value::from(0)),
        ])
    }

    /// Assign (or move) the block's bypass to the footswitch/toe `target`.
    pub fn set_bypass_assign(&mut self, slot: usize, target: &str) -> Result<()> {
        let gi = BYPASS_TARGETS
            .iter()
            .position(|t| *t == target)
            .ok_or_else(|| invalid(format!("unknown bypass target: {target:?}")))?;
        if self.chain()?.get(slot).cloned().flatten().is_none() {
            return Err(invalid(format!("slot {slot} is empty")));
        }
        self.checkpoint(None);
        let fresh = self.new_fs_entry(slot);
        let groups = self.ensure_fs_groups();
        let mut entry = Self::detach_fs_entry(groups, slot).unwrap_or(fresh);
        let mut group: Vec<Value> = groups[gi].as_array().cloned().unwrap_or_default();
        let order = group.iter().map(|e| int_or(mp::get(e, FS_ORDER), 0)).max().map(|m| m + 1).unwrap_or(0);
        mp::set(&mut entry, FS_ORDER, Value::from(order));
        if let Some(t) = mp::get_mut(&mut entry, FS_TARGET) {
            mp::set(t, FST_BLOCK, Value::from(slot as i64 + 1));
        }
        group.push(entry);
        groups[gi] = Value::Array(group);
        Ok(())
    }

    /// Remove the block's bypass assignment.
    pub fn clear_bypass_assign(&mut self, slot: usize) {
        self.checkpoint(None);
        let groups = self.ensure_fs_groups();
        Self::detach_fs_entry(groups, slot);
    }

    /// Rename the label of the FS assigned to the block.
    pub fn set_fs_label(&mut self, slot: usize, text: &str) -> Result<()> {
        if self.fs_entry_pos(slot).is_none() {
            return Err(invalid(format!("slot {slot} has no bypass assignment")));
        }
        self.checkpoint(None);
        self.set_fs_entry_label(slot, text);
        Ok(())
    }

    /// Reset the FS label to the model's display name.
    pub fn reset_fs_label(&mut self, slot: usize) -> Result<()> {
        let name = self.model_display(slot);
        self.set_fs_label(slot, &name)
    }

    /// Set the FS LED color by palette index (0=Auto … 11=Off).
    pub fn set_fs_color_index(&mut self, slot: usize, index: i64) -> Result<()> {
        check_color(index)?;
        if self.fs_entry_pos(slot).is_none() {
            return Err(invalid(format!("slot {slot} has no bypass assignment")));
        }
        self.checkpoint(None);
        self.set_fs_entry_color(slot, index);
        Ok(())
    }

    // --- controllers (body[4]) ---

    fn ctl_def(&self, i: usize, j: usize) -> Option<&Value> {
        mp::get(&self.body, lh::BODY_CONTROLLER)?
            .as_array()?
            .get(i)?
            .as_array()?
            .get(j)
            .and_then(|c| mp::get(c, CTL_DEF))
    }

    fn ctl_def_mut(&mut self, i: usize, j: usize) -> Option<&mut Value> {
        match mp::get_mut(&mut self.body, lh::BODY_CONTROLLER)? {
            Value::Array(lists) => match lists.get_mut(i)? {
                Value::Array(entries) => entries.get_mut(j).and_then(|c| mp::get_mut(c, CTL_DEF)),
                _ => None,
            },
            _ => None,
        }
    }

    /// `@controller` number → target block slot (role-based binding).
    fn controller_targets(&self) -> HashMap<i64, usize> {
        let mut targets = HashMap::new();
        for (slot, blk) in self.chain().unwrap_or_default().iter().enumerate() {
            let Some(md) = blk.as_ref().and_then(|b| catalog::lookup(b.model_id)) else { continue };
            if md.name.starts_with("HD2_Wah") {
                targets.entry(1).or_insert(slot);
            } else if md.name.starts_with("HD2_Vol") {
                targets.entry(2).or_insert(slot);
            }
        }
        targets
    }

    /// `(slot, param_idx, list idx, entry idx)` for each bindable controller.
    fn controllers_in_order(&self) -> Vec<(usize, i64, usize, usize)> {
        let targets = self.controller_targets();
        let mut out = Vec::new();
        let Some(lists) = mp::get(&self.body, lh::BODY_CONTROLLER).and_then(Value::as_array) else { return out };
        for (i, entries) in lists.iter().enumerate() {
            let Some(entries) = entries.as_array() else { continue };
            for (j, ctl) in entries.iter().enumerate() {
                let Some(d) = mp::get(ctl, CTL_DEF) else { continue };
                if let Some(slot) = targets.get(&int_or(mp::get(d, CTLD_NUM), -1)) {
                    out.push((*slot, int_or(mp::get(d, CTLD_PARAM), -1), i, j));
                }
            }
        }
        out
    }

    fn remove_controllers(&mut self, nums: &[i64]) {
        if let Some(Value::Array(lists)) = mp::get_mut(&mut self.body, lh::BODY_CONTROLLER) {
            for entries in lists.iter_mut() {
                if let Value::Array(es) = entries {
                    es.retain(|c| {
                        !mp::path(c, &[CTL_DEF, CTLD_NUM]).and_then(mp::as_int).is_some_and(|n| nums.contains(&n))
                    });
                }
            }
        }
    }

    /// Adjust Min/Max of an EXISTING controller.
    pub fn set_controller_min_max(&mut self, slot: usize, param_idx: usize, lo: f64, hi: f64) -> Result<()> {
        let Some(&(_, _, i, j)) = self.controllers_in_order().iter().find(|c| c.0 == slot && c.1 == param_idx as i64)
        else {
            return Err(invalid(format!("slot {slot} param {param_idx} has no controller")));
        };
        self.checkpoint(Some(Gesture::Ctl(slot, param_idx)));
        if let Some(d) = self.ctl_def_mut(i, j) {
            mp::set(d, CTLD_MIN, Value::F64(lo));
            mp::set(d, CTLD_MAX, Value::F64(hi));
        }
        Ok(())
    }

    /// Remove the parameter's controller and clean up snapshots.
    pub fn clear_controller_assign(&mut self, slot: usize, param_idx: usize) -> Result<()> {
        let num = self
            .controllers_in_order()
            .iter()
            .find(|c| c.0 == slot && c.1 == param_idx as i64)
            .and_then(|&(_, _, i, j)| self.ctl_def(i, j))
            .and_then(|d| mp::get(d, CTLD_NUM))
            .and_then(mp::as_int)
            .ok_or_else(|| invalid(format!("slot {slot} param {param_idx} has no controller")))?;
        self.checkpoint(None);
        self.remove_controllers(&[num]);
        self.reset_snapshot_controller(num);
        Ok(())
    }

    fn reset_snapshot_controller(&mut self, num: i64) {
        if let Some(Value::Array(snaps)) = mp::path_mut(&mut self.body, &[lh::BODY_SNAPSHOTS, lh::SNAPS_LIST]) {
            for snap in snaps {
                if let Some(Value::Array(entries)) = mp::get_mut(snap, SNAP_CTL_VALUES) {
                    for e in entries {
                        if let Value::Array(a) = e
                            && a.len() >= 3
                            && mp::as_int(&a[1]) == Some(num - 1)
                        {
                            a[0] = Value::Boolean(false);
                            a[1] = Value::from(SNAP_CTL_NONE);
                            a[2] = Value::Nil;
                        }
                    }
                }
            }
        }
    }

    /// Creating a new controller is RE-blocked for arbitrary params (spec 09).
    pub fn set_controller_assign(&mut self, slot: usize, param_idx: usize, source: &str) -> Result<()> {
        Err(Error::ControllerAssignUnsupported(format!(
            "creating a controller ({source}) on slot {slot} param {param_idx} requires RE/harvesting against the pedal (see spec 09)"
        )))
    }

    // --- serialization / indices ---

    /// Re-serialize the edited body to the pedal's l6-helix container.
    pub fn to_blob(&self) -> Result<Vec<u8>> {
        lh::build_blob(&self.body)
    }

    /// On-wire index (k101.98) of the block in the chain slot: the RAW index
    /// within DSP_CHAIN (input at 0), usually `slot + 1`.
    pub fn block_index(&self, slot: usize) -> Result<usize> {
        let idxs = self.slot_raw_indices()?;
        let raw = *idxs
            .get(slot)
            .ok_or_else(|| invalid(format!("slot {slot} out of range (0-{})", idxs.len() as i64 - 1)))?;
        if !lh::entry_class(&self.full_chain()?[raw]).is_some_and(|c| OCCUPIED_CLASSES.contains(&c)) {
            return Err(invalid(format!("slot {slot} is empty")));
        }
        Ok(raw)
    }

    /// Inverse of [`Self::block_index`]; `None` for input/output/out of range.
    pub fn slot_from_block_index(&self, raw_idx: i64) -> Option<usize> {
        let idxs = self.slot_raw_indices().ok()?;
        if raw_idx < 0 {
            return None;
        }
        idxs.iter().position(|&i| i as i64 == raw_idx)
    }

    // --- export .pgp ---

    /// JSON L6Preset (.pgp from POD Go Edit) of the current state.
    pub fn to_pgp(&self, name: &str) -> Result<Json> {
        let meta = mp::get(&self.body, lh::BODY_META);
        let mut tone = JMap::new();
        tone.insert("controller".into(), json!({"dsp0": self.pgp_controllers()}));
        tone.insert("dsp0".into(), Json::Object(self.pgp_dsp0()?));
        tone.insert("dsp1".into(), json!({}));
        tone.insert("footswitch".into(), json!({"dsp0": self.pgp_footswitch()}));
        tone.insert("global".into(), self.pgp_global());
        for (k, v) in self.pgp_snapshots() {
            tone.insert(k, v);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        Ok(json!({
            "data": {
                "device": DEVICE_ID,
                "device_version": meta.and_then(|m| mp::get(m, 35)).map(mp_to_json).unwrap_or(Json::Null),
                "meta": {
                    "application": APP_NAME,
                    "appversion": APP_VERSION,
                    "build_sha": meta.and_then(|m| mp::get(m, 37)).map(mp::text).unwrap_or_default(),
                    "modifieddate": now,
                    "name": name,
                },
                "tone": Json::Object(tone),
            },
            "meta": {"original": 0, "pbn": 0, "premium": 0},
            "schema": PGP_SCHEMA,
            "version": PGP_VERSION,
        }))
    }

    fn pgp_dsp0(&self) -> Result<JMap<String, Json>> {
        let mut out = JMap::new();
        let mut slot = 0usize;
        for entry in self.full_chain()? {
            let payload = mp::get(entry, lh::ENTRY_PAYLOAD).unwrap_or(&Value::Nil);
            let values = || {
                mp::path(payload, &[lh::IO_PARAMS, lh::PARAMS_VALUES])
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            };
            match lh::entry_class(entry) {
                Some(lh::CLASS_INPUT) => {
                    let mut o = JMap::new();
                    o.insert(
                        "@input".into(),
                        mp::get(payload, lh::IO_INPUT_SETTING).map(mp_to_json).unwrap_or(Json::Null),
                    );
                    o.insert("@model".into(), json!(INPUT_MODEL));
                    for (n, v) in INPUT_PARAM_NAMES.iter().zip(values()) {
                        o.insert((*n).into(), mp_to_json(&v));
                    }
                    out.insert("input".into(), Json::Object(o));
                }
                Some(lh::CLASS_OUTPUT) => {
                    let mut o = JMap::new();
                    o.insert("@model".into(), json!(OUTPUT_MODEL));
                    o.insert(
                        "@output".into(),
                        mp::get(payload, lh::IO_OUTPUT_SETTING).map(mp_to_json).unwrap_or(Json::Null),
                    );
                    for (n, v) in OUTPUT_PARAM_NAMES.iter().zip(values()) {
                        o.insert((*n).into(), mp_to_json(&v));
                    }
                    out.insert("output".into(), Json::Object(o));
                }
                Some(lh::CLASS_EMPTY) => {
                    out.insert(format!("block{slot}"), json!({"@position": slot}));
                    slot += 1;
                }
                Some(lh::CLASS_BLOCK) => {
                    out.insert(format!("block{slot}"), Json::Object(self.pgp_block(payload, slot)?));
                    slot += 1;
                }
                Some(lh::CLASS_LOOPER) => {
                    return Err(Error::UnknownModel(format!(
                        "slot {slot}: .pgp export of the looper is not supported yet"
                    )));
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn pgp_block(&self, payload: &Value, position: usize) -> Result<JMap<String, Json>> {
        let model_id = mp::path(payload, &[lh::BLK_MODEL, lh::MODEL_ID]).and_then(mp::as_int).unwrap_or(-1);
        let md = catalog::lookup(model_id);
        let info = md.and_then(|m| catalog::model_info(&m.name));
        let (Some(md), Some(info)) = (md, info) else {
            return Err(Error::UnknownModel(format!(
                "block in slot {position}: model {model_id} outside the catalog (run tools/harvest_catalog.py)"
            )));
        };
        let values = mp::path(payload, &[lh::BLK_PARAMS, lh::PARAMS_VALUES])
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if values.len() != md.params.len() {
            return Err(Error::UnknownModel(format!(
                "{}: {} values vs {} names (catalog outdated for this firmware)",
                md.name,
                values.len(),
                md.params.len()
            )));
        }
        let mut b = JMap::new();
        b.insert("@enabled".into(), mp::get(payload, lh::BLK_ENABLED).map(mp_to_json).unwrap_or(Json::Null));
        b.insert("@model".into(), json!(md.name));
        if mp::get(payload, lh::BLK_CATEGORY).and_then(mp::as_int) == Some(CATEGORY_AMP) {
            b.insert("@bypassvolume".into(), json!(1.0));
        }
        b.insert(
            "@no_snapshot_bypass".into(),
            mp::path(payload, &[lh::BLK_MODEL, lh::MODEL_NO_SNAPSHOT_BYPASS])
                .map(mp_to_json)
                .unwrap_or(Json::Bool(false)),
        );
        b.insert("@position".into(), json!(position));
        b.insert("@type".into(), info.r#type.map(|t| json!(t)).unwrap_or(Json::Null));
        for (n, v) in md.params.iter().zip(values.iter()) {
            b.insert(n.clone(), mp_to_json(v));
        }
        Ok(b)
    }

    fn block_param_names(&self, slot: usize) -> Vec<String> {
        self.chain()
            .ok()
            .and_then(|c| c.get(slot).cloned().flatten())
            .and_then(|b| catalog::lookup(b.model_id))
            .map(|m| m.params.clone())
            .unwrap_or_default()
    }

    fn pname(names: &[String], idx: i64) -> String {
        usize::try_from(idx).ok().and_then(|i| names.get(i).cloned()).unwrap_or_else(|| format!("P{idx}"))
    }

    fn pgp_controllers(&self) -> Json {
        let mut out = JMap::new();
        for (slot, pidx, i, j) in self.controllers_in_order() {
            let Some(d) = self.ctl_def(i, j) else { continue };
            let names = self.block_param_names(slot);
            let blk = out.entry(format!("block{slot}")).or_insert_with(|| json!({}));
            blk.as_object_mut().unwrap().insert(
                Self::pname(&names, pidx),
                json!({
                    "@controller": mp::get(d, CTLD_NUM).map(mp_to_json),
                    "@max": mp::get(d, CTLD_MAX).map(mp_to_json),
                    "@min": mp::get(d, CTLD_MIN).map(mp_to_json),
                }),
            );
        }
        Json::Object(out)
    }

    fn pgp_footswitch(&self) -> Json {
        let mut out = JMap::new();
        for (gi, group) in self.fs_groups().iter().enumerate() {
            for e in group {
                let t = mp::get(e, FS_TARGET).unwrap_or(&Value::Nil);
                let mut item = JMap::new();
                item.insert("@fs_enabled".into(), mp::get(t, FST_ENABLED).map(mp_to_json).unwrap_or(Json::Null));
                item.insert("@fs_index".into(), json!(gi + 1));
                item.insert("@fs_label".into(), json!(mp::get(t, FST_LABEL).map(mp::text).unwrap_or_default()));
                item.insert("@fs_ledcolor".into(), mp::get(t, FST_LEDCOLOR).map(mp_to_json).unwrap_or(Json::Null));
                item.insert("@fs_momentary".into(), json!(mp::get(e, FS_MOMENTARY).is_some_and(mp::truthy)));
                if int_or(mp::get(e, FS_ORDER), 0) == 0 {
                    item.insert("@fs_primary".into(), json!(true));
                }
                out.insert(format!("block{}", int_or(mp::get(t, FST_BLOCK), 0) - 1), Json::Object(item));
            }
        }
        Json::Object(out)
    }

    fn pgp_global(&self) -> Json {
        let snaps = mp::get(&self.body, lh::BODY_SNAPSHOTS);
        let snap_get = |k: i64| snaps.and_then(|s| mp::get(s, k)).map(mp_to_json).unwrap_or(json!(0));
        json!({
            "@current_snapshot": snap_get(lh::SNAPS_CURRENT),
            "@cursor_group": "block0",
            "@model": "@global_params",
            "@pedalstate": snap_get(SNAPS_PEDALSTATE),
            "@tempo": mp::path(&self.body, &[lh::BODY_GLOBAL, lh::GLOBAL_TEMPO]).map(mp_to_json).unwrap_or(Json::Null),
        })
    }

    fn pgp_snapshots(&self) -> Vec<(String, Json)> {
        let controllers = self.controllers_in_order();
        let mut out = Vec::new();
        let Some(list) = mp::path(&self.body, &[lh::BODY_SNAPSHOTS, lh::SNAPS_LIST]).and_then(Value::as_array) else {
            return out;
        };
        for (i, snap) in list.iter().enumerate() {
            let enables = mp::get(snap, lh::SNAP_ENABLES).and_then(Value::as_array).cloned().unwrap_or_default();
            let by_num: HashMap<i64, &Vec<Value>> = mp::get(snap, SNAP_CTL_VALUES)
                .and_then(Value::as_array)
                .map(|es| {
                    es.iter()
                        .filter_map(Value::as_array)
                        .filter(|a| a.len() >= 3 && !a[2].is_nil())
                        .filter_map(|a| mp::as_int(&a[1]).map(|n| (n, a)))
                        .collect()
                })
                .unwrap_or_default();
            let mut ctl_out = JMap::new();
            for &(slot, pidx, ci, cj) in &controllers {
                let Some(num) = self.ctl_def(ci, cj).and_then(|d| mp::get(d, CTLD_NUM)).and_then(mp::as_int) else {
                    continue;
                };
                // Python raises KeyError here; we skip a missing value instead.
                let Some(entry) = by_num.get(&(num - 1)) else { continue };
                let names = self.block_param_names(slot);
                let blk = ctl_out.entry(format!("block{slot}")).or_insert_with(|| json!({}));
                blk.as_object_mut().unwrap().insert(
                    Self::pname(&names, pidx),
                    json!({"@fs_enabled": mp_to_json(&entry[0]), "@value": mp_to_json(&entry[2])}),
                );
            }
            let mut blocks = JMap::new();
            for j in 0..10 {
                let v = enables
                    .get(j + 1)
                    .and_then(Value::as_array)
                    .and_then(|p| p.get(1))
                    .map(mp_to_json)
                    .unwrap_or(Json::Null);
                blocks.insert(format!("block{j}"), v);
            }
            out.push((
                format!("snapshot{i}"),
                json!({
                    "@ledcolor": mp::get(snap, SNAP_LEDCOLOR).map(mp_to_json).unwrap_or(json!(0)),
                    "@name": mp::get(snap, lh::SNAP_NAME).map(mp::text).unwrap_or_default(),
                    "@pedalstate": mp::get(snap, 11).map(mp_to_json).unwrap_or(json!(0)),
                    "@tempo": mp::get(snap, lh::SNAP_TEMPO).map(mp_to_json),
                    "@valid": mp::get(snap, lh::SNAP_VALID).map(mp_to_json),
                    "blocks": {"dsp0": Json::Object(blocks)},
                    "controllers": {"dsp0": Json::Object(ctl_out)},
                }),
            ));
        }
        out
    }

    // --- import .pgp ---

    /// Build an editor from a `.pgp` JSON. Returns the editor and the list of
    /// models that could not be mapped (left as empty slots).
    pub fn from_pgp(pgp: &Json) -> (PresetEditor, Vec<String>) {
        let empty = JMap::new();
        let data = pgp.get("data").and_then(Json::as_object).unwrap_or(&empty);
        let tone = data.get("tone").and_then(Json::as_object).unwrap_or(&empty);
        let sub = |k: &str| tone.get(k).and_then(|v| v.get("dsp0")).and_then(Json::as_object).unwrap_or(&empty);
        let dsp0 = tone.get("dsp0").and_then(Json::as_object).unwrap_or(&empty);
        let mut warnings = Vec::new();
        let body = map([
            (0, pgp_to_dsp0(dsp0, &mut warnings)),
            (1, Value::Map(vec![])),
            (2, Value::Map(vec![])),
            (3, pgp_to_footswitch(sub("footswitch"))),
            (4, pgp_to_controllers(sub("controller"), dsp0)),
            (5, pgp_to_global(tone.get("global").and_then(Json::as_object).unwrap_or(&empty))),
            (7, pgp_to_meta(data)),
            (10, pgp_to_snapshots(tone)),
        ]);
        (PresetEditor::from_body(body), warnings)
    }
}

fn fs_block(entry: &Value) -> Option<i64> {
    mp::path(entry, &[FS_TARGET, FST_BLOCK]).and_then(mp::as_int)
}

fn check_color(index: i64) -> Result<()> {
    if !(0..FS_COLOR_NAMES.len() as i64).contains(&index) {
        return Err(invalid(format!("color index out of range: {index}")));
    }
    Ok(())
}

fn empty_params_node() -> Value {
    map([
        (lh::PARAMS_TOTAL, Value::from(0)),
        (lh::PARAMS_SNAPSHOTTABLE, Value::from(0)),
        (lh::PARAMS_VALUES, Value::Array(vec![])),
    ])
}

fn empty_entry() -> Value {
    map([(lh::ENTRY_CLASS, Value::from(lh::CLASS_EMPTY)), (lh::ENTRY_PAYLOAD, Value::Nil)])
}

fn jbool(o: &JMap<String, Json>, k: &str, default: bool) -> bool {
    match o.get(k) {
        None => default,
        Some(v) => match v {
            Json::Null => false,
            Json::Bool(b) => *b,
            Json::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
            Json::String(s) => !s.is_empty(),
            Json::Array(a) => !a.is_empty(),
            Json::Object(m) => !m.is_empty(),
        },
    }
}

fn jfloat(o: &JMap<String, Json>, k: &str, default: f64) -> Value {
    Value::F64(o.get(k).and_then(Json::as_f64).unwrap_or(default))
}

fn jraw(o: &JMap<String, Json>, k: &str, default: Value) -> Value {
    o.get(k).map(json_to_mp).unwrap_or(default)
}

fn jstr(o: &JMap<String, Json>, k: &str, default: &str) -> String {
    o.get(k).and_then(Json::as_str).unwrap_or(default).to_string()
}

fn pgp_to_dsp0(dsp0: &JMap<String, Json>, warnings: &mut Vec<String>) -> Value {
    let mut keys: Vec<&String> = Vec::new();
    if let Some((k, _)) = dsp0.get_key_value("input") {
        keys.push(k);
    }
    let mut blocks: Vec<&String> = dsp0.keys().filter(|k| k.starts_with("block")).collect();
    blocks.sort(); // Python sorts the key strings ("block10" < "block2")
    keys.extend(blocks);
    if let Some((k, _)) = dsp0.get_key_value("output") {
        keys.push(k);
    }
    let mut full = Vec::new();
    for key in keys {
        let Some(value) = dsp0[key].as_object() else { continue };
        if key == "input" {
            full.push(map([
                (lh::ENTRY_CLASS, Value::from(lh::CLASS_INPUT)),
                (
                    lh::ENTRY_PAYLOAD,
                    map([
                        (lh::IO_INPUT_SETTING, jraw(value, "@input", Value::from(0))),
                        (
                            lh::IO_PARAMS,
                            map([
                                (lh::PARAMS_TOTAL, Value::from(3)),
                                (lh::PARAMS_SNAPSHOTTABLE, Value::from(3)),
                                (
                                    lh::PARAMS_VALUES,
                                    Value::Array(vec![
                                        Value::Boolean(jbool(value, "noiseGate", false)),
                                        jfloat(value, "threshold", -96.0),
                                        jfloat(value, "decay", 0.1),
                                    ]),
                                ),
                            ]),
                        ),
                    ]),
                ),
            ]));
        } else if key == "output" {
            full.push(map([
                (lh::ENTRY_CLASS, Value::from(lh::CLASS_OUTPUT)),
                (
                    lh::ENTRY_PAYLOAD,
                    map([
                        (lh::IO_OUTPUT_SETTING, jraw(value, "@output", Value::from(0))),
                        (
                            lh::IO_PARAMS,
                            map([
                                (lh::PARAMS_TOTAL, Value::from(2)),
                                (lh::PARAMS_SNAPSHOTTABLE, Value::from(2)),
                                (
                                    lh::PARAMS_VALUES,
                                    Value::Array(vec![jfloat(value, "pan", 0.5), jfloat(value, "gain", 0.0)]),
                                ),
                            ]),
                        ),
                    ]),
                ),
            ]));
        } else {
            match value.get("@model").and_then(Json::as_str) {
                None => full.push(empty_entry()),
                Some(model) => match catalog::model_info(model) {
                    Some(info)
                        if info.wire_id.is_some() && info.param_order.is_some() && info.wire_category.is_some() =>
                    {
                        full.push(pgp_to_block(value, info))
                    }
                    _ => {
                        warnings.push(model.to_string());
                        full.push(empty_entry());
                    }
                },
            }
        }
    }
    map([(21, Value::from(0)), (lh::DSP_CHAIN, Value::Array(full))])
}

fn pgp_to_block(value: &JMap<String, Json>, info: &ModelInfo) -> Value {
    let order = info.param_order.as_ref().expect("checked by caller");
    let values: Vec<Value> = order
        .iter()
        .map(|p| value.get(p).or_else(|| info.defaults.get(p)).map(json_to_mp).unwrap_or(Value::F64(0.0)))
        .collect();
    let n = values.len() as i64;
    let n_extras = order.iter().filter(|p| p.starts_with('@')).count() as i64;
    let enabled = match value.get("@enabled") {
        None => Value::Boolean(true),
        Some(Json::Number(x)) => Value::Boolean(x.as_f64().is_some_and(|f| f != 0.0)),
        Some(other) => json_to_mp(other),
    };
    map([
        (lh::ENTRY_CLASS, Value::from(lh::CLASS_BLOCK)),
        (
            lh::ENTRY_PAYLOAD,
            map([
                (lh::BLK_CATEGORY, Value::from(info.wire_category.unwrap_or(0))),
                (lh::BLK_ENABLED, enabled),
                (
                    lh::BLK_PARAMS,
                    map([
                        (lh::PARAMS_TOTAL, Value::from(n)),
                        (lh::PARAMS_SNAPSHOTTABLE, Value::from(n - n_extras)),
                        (lh::PARAMS_VALUES, Value::Array(values)),
                    ]),
                ),
                (BLK_PARAMS_AUX, empty_params_node()),
                (
                    lh::BLK_MODEL,
                    map([
                        (lh::MODEL_NO_SNAPSHOT_BYPASS, Value::Boolean(jbool(value, "@no_snapshot_bypass", false))),
                        (lh::MODEL_ID, Value::from(info.wire_id.unwrap_or(-1))),
                        (lh::MODEL_UNKNOWN_26, Value::from(-1)),
                    ]),
                ),
            ]),
        ),
    ])
}

fn block_key_to_slot(bk: &str) -> i64 {
    bk.replace("block", "").parse().unwrap_or(0)
}

fn param_name_to_idx(bk: &str, pname: &str, dsp0: &JMap<String, Json>) -> i64 {
    let model = dsp0.get(bk).and_then(|b| b.get("@model")).and_then(Json::as_str).unwrap_or("");
    catalog::model_info(model)
        .and_then(|i| i.param_order.as_ref())
        .and_then(|o| o.iter().position(|p| p == pname))
        .map(|p| p as i64)
        .unwrap_or(0)
}

fn pgp_to_footswitch(tone_fs: &JMap<String, Json>) -> Value {
    let mut groups: Vec<Vec<Value>> = vec![Vec::new(); 9];
    for (bk, entry) in tone_fs {
        let Some(entry) = entry.as_object() else { continue };
        let slot = block_key_to_slot(bk);
        let gi = entry.get("@fs_index").and_then(Json::as_i64).unwrap_or(1) - 1;
        if gi < 0 || gi >= groups.len() as i64 {
            continue;
        }
        groups[gi as usize].push(map([
            (FS_ORDER, Value::from(if jbool(entry, "@fs_primary", false) { 0 } else { 999 })),
            (
                FS_TARGET,
                map([
                    (0, Value::from(1)),
                    (FST_LABEL, nul_str(&jstr(entry, "@fs_label", ""))),
                    (FST_LEDCOLOR, jraw(entry, "@fs_ledcolor", Value::from(0))),
                    (FST_ENABLED, Value::Boolean(jbool(entry, "@fs_enabled", true))),
                    (FST_BLOCK, Value::from(slot + 1)),
                ]),
            ),
            (FS_MOMENTARY, Value::Boolean(jbool(entry, "@fs_momentary", false))),
            (13, Value::Boolean(false)),
            (14, Value::from("\0")),
            (FS_COLOR_CUSTOM, Value::Boolean(false)),
            (FS_COLOR_INDEX, Value::from(0)),
        ]));
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|mut g| {
            if g.is_empty() {
                return Value::Nil;
            }
            g.sort_by_key(|e| int_or(mp::get(e, FS_ORDER), 0)); // stable, like Python
            for (i, e) in g.iter_mut().enumerate() {
                mp::set(e, FS_ORDER, Value::from(i as i64));
            }
            Value::Array(g)
        })
        .collect();
    map([(7, Value::from(2)), (FS_GROUPS, Value::Array(groups))])
}

fn pgp_to_controllers(tone_ctl: &JMap<String, Json>, dsp0: &JMap<String, Json>) -> Value {
    let mut out: Vec<Value> = vec![Value::Nil; 12];
    for (bk, params) in tone_ctl {
        let slot = block_key_to_slot(bk);
        let Some(params) = params.as_object() else { continue };
        for (pname, ci) in params {
            let Some(ci) = ci.as_object() else { continue };
            let Some(num) = ci.get("@controller").and_then(Json::as_i64) else { continue };
            if num < 0 {
                continue;
            }
            while out.len() as i64 <= num {
                out.push(Value::Nil);
            }
            let entry = map([
                (0, Value::from(num - 1)),
                (
                    CTL_DEF,
                    map([
                        (CTLD_NUM, Value::from(num)),
                        (1, Value::from(4)),
                        (CTLD_MIN, jraw(ci, "@min", Value::F64(0.0))),
                        (CTLD_MAX, jraw(ci, "@max", Value::F64(1.0))),
                        (CTLD_PARAM, Value::from(param_name_to_idx(bk, pname, dsp0))),
                        (5, Value::from(slot + 1)),
                        (6, map([(28, Value::from(0)), (29, Value::from(0)), (41, Value::Boolean(false))])),
                        (7, Value::from(0)),
                    ]),
                ),
            ]);
            let slot_v = &mut out[num as usize];
            match slot_v {
                Value::Array(a) => a.push(entry),
                _ => *slot_v = Value::Array(vec![entry]),
            }
        }
    }
    Value::Array(out)
}

fn pgp_to_global(g: &JMap<String, Json>) -> Value {
    map([(lh::GLOBAL_TEMPO, jraw(g, "@tempo", Value::F64(120.0)))])
}

fn pgp_to_meta(data: &JMap<String, Json>) -> Value {
    let sha = data.get("meta").and_then(|m| m.get("build_sha")).and_then(Json::as_str).unwrap_or("");
    map([
        (35, data.get("device_version").map(json_to_mp).unwrap_or(Value::Nil)),
        (36, Value::from("P34\0")),
        (37, if sha.is_empty() { Value::from("") } else { nul_str(sha) }),
    ])
}

fn pgp_to_snapshots(tone: &JMap<String, Json>) -> Value {
    let empty = JMap::new();
    // (block key, param name) → controller number, in insertion order.
    let mut ctl_map: Vec<((String, String), i64)> = Vec::new();
    if let Some(ctl) = tone.get("controller").and_then(|c| c.get("dsp0")).and_then(Json::as_object) {
        for (bk, params) in ctl {
            for (pname, ci) in params.as_object().unwrap_or(&empty) {
                if let Some(n) = ci.get("@controller").and_then(Json::as_i64) {
                    ctl_map.push(((bk.clone(), pname.clone()), n));
                }
            }
        }
    }
    let global = tone.get("global").and_then(Json::as_object).unwrap_or(&empty);
    let mut snap_list = Vec::new();
    for i in 0..4 {
        let sd = tone.get(&format!("snapshot{i}")).and_then(Json::as_object).unwrap_or(&empty);
        let blocks = sd.get("blocks").and_then(|b| b.get("dsp0")).and_then(Json::as_object).unwrap_or(&empty);
        let snap_ctl = sd.get("controllers").and_then(|b| b.get("dsp0")).and_then(Json::as_object).unwrap_or(&empty);

        let mut enables = vec![Value::Array(vec![Value::Boolean(false), Value::Boolean(true)])];
        for j in 0..10 {
            enables.push(Value::Array(vec![
                Value::Boolean(false),
                Value::Boolean(jbool(blocks, &format!("block{j}"), true)),
            ]));
        }
        enables.push(Value::Array(vec![Value::Boolean(false), Value::Boolean(true)]));

        let mut ctl_values = Vec::new();
        for num in 1..=64i64 {
            let found = ctl_map.iter().find_map(|((bk, pname), n)| {
                if *n != num {
                    return None;
                }
                snap_ctl.get(bk).and_then(|b| b.get(pname)).and_then(Json::as_object)
            });
            ctl_values.push(match found {
                Some(sc) => Value::Array(vec![
                    Value::Boolean(jbool(sc, "@fs_enabled", false)),
                    Value::from(num - 1),
                    jraw(sc, "@value", Value::Nil),
                ]),
                None => Value::Array(vec![Value::Boolean(false), Value::from(SNAP_CTL_NONE), Value::Nil]),
            });
        }
        snap_list.push(map([
            (lh::SNAP_VALID, Value::Boolean(jbool(sd, "@valid", false))),
            (SNAP_CTL_VALUES, Value::Array(ctl_values)),
            (lh::SNAP_ENABLES, Value::Array(enables)),
            (lh::SNAP_NAME, nul_str(&jstr(sd, "@name", &format!("SNAPSHOT {}", i + 1)))),
            (lh::SNAP_TEMPO, jraw(sd, "@tempo", Value::F64(120.0))),
            (11, jraw(sd, "@pedalstate", Value::from(0))),
            (SNAP_LEDCOLOR, jraw(sd, "@ledcolor", Value::from(0))),
        ]));
    }
    map([
        (lh::SNAPS_CURRENT, jraw(global, "@current_snapshot", Value::from(0))),
        (SNAPS_PEDALSTATE, jraw(global, "@pedalstate", Value::from(0))),
        (lh::SNAPS_LIST, Value::Array(snap_list)),
    ])
}

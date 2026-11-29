//! Byte-for-byte parity with the Python reference implementation.
//!
//! The golden files are produced by `tools/gen_golden.py` (Python openpodgo) from the
//! offline fixtures in `tests/fixtures/`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use openpodgo_core::mp::{self, Value, map};
use openpodgo_core::{PresetEditor, catalog, l6helix, packets, preset};
use serde_json::Value as Json;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(root().join("tests/fixtures").join(name)).unwrap()
}

fn golden(name: &str) -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)).unwrap()
}

fn summary() -> Json {
    serde_json::from_slice(&golden("summary.json")).unwrap()
}

fn editor_for(name: &str) -> PresetEditor {
    let blob = l6helix::extract_blob(&fixture(&format!("{name}.bin"))).unwrap();
    PresetEditor::new(l6helix::parse_blob(&blob).unwrap())
}

const BLOBS: [&str; 4] = ["spec02_a", "spec02_knob", "spec02_preset2", "eq_acoustic_sim_obj22"];

#[track_caller]
fn assert_bytes(actual: &[u8], expected: &[u8], what: &str) {
    if actual != expected {
        let pos = actual.iter().zip(expected).position(|(a, b)| a != b).unwrap_or(actual.len().min(expected.len()));
        panic!(
            "{what}: differs at byte {pos} (len {} vs {})\n  rust:   {:02x?}\n  python: {:02x?}",
            actual.len(),
            expected.len(),
            &actual[pos.saturating_sub(8)..(pos + 16).min(actual.len())],
            &expected[pos.saturating_sub(8)..(pos + 16).min(expected.len())],
        );
    }
}

#[test]
fn rebuilt_blobs_match_python() {
    for name in BLOBS {
        let ed = editor_for(name);
        assert_bytes(&ed.to_blob().unwrap(), &golden(&format!("{name}.rebuilt.bin")), name);
    }
}

#[test]
fn pgp_export_matches_python() {
    for name in BLOBS {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{name}.pgp.json"));
        let ed = editor_for(name);
        let mut ours = ed.to_pgp("Golden").unwrap();
        ours["data"]["meta"]["modifieddate"] = Json::from(0);
        let theirs: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(ours, theirs, "{name}: .pgp JSON differs");
        // Key order matters for POD Go Edit diffs: compare serialized text too.
        let theirs_txt = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{name}.pgp.json")),
        )
        .unwrap();
        assert_eq!(serde_json::to_string_pretty(&ours).unwrap(), theirs_txt, "{name}: .pgp text differs");
    }
}

#[test]
fn edit_session_matches_python() {
    let sum = summary();
    for name in BLOBS {
        let mut ed = editor_for(name);
        let chain = ed.chain().unwrap();
        let occupied: Vec<usize> = chain.iter().enumerate().filter(|(_, b)| b.is_some()).map(|(i, _)| i).collect();
        let first = occupied[0];
        ed.move_block(first, if first != 9 { 9 } else { 0 }).unwrap();
        assert!(ed.undo());
        assert!(ed.redo());
        let params = ed.chain().unwrap()[occupied[1]].clone().unwrap().params;
        for (idx, val) in params.iter().enumerate() {
            match val {
                Value::Boolean(b) => ed.set_param(occupied[1], idx, Value::Boolean(!b)).unwrap(),
                Value::F32(_) | Value::F64(_) => {
                    ed.set_param(occupied[1], idx, Value::F64(0.25)).unwrap();
                    break;
                }
                _ => {}
            }
        }
        ed.set_bypass(occupied[2], false).unwrap();
        ed.set_bypass_assign(occupied[2], "FS4").unwrap();
        ed.set_fs_color_index(occupied[2], 3).unwrap();
        ed.set_fs_label(occupied[2], "Golden FS").unwrap();
        ed.clear_slot(*occupied.last().unwrap()).unwrap();
        assert_bytes(&ed.to_blob().unwrap(), &golden(&format!("{name}.edited.bin")), name);

        let s = &sum[name];
        let chain: Vec<Json> = ed
            .chain()
            .unwrap()
            .iter()
            .map(|b| b.as_ref().map(|b| Json::from(b.model_id)).unwrap_or(Json::Null))
            .collect();
        assert_eq!(Json::Array(chain), s["chain"], "{name}: chain");
        for (slot, raw) in s["block_index"].as_object().unwrap() {
            let slot: usize = slot.parse().unwrap();
            assert_eq!(ed.block_index(slot).unwrap() as u64, raw.as_u64().unwrap());
            assert_eq!(ed.slot_from_block_index(raw.as_i64().unwrap()), Some(slot));
        }
        let expected: BTreeMap<i64, String> = s["bypass_assignments"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), v.as_str().unwrap().to_string()))
            .collect();
        assert_eq!(ed.bypass_assignments(), expected, "{name}: bypass assignments");
    }
}

#[test]
fn pgp_import_matches_python() {
    for name in ["spec02_a", "spec02_preset2"] {
        let pgp = preset::load_pgp(&root().join(format!("tests/fixtures/{name}.pgp"))).unwrap();
        let (ed, warnings) = PresetEditor::from_pgp(&pgp);
        assert!(warnings.is_empty());
        assert_bytes(&ed.to_blob().unwrap(), &golden(&format!("{name}.from_pgp.bin")), name);
    }
}

#[test]
fn swap_model_matches_python() {
    let mut ed = editor_for("spec02_a");
    ed.swap_model(9, "HD2_DL4AnalogDelayStereo").unwrap();
    assert_bytes(&ed.to_blob().unwrap(), &golden("spec02_a.swap.bin"), "swap");
    let mut ed = editor_for("spec02_a");
    ed.swap_model(9, "HD2_LooperOneSwitchMono").unwrap();
    assert_bytes(&ed.to_blob().unwrap(), &golden("spec02_a.looper.bin"), "looper");
    // Amp slot only accepts amps.
    let mut ed = editor_for("spec02_a");
    assert!(ed.swap_model(5, "HD2_DL4AnalogDelayStereo").is_err());
    assert!(!ed.can_undo(), "a rejected swap must not leave an undo step");
}

#[test]
fn write_packets_match_python() {
    let payload = map([
        (102, Value::from(1001)),
        (100, Value::from(30)),
        (
            101,
            map([
                (98, Value::from(3)),
                (29, Value::Boolean(true)),
                (26, Value::from(0)),
                (28, Value::from(1)),
                (119, Value::F64(0.42)),
            ]),
        ),
    ]);
    let pkt = packets::build_vendor_write(&payload, 7, 0x04, 0x203F).unwrap();
    assert_bytes(&pkt, &golden("write_set_param.bin"), "set_param packet");

    let blob = fixture("spec02_obj22_blob.bin");
    let payload = map([(102, Value::from(1002)), (100, Value::from(21)), (101, map([(110, Value::Binary(blob))]))]);
    let frames = packets::build_vendor_write_chunked(&payload, 5, 0x2100, 0x04);
    let lens: Vec<Json> = frames.iter().map(|f| Json::from(f.len())).collect();
    assert_eq!(Json::Array(lens), summary()["chain_frame_lengths"]);
    assert_bytes(&frames.concat(), &golden("write_chain_frames.bin"), "chain frames");
}

#[test]
fn preset_list_and_obj14_match_python() {
    let sum = summary();
    let entries = preset::parse_preset_list(&fixture("user_setlist.bin")).unwrap();
    let ours: Vec<Json> = entries.iter().map(|e| serde_json::json!([e.index, e.name, e.slot])).collect();
    assert_eq!(Json::Array(ours), sum["user_setlist"]);

    let sums = preset::parse_slot_checksums(&fixture("spec02_obj14.bin")).unwrap();
    for (k, v) in sum["obj14"].as_object().unwrap() {
        assert_eq!(sums.get(&k.parse::<i64>().unwrap()).copied().flatten(), v.as_i64(), "slot {k}");
    }
    assert_eq!(sums.len(), sum["obj14"].as_object().unwrap().len());
}

#[test]
fn catalog_matches_python() {
    let sum = summary();
    for (sym, short) in sum["short_names"].as_object().unwrap() {
        assert_eq!(catalog::short_name(sym), short.as_str().unwrap(), "{sym}");
    }
    assert_eq!(catalog::available_models().len() as u64, sum["available_models"].as_u64().unwrap());
}

// --- Ports of tests/test_l6helix.py ---

#[test]
fn extract_blob_from_obj22_message() {
    let blob = l6helix::extract_blob(&fixture("spec02_a.bin")).unwrap();
    assert_eq!(blob, fixture("spec02_obj22_blob.bin"));
    assert_eq!(blob.len(), 3823);
}

#[test]
fn extract_blob_rejects_status_error() {
    let msg = mp::pack(
        &map([(102, Value::from(1002)), (103, Value::from(255)), (104, map([(111, Value::from(-3))]))]),
        mp::PACK_PLAIN,
    );
    let err = l6helix::extract_blob(&msg).unwrap_err();
    assert!(err.to_string().contains("-3"), "{err}");
}

#[test]
fn split_container_offsets() {
    let blob = fixture("spec02_obj22_blob.bin");
    let (offsets, body) = l6helix::split_container(&blob).unwrap();
    assert_eq!(offsets.len(), 12);
    assert_eq!(offsets[0], 0x3D);
    assert!(mp::is_map(&mp::unpack(body).unwrap()));
}

#[test]
fn parse_blob_basspreset() {
    let p = l6helix::parse_blob(&l6helix::extract_blob(&fixture("spec02_a.bin")).unwrap()).unwrap();
    let ids: Vec<Option<i64>> = p.chain.iter().map(|b| b.as_ref().map(|b| b.model_id)).collect();
    assert_eq!(
        ids,
        vec![Some(224), Some(238), Some(366), Some(255), Some(119), Some(3), Some(60), Some(472), Some(371), None]
    );
    let en: Vec<bool> = p.chain.iter().flatten().map(|b| b.enabled).collect();
    assert_eq!(en, vec![true, false, false, false, false, true, true, false, false]);
    assert_eq!(p.chain[5].as_ref().unwrap().category, 17);
    assert_eq!(p.chain[7].as_ref().unwrap().category, 23);
    let drive: Vec<f64> = p.chain[2].as_ref().unwrap().params.iter().map(|v| mp::as_f64(v).unwrap()).collect();
    for (a, b) in drive.iter().zip([0.42, 0.66, 0.5, 0.5, 0.77]) {
        assert!((a - b).abs() < 1e-6);
    }
    assert_eq!(p.product, "P34");
    assert_eq!(p.firmware, "v2.00-5-g665e64e");
    assert_eq!(p.tempo, Some(120.0));
    let names: Vec<&str> = p.snapshots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["SNAPSHOT 1", "SNAPSHOT 2", "SNAPSHOT 3", "SNAPSHOT 4"]);
    assert_eq!(
        p.snapshots[0].enables,
        vec![true, true, false, false, false, false, true, true, false, false, true, true]
    );
    assert_eq!(p.input_params, vec![Value::Boolean(false), Value::F32(-48.0), Value::F32(0.5)]);
}

#[test]
fn blobs_equal_normalized() {
    let blob = fixture("spec02_obj22_blob.bin");
    let body = l6helix::blob_body(&blob).unwrap();
    let rebuilt = l6helix::build_blob(&body).unwrap();
    assert_ne!(rebuilt, blob);
    assert!(l6helix::blobs_equal_normalized(&blob, &rebuilt));
    let mut ed = PresetEditor::from_body(body);
    ed.set_param(1, 0, Value::F64(99.0)).unwrap();
    assert!(!l6helix::blobs_equal_normalized(&blob, &ed.to_blob().unwrap()));
}

#[test]
fn parse_blob_unknown_class_fails_loudly() {
    let body = map([(
        0,
        map([(21, Value::from(0)), (22, Value::Array(vec![map([(19, Value::from(99)), (20, Value::Nil)])]))]),
    )]);
    assert!(l6helix::parse_body(body).unwrap_err().to_string().contains("unknown class"));
}

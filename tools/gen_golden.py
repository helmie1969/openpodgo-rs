"""Generate golden files for the parity tests of openpodgo-rs.

Runs the Python reference implementation (openpodgo, imported from a local
checkout) over the offline fixtures in tests/fixtures/ and writes its outputs
to crates/openpodgo-core/tests/golden/. The Rust test-suite
(crates/openpodgo-core/tests/parity.rs) must reproduce these bytes exactly.
Usually run via tools/sync-from-python.sh; manually:

    PYTHONPATH=/path/to/openpodgo/src python3 tools/gen_golden.py
"""

from __future__ import annotations

import json
from pathlib import Path

from openpodgo import catalog, l6helix, packets, preset
from openpodgo.editor import PresetEditor

ROOT = Path(__file__).resolve().parent.parent
FIX = ROOT / "tests" / "fixtures"
OUT = ROOT / "crates" / "openpodgo-core" / "tests" / "golden"

BLOBS = ("spec02_a", "spec02_knob", "spec02_preset2", "eq_acoustic_sim_obj22")


def editor_for(name: str) -> PresetEditor:
    blob = l6helix.extract_blob((FIX / f"{name}.bin").read_bytes())
    return PresetEditor(l6helix.parse_blob(blob))


def pgp_json(ed: PresetEditor, name: str) -> str:
    data = ed.to_pgp(name)
    data["data"]["meta"]["modifieddate"] = 0  # time-dependent
    return json.dumps(data, indent=2, ensure_ascii=False)


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    summary: dict = {}
    for name in BLOBS:
        ed = editor_for(name)
        (OUT / f"{name}.rebuilt.bin").write_bytes(ed.to_blob())
        try:
            (OUT / f"{name}.pgp.json").write_text(pgp_json(ed, "Golden"), encoding="utf-8")
        except Exception as exc:  # noqa: BLE001 — record unsupported exports
            summary[f"{name}.pgp_error"] = type(exc).__name__

        # A scripted edit session covering the structural mutations.
        ed = editor_for(name)
        occupied = [i for i, b in enumerate(ed.preset.chain) if b is not None]
        first = occupied[0]
        ed.move_block(first, 9 if first != 9 else 0)
        ed.undo()
        ed.redo()
        params = ed.preset.chain[occupied[1]].params
        for idx, val in enumerate(params):
            if isinstance(val, bool):
                ed.set_param(occupied[1], idx, not val)
            elif isinstance(val, float):
                ed.set_param(occupied[1], idx, 0.25)
                break
        ed.set_bypass(occupied[2], False)
        ed.set_bypass_assign(occupied[2], "FS4")
        ed.set_fs_color_index(occupied[2], 3)
        ed.set_fs_label(occupied[2], "Golden FS")
        ed.clear_slot(occupied[-1])
        (OUT / f"{name}.edited.bin").write_bytes(ed.to_blob())
        summary[name] = {
            "block_index": {str(s): ed.block_index(s) for s in range(10) if ed.preset.chain[s] is not None},
            "bypass_assignments": {str(k): v for k, v in ed.bypass_assignments().items()},
            "chain": [b.model_id if b else None for b in ed.preset.chain],
        }

    # .pgp import → blob.
    for pgp in ("spec02_a", "spec02_preset2"):
        ed, warnings = PresetEditor.from_pgp(preset.load_pgp(FIX / f"{pgp}.pgp"))
        (OUT / f"{pgp}.from_pgp.bin").write_bytes(ed.to_blob())
        summary[f"{pgp}.from_pgp_warnings"] = warnings

    # Model swap (Effects slot → Delay) on the BassPreset.
    ed = editor_for("spec02_a")
    ed.swap_model(9, "HD2_DL4AnalogDelayStereo")
    (OUT / "spec02_a.swap.bin").write_bytes(ed.to_blob())
    ed = editor_for("spec02_a")
    ed.swap_model(9, "HD2_LooperOneSwitchMono")
    (OUT / "spec02_a.looper.bin").write_bytes(ed.to_blob())

    # Write packets.
    pkt = packets.build_vendor_write(
        {102: 1001, 100: 30, 101: {98: 3, 29: True, 26: 0, 28: 1, 119: 0.42}},
        seq=7, cursor=0x203F,
    )
    (OUT / "write_set_param.bin").write_bytes(pkt)
    blob = (FIX / "spec02_obj22_blob.bin").read_bytes()
    frames = packets.build_vendor_write_chunked({102: 1002, 100: 21, 101: {110: blob}}, seq=5, cursor=0x2100)
    (OUT / "write_chain_frames.bin").write_bytes(b"".join(frames))
    summary["chain_frame_lengths"] = [len(f) for f in frames]

    # Preset list from a User setlist stream + object-14 table.
    entries = preset.parse_preset_list((FIX / "user_setlist.bin").read_bytes())
    summary["user_setlist"] = [[e.index, e.name, e.slot] for e in entries]
    sums = preset.parse_slot_checksums((FIX / "spec02_obj14.bin").read_bytes())
    summary["obj14"] = {str(k): v for k, v in sums.items()}

    summary["short_names"] = {
        n: __import__("openpodgo.ui.names", fromlist=["short_name"]).short_name(n)
        for n in ("HD2_DM4TubeDrive", "HD2_AmpGCougar800", "HD2_Cab4x12MandarinEM", "HD2_DelaySimpleDelay",
                  "VIC_ReverbDynAmbience", "HD2_EQ_STATIC_ParametricStereo")
    } if _has_names() else {}
    summary["available_models"] = len([n for n in catalog.model_names() if _swappable(n)])

    (OUT / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"golden files written to {OUT}")


def _has_names() -> bool:
    try:  # ui/names.py has no Qt imports, but ui/__init__ might
        import openpodgo.ui.names  # noqa: F401
        return True
    except Exception:  # noqa: BLE001
        return False


def _swappable(name: str) -> bool:
    info = catalog.model_info(name)
    return (
        info is not None and info.wire_id is not None and info.param_order is not None
        and info.wire_category is not None and catalog.display_category(name) is not None
    )


if __name__ == "__main__":
    main()

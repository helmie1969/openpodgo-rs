# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Working agreements (maintainer preferences)

- **Always answer in German** (also summaries and explanations). Code, comments,
  commit messages and docs in the repo stay in English, except
  `docs/rust-port-status.md`, which is the German hand-off log.
- **"C&P"** = commit and push the current changes without asking back.
- Commit or push only on "C&P" or an explicit request.
- At the end of a session, update `docs/rust-port-status.md` (done / open /
  "not verified on hardware"). It is the hand-off between sessions; there is
  no other memory, especially in a sandbox.

## What is this

Rust port of **openpodgo** (https://github.com/agarat/openpodgo), the
open-source editor for the Line 6 POD Go (USB `0e41:4247`) on Linux, plus an
egui desktop app. The Python openpodgo is the **reference implementation**
until feature parity: protocol research, catalog data, fixtures and golden
files come from there. Read `docs/rust-port-status.md` first; "weiter mit dem
Rust-Port" means continuing with its "Offen" list.

## Sandbox / cloud sessions

The sandbox has **no pedal, no USB device, no MIDI and no display**.
The original Line 6 POD Go Edit resources are present locally in `res/`
(git-ignored via `/res/` in `.gitignore`) — they must **never** be committed,
pushed or uploaded to GitHub (no `git add -f`, no copies elsewhere in the repo).
Everything that can be checked there is offline:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

- Requirements: Rust ≥ 1.88 with clippy, `pkg-config` and the libusb headers
  (`libusb-1.0-0-dev`) — `rusb` does not build without them. If missing, install
  them (Debian/Ubuntu: `apt-get install pkg-config libusb-1.0-0-dev`).
- Only for `tools/sync-from-python.sh`: `rsync`, `python3` with `msgpack`, and
  the Python reference next to this repo
  (`git clone https://github.com/agarat/openpodgo ../openpodgo`).
- Do **not** try to run the GUI (`cargo run -p openpodgo-app`); there is no
  display. `cargo build -p openpodgo-app` is the check for the app crate.
- Keep UI logic thin: push testable logic into `openpodgo-core` (editor,
  protocol) or into small pure modules of the app crate (`zoom`, `artwork`,
  `i18n`) with unit tests.
- Anything touching the device protocol or app ↔ pedal behaviour can only be
  verified by the maintainer with the real pedal. Say so in the summary and
  list it under "Offen" in the status doc as a hardware test item.
- Commits from the sandbox go to a branch / PR; the maintainer reviews.

## Commands

```bash
cargo fmt --all                              # format (rustfmt.toml: width 120); CI checks --check
cargo test --workspace                       # offline: unit + parity + simulated pedal
cargo clippy --workspace --all-targets       # must stay warning-free (CI: -D warnings)
cargo build -p openpodgo-app                 # app crate (binary `openpodgo`)
cargo run -p openpodgo-app [-- preset.pgp]   # desktop app (local machine only)
PODGO_LOGLEVEL=debug cargo run -p openpodgo-app   # with protocol log
tools/sync-from-python.sh ../openpodgo       # re-copy data/assets/fixtures + regenerate golden files
cargo test -p openpodgo-core --test parity   # one test file
```

CI (`.github/workflows/ci.yml`) runs `cargo fmt --all --check`, clippy with
`-D warnings` and the tests with `--locked` on every push to `main` and on PRs.
Pure formatting commits go into `.git-blame-ignore-revs`; merge such PRs with a
merge commit (no squash/rebase) so the listed hashes stay valid.

## Repository layout

| Path | Content |
|------|---------|
| `crates/openpodgo-core/` | library, 1:1 port of the Python package |
| `crates/openpodgo-app/` | egui desktop app (binary `openpodgo`) |
| `crates/openpodgo-core/tests/` | `parity.rs` (golden files), `device_mock.rs` (simulated pedal) |
| `data/*.json` | model catalog, controls, icon map — **copied from openpodgo** |
| `assets/placeholder/` | neutral placeholder icons — **copied from openpodgo** |
| `tests/fixtures/` | sanitized captures from the real pedal — **copied from openpodgo** |
| `tools/gen_golden.py` | runs Python openpodgo over the fixtures → golden files |
| `packaging/` | `.desktop` entry and app icon (SVG; PNG embedded in the app) |
| `docs/rust-port-status.md` | status / hand-off log (German) |

Never edit the copied data here: change it in openpodgo, then run the sync
script. Never add POD Go Edit artwork (`res/`) or captures to the repo.

## Architecture

- `openpodgo-core` mirrors the Python layers, bottom to top:
  `usb_transport` (rusb + `Transport` trait for mocks; iface 0, ep `0x01`/`0x81`,
  strict request→response, stale-data drain) → `packets` (8-byte transport
  header + MessagePack body templates) → `session` (state only: `Session`,
  `WriteSession`, `EventSession`; the transport is passed per call) →
  `device::PodGo<T>` (high-level API). Orthogonal: `preset` (preset lists),
  `l6helix` (decodes the active preset's `l6-helix` container, object 22),
  `catalog` (embeds `data/*.json` via `include_str!`), `editor` (in-memory
  editing of the raw msgpack body, undo/redo, footswitches/controllers,
  `.pgp` import/export), `notifications` (event parsing), `midi` (`amidi -S`),
  `res` (locates the user's `res/`).
- `mp.rs` works on `rmpv::Value` (ordered maps, int keys) and re-implements the
  msgpack-python encoder options (`use_single_float`, `use_bin_type`). Byte
  parity with Python is enforced by `tests/parity.rs`. `serde_json` needs
  `float_roundtrip` (otherwise 1-ULP errors when parsing `.pgp`).
- `openpodgo-app`: `app.rs` (UI state, panels, dialogs), `worker.rs` (one device
  thread owns USB + MIDI, runs `Cmd`s sequentially, answers with `Msg`s and
  polls the event channel while idle — no locking needed), `assets.rs`
  (textures from `res/` or embedded placeholders), `theme.rs`, `i18n.rs`
  (UI texts from `crates/openpodgo-app/i18n/<lang>.json`). **All user-visible
  texts go through `tr("key")` / `trf("key", &[("name", &value)])`** with a
  string-literal key present in every language file (tests enforce keys and
  placeholders); log output stays English.
  Chain edits (move/bypass/clear/undo/redo) are sent as a debounced full blob
  dump (op 21, `request_chain_write`); the pedal's echo is dropped via
  `suppress_chain_echo`.
- `res/` source (`res::resolve`, setting `artwork_mode`): Auto = only `res/` in
  the executable's folder (no parents, no env var); Custom = exactly the
  configured folder (invalid → placeholders, no fallback); Off = placeholders
  only. `cargo run` builds into `target/…`, so in a dev checkout use Custom.

## Protocol essentials

Full docs live in openpodgo: `docs/protocol.md`, `docs/specs/` (spec 03 =
writing to the device). In a sandbox they are in `../openpodgo/docs/`.

- `set_param`: raw `block_index`; `param_idx` goes in key 28 of the body; uses
  the **write channel** cursor; `request()` filters by channel.
- Chain write (op 21) answers `{102, 103: 1, 104}`, while `set_param`/save echo
  `103: 0` (see `chain_write_ok`). `save_preset` retries.
- Only one process can hold the vendor interface (close POD Go Edit / the
  Python app).

## Intentional deviations from the Python original

- `.pgp` import first dumps the blob (op 21), then saves (Python only saved the
  old edit buffer) and asks before overwriting.
- Preset recall is verified (`openpodgo_core::recall`): MIDI first, then the
  vendor op `change_preset` over USB if MIDI is missing, fails or has no
  effect; after MIDI had no effect once, USB is tried first for the rest of
  the connection. If neither switches, the status line says so.
- Undo/redo are synced to the pedal (Python: UI only).

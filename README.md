# openpodgo-rs

Native Rust port of **[openpodgo](https://github.com/agarat/openpodgo)**, the
open-source editor for the **Line 6 POD Go on Linux**, with a desktop app
built with [egui](https://github.com/emilk/egui).

> **This project is based on [openpodgo](https://github.com/agarat/openpodgo).**
> The Python implementation there is the **reference** for this port: the
> protocol research, the model catalog, the test fixtures and the expected
> outputs (golden files) all come from openpodgo. Credit for the
> reverse-engineering of the POD Go USB protocol goes to the openpodgo
> contributors and the projects they build on (see [NOTICE](NOTICE)).
> Bugs that also affect the Python version should be reported
> [upstream](https://github.com/agarat/openpodgo/issues).

Status: **preview** — feature parity with openpodgo is the goal; see
[`docs/rust-port-status.md`](docs/rust-port-status.md) for what is done and
what is still open.

## What's in here

| Crate | Purpose |
|-------|---------|
| [`openpodgo-core`](crates/openpodgo-core) | Library: USB transport (rusb), vendor protocol packets, sessions, `PodGo` device API, preset/`l6-helix` decoding, catalog, in-memory editor (undo, footswitches, `.pgp` import/export), event channel, MIDI via `amidi` |
| [`openpodgo-app`](crates/openpodgo-app) | Desktop app (binary `openpodgo`): librarian, signal chain with drag & drop, inspector, live sync with the pedal |

The module layout mirrors the Python package of
[openpodgo](https://github.com/agarat/openpodgo) one to one
(`usb_transport` → `packets` → `session` → `device`, plus `l6helix`, `preset`,
`catalog`, `editor`). Its protocol documentation
([`docs/protocol.md`](https://github.com/agarat/openpodgo/blob/main/docs/protocol.md)
and the specs under
[`docs/specs/`](https://github.com/agarat/openpodgo/tree/main/docs/specs))
applies to this port as well.

## Build & run

Requirements: a Rust toolchain (1.88+), `pkg-config` and the libusb headers
(Debian/Ubuntu: `libusb-1.0-0-dev`, Arch: `libusb`). MIDI uses `amidi`
(`alsa-utils`).

```bash
cargo run -p openpodgo-app --release            # run from the checkout
cargo run -p openpodgo-app -- preset.pgp        # open a preset file
cargo test --workspace                          # offline tests (no pedal needed)

# install for the current user (binary in ~/.cargo/bin) + menu entry + icon
cargo install --path crates/openpodgo-app
cp packaging/openpodgo.desktop ~/.local/share/applications/
install -Dm644 packaging/openpodgo.svg ~/.local/share/icons/hicolor/scalable/apps/openpodgo.svg
```

### USB access without sudo

```bash
sudo cp 99-podgo.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Then replug the pedal. Only one program can hold the vendor interface, so close
POD Go Edit / the Python openpodgo app while using this one.

## Icons & artwork

openpodgo-rs ships **no** Line 6 / POD Go Edit artwork. Without it, the app
falls back to neutral placeholder icons (fully usable). For the real model
thumbnails and category icons, supply the `res/` folder of an existing
**POD Go Edit** installation (same as for
[openpodgo](https://github.com/agarat/openpodgo#icons--artwork)).

*File → Settings → Line 6 artwork* offers three choices:

- **Automatic** (default) – looks for `res/` in this order:
  1. `$OPENPODGO_RES`
  2. a `res/` next to the program (or in a parent directory)
  3. the current directory (or a parent)
  4. `~/.local/share/openpodgo/res`
- **Custom folder** – exactly the chosen folder (it must contain
  `icons/models/`; an invalid folder shows an error and uses the placeholders,
  it does not fall back to the automatic search)
- **No Line 6 artwork** – neutral placeholders and the default font, even if a
  `res/` folder exists

```bash
mkdir -p ~/.local/share/openpodgo && cp -r "<POD Go Edit>/res" ~/.local/share/openpodgo/res
```

`res/` is git-ignored and is **never** redistributed by this project.

## Parity with the Python reference

The offline test-suite checks **byte-for-byte parity** with
[openpodgo](https://github.com/agarat/openpodgo): the golden files in
`crates/openpodgo-core/tests/golden/` are produced by the Python
implementation, and `tests/parity.rs` must reproduce them exactly.

Data shared with openpodgo is copied into this repository so that it builds on
its own:

| Here | From openpodgo |
|------|----------------|
| `data/*.json` (model catalog, controls, icon map) | `src/openpodgo/data/` |
| `assets/placeholder/` | `src/openpodgo/ui/placeholder_assets/` |
| `tests/fixtures/` | `tests/fixtures/` |

After changes in openpodgo, update everything from a local checkout:

```bash
tools/sync-from-python.sh ../openpodgo   # copies data + regenerates golden files
cargo test --workspace
```

## License

MIT, like openpodgo — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
This is an independent, unofficial tool, not affiliated with Line 6 /
Yamaha Guitar Group.

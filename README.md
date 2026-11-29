# openpodgo-rs

Native Rust port of **[openpodgo](https://github.com/agarat/openpodgo)**, the
open-source editor for the **Line 6 POD Go on Linux**, with a desktop app
built with [egui](https://github.com/emilk/egui).

![openpodgo-rs editing the amp block of a user preset: preset list, signal chain and parameter sliders](docs/screenshots/user.png)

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

## Screenshots

![Factory preset with the parametric EQ block selected](docs/screenshots/factory.png)

*Factory preset: signal chain with footswitch assignments, EQ block selected.*

![Model browser for an empty slot, distortion category](docs/screenshots/library.png)

*Model browser: pick a model for an empty slot, filtered by category.*

![Settings dialog with zoom and the Line 6 artwork options](docs/screenshots/settings.png)

*Settings: GUI zoom and the source of the Line 6 artwork.*

The screenshots show the neutral placeholder icons that ship with this
project. With the `res/` folder of your own POD Go Edit installation, the
original artwork is used instead (see [Icons & artwork](#icons--artwork)).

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

## Languages

The app speaks English and German. Choose the language in *File → Settings →
Language*: **System** (default) follows `LC_ALL` / `LC_MESSAGES` / `LANG`
(German if it starts with `de`, otherwise English), or pick English or
Deutsch directly. The change applies immediately.

The texts live in one JSON file per language under
[`crates/openpodgo-app/i18n/`](crates/openpodgo-app/i18n) (flat keys, named
placeholders like `{name}`). To add a language, copy `en.json` to
`<code>.json`, translate the values, and add a variant to `Lang` plus an
entry to `LANGUAGES` in
[`crates/openpodgo-app/src/i18n.rs`](crates/openpodgo-app/src/i18n.rs).
`cargo test` checks that every language has exactly the keys and placeholders
of `en.json`. Model and parameter names, block abbreviations and pedal terms
(Preset, Snapshot, Factory/User, FS) stay as on the device.

## Icons & artwork

openpodgo-rs ships **no** Line 6 / POD Go Edit artwork. Without it, the app
falls back to neutral placeholder icons (fully usable). For the real model
thumbnails and category icons, supply the `res/` folder of an existing
**POD Go Edit** installation (same as for
[openpodgo](https://github.com/agarat/openpodgo#icons--artwork)).

*File → Settings → Line 6 artwork* offers three choices:

- **Automatic** (default) – uses `res/` in the same folder as the
  `openpodgo` executable (release layout); no other place is searched
- **Custom folder** – a `res/` anywhere else, connected by its path (it must
  contain `icons/models/`; an invalid folder shows an error and uses the
  placeholders, it does not fall back to *Automatic*)
- **No Line 6 artwork** – neutral placeholders and the default font, even if a
  `res/` folder exists

```text
openpodgo/
├── openpodgo        # executable
└── res/             # copied from your POD Go Edit installation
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

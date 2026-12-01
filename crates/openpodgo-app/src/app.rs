//! Main window: librarian, toolbar, signal flow and inspector.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, TextureHandle, pos2, vec2,
};
use openpodgo_core::catalog::{self, EqKind, ParamControl, ParamSpec};
use openpodgo_core::editor::{BYPASS_TARGETS, FS_COLOR_NAMES};
use openpodgo_core::mp::{self, Value};
use openpodgo_core::{ActiveState, DeviceEvent, DeviceInfo, Io, Preset, PresetEditor, PresetEntry, preset, res};
use serde::{Deserialize, Serialize};

use crate::artwork::{self, ArtworkMode};
use crate::assets::{self, Assets, BYPASS_TINT};
use crate::i18n::{self, Lang, tr, trf};
use crate::theme;
use crate::worker::{Cmd, Msg, Op, Worker};
use crate::zoom;

const SETTINGS_KEY: &str = "openpodgo.settings";

// Signal flow geometry (like the Python BlockWidget).
const LABEL_H: f32 = 16.0;
const ICON_W: f32 = 56.0;
const ICON_H: f32 = 56.0;
const CARET_H: f32 = 12.0;
const ENDPOINT_W: f32 = 44.0;

/// Debounce for structural writes (op 21) and pedal-originated re-reads.
const CHAIN_WRITE_DELAY: Duration = Duration::from_millis(250);
const REREAD_DELAY: Duration = Duration::from_millis(500);

/// What to do with the editor when live sync is switched back on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeAction {
    /// Re-read the active preset: it may have changed on the pedal meanwhile.
    Reread,
    /// Keep the unsaved edits in the app; pedal changes made meanwhile are not taken over.
    KeepEdits,
}

/// Fires once, [`REREAD_DELAY`] after the last trigger.
#[derive(Clone, Copy, Debug, Default)]
struct Debounce {
    due: Option<Instant>,
}

impl Debounce {
    fn trigger(&mut self, now: Instant) {
        self.due = Some(now + REREAD_DELAY);
    }

    /// True exactly once when the delay has passed.
    fn fire(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|d| now >= d) {
            self.due = None;
            return true;
        }
        false
    }

    fn due(&self) -> Option<Instant> {
        self.due
    }

    fn cancel(&mut self) {
        self.due = None;
    }
}

fn resume_action(modified: bool, has_editor: bool) -> ResumeAction {
    if modified && has_editor { ResumeAction::KeepEdits } else { ResumeAction::Reread }
}

/// Deferred UI action, applied after painting (avoids borrowing self twice).
type Action = Box<dyn FnOnce(&mut PodGoApp)>;

/// Persisted user settings.
///
/// `#[serde(default)]`: settings stored by an older version (missing fields)
/// still load; only the missing fields take their default.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Custom POD Go Edit `res/` folder; kept while another mode is active.
    pub res_dir: Option<PathBuf>,
    /// Line 6 artwork source; `None` = stored by an older version, see
    /// [`artwork::effective_mode`].
    pub artwork_mode: Option<ArtworkMode>,
    pub live_sync: bool,
    /// GUI zoom factor (1.0 = system scaling), see [`zoom`].
    pub zoom: f32,
    /// UI language; `None` = follow the system locale, see [`i18n::effective`].
    pub language: Option<Lang>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { res_dir: None, artwork_mode: None, live_sync: true, zoom: zoom::DEFAULT, language: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sel {
    None,
    Slot(usize),
    Io(Io),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Params,
    Models,
}

/// Actions that discard in-memory edits and need confirmation.
#[derive(Clone, Debug)]
enum Pending {
    Recall(usize),
    Import(PathBuf),
    Reread,
}

pub struct PodGoApp {
    worker: Worker,
    assets: Assets,
    /// How the Line 6 artwork source resolved (shown in the settings).
    res_status: res::ResStatus,
    settings: Settings,

    info: Option<DeviceInfo>,
    midi: Option<String>,
    live_sync: bool,
    busy: bool,
    connecting: bool,
    status: String,

    setlists: Vec<String>,
    setlist: usize,
    presets: Vec<PresetEntry>,
    loaded: Option<usize>,

    editor: Option<PresetEditor>,
    preset_name: String,
    modified: bool,
    selected: Sel,
    mode: Mode,

    pick_cat: Option<String>,
    pick_sub: Option<String>,
    pick_filter: String,

    drag_from: Option<usize>,

    suppress_chain_echo: u32,
    chain_write_due: Option<Instant>,
    reread_due: Option<Instant>,
    reread_to_slot: Option<usize>,
    /// Re-read after snapshot/preset events from the pedal; it often sends them
    /// in pairs, and each read can swallow event frames (#17).
    reread_active: Debounce,

    confirm: Option<Pending>,
    show_settings: bool,
    /// Zoom slider value (percent) while it is being dragged; applied on release.
    zoom_edit: Option<f32>,
    show_about: bool,
    show_footswitches: bool,
    /// Rename of a whole footswitch: `(target, text)`.
    rename_target: Option<(String, String)>,
    rename_fs: Option<(usize, String)>,
    save_as_name: Option<String>,
    /// Imported preset waiting for confirmation to overwrite a pedal slot:
    /// `(blob, setlist, slot, name)`.
    import_write: Option<(Vec<u8>, i64, i64, String)>,
}

impl PodGoApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, SETTINGS_KEY)).unwrap_or_default();
        i18n::set_lang(i18n::effective(settings.language));
        let res_status = resolve_artwork(&settings);
        log::info!("Line 6 artwork: {}", artwork::status_line_in(Lang::En, &res_status).1);
        let assets = Assets::new(res_status.dir().map(Path::to_path_buf));
        theme::apply(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(zoom::sanitize(settings.zoom));
        install_fonts(&cc.egui_ctx, &assets);
        let worker = Worker::spawn(cc.egui_ctx.clone());
        worker.send(Cmd::SetLiveSync(settings.live_sync));
        worker.send(Cmd::Connect);
        let mut app = Self {
            worker,
            assets,
            res_status,
            live_sync: settings.live_sync,
            settings,
            info: None,
            midi: None,
            busy: false,
            connecting: true,
            status: tr("status.connecting").into(),
            setlists: vec!["Factory".into(), "User".into()],
            setlist: 0,
            presets: Vec::new(),
            loaded: None,
            editor: None,
            preset_name: String::new(),
            modified: false,
            selected: Sel::None,
            mode: Mode::Params,
            pick_cat: None,
            pick_sub: None,
            pick_filter: String::new(),
            drag_from: None,
            suppress_chain_echo: 0,
            chain_write_due: None,
            reread_due: None,
            reread_to_slot: None,
            reread_active: Debounce::default(),
            confirm: None,
            show_settings: false,
            zoom_edit: None,
            show_about: false,
            show_footswitches: false,
            rename_target: None,
            rename_fs: None,
            save_as_name: None,
            import_write: None,
        };
        if let Some(path) = initial_file {
            app.import_pgp(path);
        }
        app
    }

    fn connected(&self) -> bool {
        self.info.is_some()
    }

    fn set_status(&mut self, tail: impl Into<String>) {
        self.status = tail.into();
    }

    // --- worker messages -----------------------------------------------------

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.worker.rx.try_recv() {
            self.on_msg(msg);
        }
    }

    fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Busy(b) => self.busy = b,
            Msg::Status(s) => self.status = s,
            Msg::Connected { info, setlists, current, presets, state, preset, midi, live_sync } => {
                self.connecting = false;
                self.info = Some(info);
                self.midi = midi;
                self.setlists = setlists;
                self.setlist = current as usize;
                let n = presets.len();
                self.presets = presets;
                self.loaded = (state.setlist as usize == self.setlist).then_some(state.slot as usize);
                if self.modified && self.editor.is_some() {
                    // Keep in-memory edits (e.g. a .pgp opened at startup).
                    log::info!("connected: keeping the edited preset in the editor");
                } else {
                    self.show_preset(state, *preset, false);
                }
                let msg = if live_sync {
                    trf("status.presets", &[("n", &n)])
                } else {
                    trf("status.presets_no_live", &[("n", &n)])
                };
                self.set_status(msg);
            }
            Msg::Failed(e) => {
                if self.connecting || !self.connected() {
                    self.connecting = false;
                    self.info = None;
                    self.set_status(trf("status.not_connected", &[("error", &e)]));
                } else {
                    self.set_status(trf("status.error", &[("error", &e)]));
                }
            }
            Msg::Disconnected => {
                self.info = None;
                self.set_status(tr("status.disconnected"));
            }
            Msg::Presets { setlist, presets } => {
                if setlist as usize == self.setlist {
                    let n = presets.len();
                    self.presets = presets;
                    self.set_status(trf("status.presets", &[("n", &n)]));
                }
            }
            Msg::Active { state, preset, keep_selection } => {
                if state.setlist as usize == self.setlist {
                    self.loaded = Some(state.slot as usize);
                }
                self.show_preset(state, *preset, keep_selection);
            }
            Msg::OpDone { op, ok } => self.on_op_done(op, ok),
            Msg::Event(ev) => self.on_device_event(ev),
            Msg::LiveSync { active, error } => self.on_live_sync_resumed(active, error),
        }
    }

    fn on_op_done(&mut self, op: Op, ok: bool) {
        match (op, ok) {
            (Op::Chain, true) => {
                // The pedal echoes chain_changed for our own write: drop it.
                self.suppress_chain_echo += 1;
                self.set_status(tr("status.change_applied"));
            }
            (Op::Chain, false) => self.set_status(tr("status.change_failed")),
            (Op::Save, true) => {
                self.modified = false;
                let msg = trf("status.saved", &[("name", &self.preset_name), ("slot", &self.slot_text_loaded())]);
                self.set_status(msg);
                self.reload_presets(false);
            }
            (Op::Save, false) => self.set_status(tr("status.save_failed")),
            (Op::Import, true) => {
                self.suppress_chain_echo += 1;
                self.set_status(tr("status.imported_pedal"));
                self.reload_presets(false);
            }
            (Op::Import, false) => self.set_status(tr("status.import_failed")),
            (Op::Param | Op::Model, false) => self.set_status(tr("status.not_acknowledged")),
            (Op::Snapshot, false) => self.set_status(tr("status.snapshot_failed")),
            _ => {}
        }
    }

    fn show_preset(&mut self, state: ActiveState, preset: Preset, keep_selection: bool) {
        let ed = PresetEditor::new(preset);
        let slots = ed.slot_count();
        self.editor = Some(ed);
        self.preset_name = state.name.clone();
        self.chain_write_due = None;
        if keep_selection {
            if let Some(to) = self.reread_to_slot.take() {
                self.selected = Sel::Slot(to);
            }
            self.modified = true;
        } else {
            self.modified = false;
            self.selected = match self.selected {
                Sel::Slot(s) if s < slots => Sel::Slot(s),
                Sel::Io(io) => Sel::Io(io),
                _ => self.first_occupied().map(Sel::Slot).unwrap_or(Sel::None),
            };
            self.mode = Mode::Params;
        }
        self.reread_to_slot = None;
        self.set_status(trf(
            "status.preset_loaded",
            &[("name", &state.name), ("slot", &slot_text(state.slot as usize))],
        ));
    }

    fn first_occupied(&self) -> Option<usize> {
        self.editor.as_ref()?.chain().ok()?.iter().position(Option::is_some)
    }

    // --- live sync -----------------------------------------------------------

    /// Live sync was switched back on and the worker re-opened the event channel.
    fn on_live_sync_resumed(&mut self, active: bool, error: Option<String>) {
        if !active {
            let e = error.unwrap_or_default();
            self.set_status(trf("status.live_sync_failed", &[("error", &e)]));
            return;
        }
        match resume_action(self.modified, self.editor.is_some()) {
            ResumeAction::Reread => {
                self.set_status(tr("status.live_sync_resumed"));
                self.worker.send(Cmd::ReadActive { keep_selection: true });
            }
            ResumeAction::KeepEdits => self.set_status(tr("status.live_sync_resumed_kept")),
        }
    }

    fn on_device_event(&mut self, ev: DeviceEvent) {
        match ev {
            DeviceEvent::SetParam { block: Some(b), param: Some(p), value: Some(v) } => {
                let Some(ed) = self.editor.as_mut() else { return };
                let Some(slot) = ed.slot_from_block_index(b) else { return };
                let n =
                    ed.chain().ok().and_then(|c| c.get(slot).cloned().flatten()).map(|b| b.params.len()).unwrap_or(0);
                if (p as usize) < n && ed.set_param(slot, p as usize, Value::F64(v)).is_ok() {
                    self.modified = true;
                }
            }
            DeviceEvent::BypassState { block: Some(b), enabled } => {
                let Some(ed) = self.editor.as_mut() else { return };
                let Some(slot) = ed.slot_from_block_index(b) else { return };
                let cur = ed.chain().ok().and_then(|c| c.get(slot).cloned().flatten()).map(|b| b.enabled);
                if cur.is_some_and(|c| c != enabled) && ed.set_bypass(slot, enabled).is_ok() {
                    self.modified = true;
                }
            }
            DeviceEvent::Snapshot { .. } | DeviceEvent::PresetLoaded { .. } => {
                self.reread_active.trigger(Instant::now());
            }
            DeviceEvent::ChainChanged { to_slot, .. } => {
                if self.suppress_chain_echo > 0 {
                    self.suppress_chain_echo -= 1;
                } else {
                    if let Some(t) = to_slot {
                        self.reread_to_slot = Some(t as usize);
                    }
                    self.reread_due = Some(Instant::now() + REREAD_DELAY);
                }
            }
            DeviceEvent::AssignmentChanged { .. } => {
                if self.suppress_chain_echo == 0 {
                    self.reread_due = Some(Instant::now() + REREAD_DELAY);
                }
            }
            DeviceEvent::Tempo { value: Some(v), .. } => {
                if let Some(ed) = self.editor.as_mut()
                    && let Some(g) = mp::get_mut(&mut ed.body, openpodgo_core::l6helix::BODY_GLOBAL)
                {
                    mp::set(g, openpodgo_core::l6helix::GLOBAL_TEMPO, Value::F64(v));
                }
            }
            DeviceEvent::PresetSaved { .. } | DeviceEvent::PresetName { .. } => self.reload_presets(false),
            _ => {}
        }
    }

    fn tick_timers(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if let Some(due) = self.chain_write_due {
            if now >= due {
                self.chain_write_due = None;
                self.flush_chain_write();
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(due) = self.reread_due {
            if now >= due {
                self.reread_due = None;
                self.worker.send(Cmd::ReadActive { keep_selection: true });
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if self.reread_active.fire(now) {
            self.worker.send(Cmd::ReadActive { keep_selection: false });
        } else if let Some(due) = self.reread_active.due() {
            ctx.request_repaint_after(due - now);
        }
    }

    // --- actions ------------------------------------------------------------

    fn request_chain_write(&mut self) {
        if self.connected() {
            self.chain_write_due = Some(Instant::now() + CHAIN_WRITE_DELAY);
        }
    }

    fn flush_chain_write(&mut self) {
        let Some(ed) = &self.editor else { return };
        let Ok(blob) = ed.to_blob() else { return };
        let block = match self.selected {
            Sel::Slot(s) => ed.block_index(s).ok(),
            _ => None,
        };
        self.worker.send(Cmd::WriteChain { blob, block });
    }

    fn write_param(&mut self, slot: usize, idx: usize) {
        if !self.connected() {
            return;
        }
        let Some(ed) = &self.editor else { return };
        let Ok(block) = ed.block_index(slot) else { return };
        let Some(v) = ed
            .chain()
            .ok()
            .and_then(|c| c.get(slot).cloned().flatten())
            .and_then(|b| b.params.get(idx).and_then(mp::as_f64))
        else {
            return;
        };
        self.worker.send(Cmd::SetParam { block, param: idx, value: v });
    }

    fn write_io_param(&mut self, io: Io, idx: usize) {
        if !self.connected() {
            return;
        }
        let Some(ed) = &self.editor else { return };
        let (Ok(block), Ok(vals)) = (ed.io_block_index(io), ed.io_values(io)) else { return };
        if let Some(v) = vals.get(idx).and_then(mp::as_f64) {
            self.worker.send(Cmd::SetParam { block, param: idx, value: v });
        }
    }

    fn toggle_bypass(&mut self, slot: usize) {
        let Some(ed) = self.editor.as_mut() else { return };
        let Some(blk) = ed.chain().ok().and_then(|c| c.get(slot).cloned().flatten()) else { return };
        let new_state = !blk.enabled;
        if ed.set_bypass(slot, new_state).is_err() {
            return;
        }
        self.selected = Sel::Slot(slot);
        self.modified = true;
        // MIDI reaches only blocks assigned to a footswitch; the full blob
        // dump (op 21) syncs every case.
        if let Some(label) = ed.bypass_assignments().get(&(slot as i64))
            && let Some(n) = label.strip_prefix("FS").and_then(|n| n.parse::<u8>().ok())
        {
            self.worker.send(Cmd::Footswitch { fs: n, on: new_state });
        }
        self.request_chain_write();
    }

    fn apply_model(&mut self, slot: usize, model: &str) {
        let Some(ed) = self.editor.as_mut() else { return };
        if let Err(e) = ed.swap_model(slot, model) {
            self.set_status(trf("status.cannot_load_model", &[("model", &model), ("error", &e)]));
            return;
        }
        self.selected = Sel::Slot(slot);
        self.mode = Mode::Params;
        self.modified = true;
        if self.connected() {
            let ed = self.editor.as_ref().unwrap();
            let wire = ed.chain().ok().and_then(|c| c.get(slot).cloned().flatten()).map(|b| b.model_id);
            if let (Ok(block), Some(wire_id)) = (ed.block_index(slot), wire) {
                self.worker.send(Cmd::SetModel { block, wire_id });
            }
        }
    }

    fn move_block(&mut self, from: usize, to: usize) {
        let Some(ed) = self.editor.as_mut() else { return };
        match ed.move_block(from, to) {
            Ok(()) if from != to => {
                self.selected = Sel::Slot(to);
                self.modified = true;
                self.request_chain_write();
            }
            Ok(()) => {}
            Err(e) => self.set_status(trf("status.move_failed", &[("error", &e)])),
        }
    }

    fn clear_slot(&mut self, slot: usize) {
        let Some(ed) = self.editor.as_mut() else { return };
        if ed.clear_slot(slot).is_ok() {
            self.modified = true;
            self.mode = Mode::Models;
            self.request_chain_write();
        }
    }

    // Undo/redo restore the whole body, so the pedal is synced with a full
    // blob dump (op 21) — the same debounced write as move/bypass/clear. The
    // Python original only changed the UI here and left the pedal diverged.
    // Rapid Ctrl+Z presses re-arm the timer, so only the final state is sent.
    fn undo(&mut self) {
        if self.editor.as_mut().is_some_and(PresetEditor::undo) {
            self.modified = true;
            self.request_chain_write();
        }
    }

    fn redo(&mut self) {
        if self.editor.as_mut().is_some_and(PresetEditor::redo) {
            self.modified = true;
            self.request_chain_write();
        }
    }

    fn reload_presets(&mut self, sync_pedal: bool) {
        if self.connected() {
            self.worker.send(Cmd::ListPresets { setlist: self.setlist as u8, sync_pedal });
        }
    }

    fn activate(&mut self, slot: usize, confirmed: bool) {
        if !self.connected() {
            return;
        }
        if self.modified && !confirmed {
            self.confirm = Some(Pending::Recall(slot));
            return;
        }
        self.reread_due = None;
        self.reread_to_slot = None;
        self.reread_active.cancel();
        self.worker.send(Cmd::Recall { setlist: self.setlist as u8, slot: slot as u8 });
    }

    fn reread(&mut self, confirmed: bool) {
        if self.modified && !confirmed {
            self.confirm = Some(Pending::Reread);
            return;
        }
        self.worker.send(Cmd::ReadActive { keep_selection: false });
    }

    fn save_to_pedal(&mut self, name: Option<String>) {
        let Some(slot) = self.loaded else {
            self.set_status(tr("status.nothing_to_save"));
            return;
        };
        if let Some(n) = name {
            self.preset_name = n;
        }
        self.worker.send(Cmd::Save { setlist: self.setlist as i64, slot: slot as i64, name: self.preset_name.clone() });
    }

    fn slot_text_loaded(&self) -> String {
        self.loaded.map(slot_text).unwrap_or_else(|| "--".into())
    }

    fn export_pgp(&mut self) {
        let Some(ed) = &self.editor else { return };
        let default = format!("{}.pgp", if self.preset_name.is_empty() { "preset" } else { &self.preset_name });
        let Some(path) =
            rfd::FileDialog::new().add_filter("POD Go Preset", &["pgp"]).set_file_name(default).save_file()
        else {
            return;
        };
        match ed.to_pgp(&self.preset_name).and_then(|doc| preset::save_pgp(&doc, &path)) {
            Ok(()) => self.set_status(trf("status.exported", &[("path", &path.display())])),
            Err(e) => self.set_status(trf("status.export_failed", &[("error", &e)])),
        }
    }

    fn import_pgp_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new().add_filter("POD Go Preset", &["pgp"]).pick_file() {
            if self.modified {
                self.confirm = Some(Pending::Import(path));
            } else {
                self.import_pgp(path);
            }
        }
    }

    fn import_pgp(&mut self, path: PathBuf) {
        let pgp = match preset::load_pgp(&path) {
            Ok(p) => p,
            Err(e) => {
                self.set_status(trf("status.import_parse_failed", &[("error", &e)]));
                return;
            }
        };
        let (ed, warnings) = PresetEditor::from_pgp(&pgp);
        let name = pgp["data"]["meta"]["name"].as_str().unwrap_or("Imported").to_string();
        let blob = ed.to_blob();
        self.editor = Some(ed);
        self.preset_name = name.clone();
        self.modified = true;
        self.selected = self.first_occupied().map(Sel::Slot).unwrap_or(Sel::None);
        self.mode = Mode::Params;
        if !warnings.is_empty() {
            self.set_status(trf("status.unknown_models", &[("models", &warnings.join(", "))]));
        } else {
            self.set_status(trf("status.imported_memory", &[("name", &name)]));
        }
        if let (true, Some(slot), Ok(blob)) = (self.connected(), self.loaded, blob) {
            self.import_write = Some((blob, self.setlist as i64, slot as i64, name));
        }
    }

    fn reload_assets(&mut self, ctx: &egui::Context) {
        self.res_status = resolve_artwork(&self.settings);
        log::info!("Line 6 artwork: {}", artwork::status_line_in(Lang::En, &self.res_status).1);
        self.assets = Assets::new(self.res_status.dir().map(Path::to_path_buf));
        install_fonts(ctx, &self.assets);
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (undo, redo, save, export, import, bypass) = ctx.input_mut(|i| {
            let redo = i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::Z)
                || i.consume_key(egui::Modifiers::COMMAND, Key::Y);
            (
                i.consume_key(egui::Modifiers::COMMAND, Key::Z),
                redo,
                i.consume_key(egui::Modifiers::COMMAND, Key::S),
                i.consume_key(egui::Modifiers::COMMAND, Key::E),
                i.consume_key(egui::Modifiers::COMMAND, Key::O),
                i.consume_key(egui::Modifiers::NONE, Key::B),
            )
        });
        if redo {
            self.redo();
        } else if undo {
            self.undo();
        }
        if save && self.connected() {
            self.save_to_pedal(None);
        }
        if export {
            self.export_pgp();
        }
        if import {
            self.import_pgp_dialog();
        }
        if bypass && let Sel::Slot(s) = self.selected {
            self.toggle_bypass(s);
        }
    }
}

/// Resolve the configured artwork source.
fn resolve_artwork(settings: &Settings) -> res::ResStatus {
    res::resolve(artwork::choice(settings.artwork_mode, settings.res_dir.as_deref()))
}

fn slot_text(position: usize) -> String {
    format!("{:02}{}", position / 4 + 1, ['A', 'B', 'C', 'D'][position % 4])
}

/// Register Roboto from res/fonts (the official app's font) when present.
fn install_fonts(ctx: &egui::Context, assets: &Assets) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file) in [("roboto", "Roboto-Regular.ttf"), ("roboto-medium", "Roboto-Medium.ttf")] {
        if let Some(bytes) = assets.font_file(file) {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        }
    }
    if fonts.font_data.contains_key("roboto") {
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "roboto".into());
    }
    if fonts.font_data.contains_key("roboto-medium") {
        fonts.families.insert(egui::FontFamily::Name("medium".into()), vec!["roboto-medium".into(), "roboto".into()]);
    } else {
        let prop = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
        fonts.families.insert(egui::FontFamily::Name("medium".into()), prop);
    }
    ctx.set_fonts(fonts);
}

fn medium(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("medium".into()))
}

/// Draw a texture fitted (aspect-preserving) into `rect`.
fn paint_fitted(painter: &egui::Painter, tex: &TextureHandle, rect: Rect, tint: Color32) {
    let size = tex.size_vec2();
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    let r = Rect::from_center_size(rect.center(), size * scale);
    painter.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
}

// --- UI ----------------------------------------------------------------------

impl eframe::App for PodGoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_messages();
        self.tick_timers(&ctx);
        self.shortcuts(&ctx);
        self.sync_zoom(&ctx);

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("librarian")
            .resizable(true)
            .default_size(250.0)
            .size_range(190.0..=420.0)
            .show(ui, |ui| self.librarian(ui));
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));

        self.dialogs(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
    }
}

impl PodGoApp {
    /// Keep the zoom inside `zoom::MIN..=MAX` and mirror it into the settings,
    /// so that egui's built-in Ctrl +/−/0 zoom is limited and persisted too.
    fn sync_zoom(&mut self, ctx: &egui::Context) {
        let current = ctx.zoom_factor();
        let wanted = zoom::sanitize(current);
        if wanted != current {
            ctx.set_zoom_factor(wanted);
        }
        self.settings.zoom = wanted;
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button(tr("menu.file"), |ui| {
                if ui.button(tr("menu.import")).clicked() {
                    self.import_pgp_dialog();
                }
                if ui.add_enabled(self.editor.is_some(), egui::Button::new(tr("menu.export"))).clicked() {
                    self.export_pgp();
                }
                ui.separator();
                if ui.button(tr("menu.settings")).clicked() {
                    self.show_settings = true;
                }
                ui.separator();
                if ui.button(tr("menu.quit")).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(tr("menu.device"), |ui| {
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(if self.connected() { tr("menu.reconnect") } else { tr("menu.connect") }),
                    )
                    .clicked()
                {
                    self.connecting = true;
                    self.worker.send(Cmd::Connect);
                }
                if ui.add_enabled(self.connected(), egui::Button::new(tr("menu.disconnect"))).clicked() {
                    self.worker.send(Cmd::Disconnect);
                }
                ui.separator();
                if ui.add_enabled(self.connected(), egui::Button::new(tr("menu.save_to_pedal"))).clicked() {
                    self.save_to_pedal(None);
                }
                if ui
                    .add_enabled(self.connected() && self.loaded.is_some(), egui::Button::new(tr("menu.save_as")))
                    .clicked()
                {
                    self.save_as_name = Some(self.preset_name.clone());
                }
                if ui.add_enabled(self.connected(), egui::Button::new(tr("menu.reread"))).clicked() {
                    self.reread(false);
                }
                ui.separator();
                if ui.checkbox(&mut self.live_sync, tr("menu.live_sync")).changed() {
                    self.settings.live_sync = self.live_sync;
                    self.worker.send(Cmd::SetLiveSync(self.live_sync));
                }
            });
            ui.menu_button(tr("menu.help"), |ui| {
                if ui.button(tr("menu.about")).clicked() {
                    self.show_about = true;
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.busy {
                ui.spinner();
            }
            let dev = self.info.as_ref().map(|i| i.to_string()).unwrap_or_else(|| tr("statusbar.offline").into());
            let midi = self
                .midi
                .as_ref()
                .map(|p| trf("statusbar.midi", &[("port", p)]))
                .unwrap_or_else(|| tr("statusbar.no_midi").into());
            ui.label(RichText::new(format!("{dev}  ·  {}  ·  {midi}", self.status)).color(theme::LABEL).size(12.0));
        });
    }

    fn librarian(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let ctx = ui.ctx().clone();
        match self.assets.logo(&ctx) {
            Some(tex) => {
                // Fit the logo into the panel; the source size differs a lot
                // (official 870×150 or 98×21, placeholder 360×96).
                let size = assets::fit_size(tex.size_vec2(), vec2(180.0, 34.0));
                ui.add(egui::Image::new((tex.id(), size)));
            }
            None => {
                ui.label(RichText::new("openpodgo").font(medium(26.0)).color(Color32::WHITE));
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for i in 0..self.setlists.len() {
                let name = self.setlists[i].clone();
                if ui.selectable_label(self.setlist == i, name).clicked() && self.setlist != i {
                    self.setlist = i;
                    self.presets.clear();
                    self.loaded = None;
                    self.reload_presets(true);
                }
            }
        });
        ui.separator();
        if !self.connected() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(if self.connecting { tr("panel.connecting") } else { tr("panel.not_connected") })
                    .color(theme::LABEL),
            );
            if !self.connecting && ui.button(tr("menu.connect")).clicked() {
                self.connecting = true;
                self.worker.send(Cmd::Connect);
            }
        }
        let bottom = 34.0;
        egui::ScrollArea::vertical().max_height(ui.available_height() - bottom).auto_shrink([false, false]).show(
            ui,
            |ui| {
                let mut clicked = None;
                for p in &self.presets {
                    let loaded = self.loaded == Some(p.slot);
                    let text = format!("{}{}  {}", if loaded { "▸ " } else { "" }, slot_text(p.slot), p.name);
                    let rt = if loaded { RichText::new(text).color(theme::LOADED_AMBER) } else { RichText::new(text) };
                    let resp = ui.selectable_label(loaded, rt);
                    if loaded && self.busy {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() && !loaded {
                        clicked = Some(p.slot);
                    }
                }
                if let Some(s) = clicked {
                    self.activate(s, false);
                }
            },
        );
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            if ui
                .add_enabled(
                    self.connected() && !self.busy,
                    egui::Button::new(tr("panel.refresh")).min_size(vec2(ui.available_width(), 24.0)),
                )
                .clicked()
            {
                self.reload_presets(false);
            }
        });
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        if self.editor.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(if self.connecting { tr("status.connecting") } else { tr("editor.no_preset") })
                        .color(theme::LABEL),
                );
            });
            return;
        }
        self.toolbar(ui);
        ui.add_space(4.0);
        self.signal_flow(ui);
        ui.add_space(6.0);
        self.inspector(ui);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let Some(ed) = &self.editor else { return };
        let (can_undo, can_redo) = (ed.can_undo(), ed.can_redo());
        let preset = ed.preset().ok();
        let current_snap = preset.as_ref().map(|p| p.current_snapshot).unwrap_or(0);
        let tempo = preset.as_ref().and_then(|p| p.tempo);
        let connected = self.connected();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let up = ui.add_enabled(connected, egui::Button::new("▲").small().frame(false));
                let down = ui.add_enabled(connected, egui::Button::new("▼").small().frame(false));
                let cur = self.loaded.unwrap_or(0);
                if up.clicked() && cur > 0 {
                    self.activate(cur - 1, false);
                }
                if down.clicked() {
                    self.activate((cur + 1).min(127), false);
                }
            });
            ui.label(RichText::new(self.slot_text_loaded()).font(medium(20.0)).color(Color32::WHITE));
            let title = format!("{}{}", self.preset_name, if self.modified { " ●" } else { "" });
            ui.label(RichText::new(title).font(medium(20.0)).color(Color32::WHITE));
            ui.add_space(8.0);
            if ui
                .add_enabled(connected && self.loaded.is_some(), egui::Button::new("💾"))
                .on_hover_text(tr("toolbar.save_hover"))
                .clicked()
            {
                self.save_to_pedal(None);
            }
            ui.separator();
            ui.label(RichText::new(tr("toolbar.snapshot")).color(theme::LABEL));
            for n in 0..4u8 {
                let sel = current_snap == n as i64;
                if ui.add_enabled(connected, egui::Button::selectable(sel, format!("{}", n + 1))).clicked() {
                    self.worker.send(Cmd::Snapshot { index: n });
                }
            }
            ui.separator();
            if ui.add_enabled(can_undo, egui::Button::new("⟲")).on_hover_text(tr("toolbar.undo_hover")).clicked() {
                self.undo();
            }
            if ui.add_enabled(can_redo, egui::Button::new("⟳")).on_hover_text(tr("toolbar.redo_hover")).clicked() {
                self.redo();
            }
            if ui.button("FS").on_hover_text(tr("toolbar.fs_hover")).clicked() {
                self.show_footswitches = !self.show_footswitches;
            }
            if let Some(t) = tempo {
                ui.separator();
                ui.label(RichText::new(format!("♩ {t:.0}")).color(theme::LABEL))
                    .on_hover_text(tr("toolbar.tempo_hover"));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(tr("toolbar.export")).on_hover_text(tr("toolbar.export_hover")).clicked() {
                    self.export_pgp();
                }
                if ui.button(tr("toolbar.import")).on_hover_text(tr("toolbar.import_hover")).clicked() {
                    self.import_pgp_dialog();
                }
                if ui
                    .add_enabled(connected && !self.busy, egui::Button::new(tr("toolbar.reread")))
                    .on_hover_text(tr("toolbar.reread_hover"))
                    .clicked()
                {
                    self.reread(false);
                }
            });
        });
    }

    fn signal_flow(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(ed) = &self.editor else { return };
        let chain = ed.chain().unwrap_or_default();
        let assigns = ed.bypass_assignments();
        let n = chain.len().max(1);
        let height = LABEL_H + ICON_H + CARET_H + 6.0;
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        let line_y = rect.top() + LABEL_H + ICON_H / 2.0;
        let slot_w = ((rect.width() - 2.0 * ENDPOINT_W) / n as f32).max(40.0);
        let block_w = ICON_W.min(slot_w - 8.0);
        let center_x = |i: usize| rect.left() + ENDPOINT_W + slot_w * (i as f32 + 0.5);
        painter.line_segment(
            [pos2(rect.left() + 12.0, line_y), pos2(rect.right() - 12.0, line_y)],
            Stroke::new(2.0, theme::LINE),
        );

        // Endpoints (input / output).
        let mut clicked_io = None;
        for (input, x) in [(true, rect.left() + ENDPOINT_W / 2.0), (false, rect.right() - ENDPOINT_W / 2.0)] {
            let r = Rect::from_center_size(pos2(x, line_y), vec2(34.0, 34.0));
            let resp = ui.interact(r, ui.scope_id().with(("io", input)), Sense::click());
            painter.rect_filled(r, CornerRadius::same(17), theme::BACKGROUND);
            match self.assets.chain_icon(&ctx, input) {
                Some(tex) => paint_fitted(&painter, &tex, r.shrink(4.0), Color32::WHITE),
                None => {
                    painter.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        if input { "⊙" } else { "→" },
                        FontId::proportional(20.0),
                        theme::GLYPH,
                    );
                }
            }
            let io = if input { Io::Input } else { Io::Output };
            if self.selected == Sel::Io(io) {
                caret(&painter, pos2(x, rect.top() + LABEL_H + ICON_H + 2.0));
            }
            if resp.clicked() {
                clicked_io = Some(io);
            }
            resp.on_hover_text(if input { tr("chain.input") } else { tr("chain.output") });
        }

        let pointer = ui.input(|i| i.pointer.interact_pos());
        let target_slot =
            |x: f32| -> usize { (((x - rect.left() - ENDPOINT_W) / slot_w).floor().max(0.0) as usize).min(n - 1) };
        let mut actions: Vec<Action> = Vec::new();

        for (i, blk) in chain.iter().enumerate() {
            let cx = center_x(i);
            let brect = Rect::from_center_size(pos2(cx, line_y), vec2(block_w, ICON_H));
            let resp = ui.interact(brect, ui.scope_id().with(("blk", i)), Sense::click_and_drag());
            let dragging_this = self.drag_from == Some(i) && resp.dragged();
            let model = blk.as_ref().and_then(|b| catalog::lookup(b.model_id)).map(|m| m.name.as_str());
            let category = model.and_then(catalog::display_category);

            // FS label above.
            if let Some(label) = assigns.get(&(i as i64)) {
                painter.text(
                    pos2(cx, rect.top() + LABEL_H / 2.0),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(10.5),
                    theme::LABEL,
                );
            }

            let draw_rect = if dragging_this { brect.translate(vec2(0.0, -4.0)) } else { brect };
            match blk {
                None => {
                    let r = Rect::from_center_size(brect.center(), vec2(26.0, 26.0));
                    painter.rect_filled(r, CornerRadius::same(4), theme::PANEL);
                    painter.rect_stroke(
                        r,
                        CornerRadius::same(4),
                        Stroke::new(1.5, theme::EMPTY_BORDER),
                        StrokeKind::Inside,
                    );
                    if resp.hovered() {
                        painter.text(r.center(), Align2::CENTER_CENTER, "+", FontId::proportional(16.0), theme::LABEL);
                    }
                }
                Some(b) => {
                    let color = theme::category_color(category);
                    let tex = model.and_then(|m| self.assets.model_icon(&ctx, m));
                    match tex {
                        Some(t) => {
                            paint_fitted(&painter, &t, draw_rect, if b.enabled { Color32::WHITE } else { BYPASS_TINT })
                        }
                        None => {
                            let fill = if b.enabled { color } else { theme::dimmed(color) };
                            let r = draw_rect.shrink2(vec2(2.0, 8.0));
                            painter.rect_filled(r, CornerRadius::same(8), fill);
                            painter.text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                theme::category_abbrev(category),
                                medium(15.0),
                                if b.enabled { Color32::WHITE } else { Color32::from_gray(150) },
                            );
                        }
                    }
                }
            }
            if self.selected == Sel::Slot(i) {
                caret(&painter, pos2(cx, rect.top() + LABEL_H + ICON_H + 2.0));
            }
            if resp.hovered() && blk.is_some() && self.drag_from.is_none() {
                painter.rect_stroke(
                    brect.expand(2.0),
                    CornerRadius::same(6),
                    Stroke::new(1.0, theme::LABEL),
                    StrokeKind::Outside,
                );
            }

            // Interactions.
            let display = model.map(|m| {
                catalog::model_info(m).and_then(|i| i.display_name.clone()).unwrap_or_else(|| catalog::short_name(m))
            });
            if resp.drag_started() && blk.is_some() {
                self.drag_from = Some(i);
            }
            if resp.double_clicked() && blk.is_some() {
                actions.push(Box::new(move |app| app.toggle_bypass(i)));
            } else if resp.clicked() {
                actions.push(Box::new(move |app| {
                    app.selected = Sel::Slot(i);
                    if app
                        .editor
                        .as_ref()
                        .and_then(|e| e.chain().ok())
                        .and_then(|c| c.get(i).cloned().flatten())
                        .is_none()
                    {
                        app.mode = Mode::Models;
                    }
                }));
            }
            if resp.drag_stopped() && self.drag_from == Some(i) {
                if let Some(p) = pointer {
                    let to = target_slot(p.x);
                    actions.push(Box::new(move |app| app.move_block(i, to)));
                }
                self.drag_from = None;
            }
            let resp = match &display {
                Some(d) => resp.on_hover_text(trf("chain.block_hover", &[("name", &d)])),
                None => resp.on_hover_text(tr("chain.empty_hover")),
            };
            let is_block = blk.is_some();
            let enabled = blk.as_ref().is_some_and(|b| b.enabled);
            resp.context_menu(|ui| {
                self.block_menu(ui, i, is_block, enabled, &mut actions);
            });
        }

        // Drag feedback: insertion marker at the target slot.
        if let (Some(from), Some(p)) = (self.drag_from, pointer) {
            let to = target_slot(p.x);
            if to != from {
                let x = center_x(to) + if to > from { block_w / 2.0 + 4.0 } else { -block_w / 2.0 - 4.0 };
                painter.line_segment(
                    [pos2(x, line_y - ICON_H / 2.0), pos2(x, line_y + ICON_H / 2.0)],
                    Stroke::new(3.0, theme::CARET),
                );
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if !ui.input(|i| i.pointer.any_down()) {
            self.drag_from = None;
        }

        if let Some(io) = clicked_io {
            self.selected = Sel::Io(io);
            self.mode = Mode::Params;
        }
        for a in actions {
            a(self);
        }
    }

    fn block_menu(&self, ui: &mut egui::Ui, slot: usize, is_block: bool, enabled: bool, actions: &mut Vec<Action>) {
        let Some(ed) = &self.editor else { return };
        if !is_block {
            if ui.button(tr("block.choose_model")).clicked() {
                actions.push(Box::new(move |app| {
                    app.selected = Sel::Slot(slot);
                    app.mode = Mode::Models;
                }));
                ui.close();
            }
            return;
        }
        if ui.button(if enabled { tr("block.bypass") } else { tr("block.enable") }).clicked() {
            actions.push(Box::new(move |app| app.toggle_bypass(slot)));
            ui.close();
        }
        ui.separator();
        let current = ed.bypass_target(slot);
        ui.menu_button(tr("block.bypass_assign"), |ui| {
            for t in BYPASS_TARGETS {
                if ui.radio(current == Some(t), t).clicked() {
                    actions.push(Box::new(move |app| {
                        if let Some(ed) = app.editor.as_mut()
                            && ed.set_bypass_assign(slot, t).is_ok()
                        {
                            app.modified = true;
                            app.request_chain_write();
                        }
                    }));
                    ui.close();
                }
            }
            if ui.radio(current.is_none(), tr("block.none")).clicked() {
                actions.push(Box::new(move |app| {
                    if let Some(ed) = app.editor.as_mut() {
                        ed.clear_bypass_assign(slot);
                        app.modified = true;
                        app.request_chain_write();
                    }
                }));
                ui.close();
            }
        });
        if current.is_some() {
            let cur_color = ed.footswitch_color_index(slot).unwrap_or(0);
            ui.menu_button(tr("block.led_color"), |ui| {
                for (idx, name) in FS_COLOR_NAMES.iter().enumerate() {
                    if ui.radio(cur_color == idx as i64, *name).clicked() {
                        actions.push(Box::new(move |app| {
                            if let Some(ed) = app.editor.as_mut()
                                && ed.set_fs_color_index(slot, idx as i64).is_ok()
                            {
                                app.modified = true;
                                app.request_chain_write();
                            }
                        }));
                        ui.close();
                    }
                }
            });
            if ui.button(tr("block.rename_fs")).clicked() {
                let label = ed.footswitch_label(slot).unwrap_or_default();
                actions.push(Box::new(move |app| app.rename_fs = Some((slot, label))));
                ui.close();
            }
            if ui.button(tr("block.reset_fs")).clicked() {
                actions.push(Box::new(move |app| {
                    if let Some(ed) = app.editor.as_mut()
                        && ed.reset_fs_label(slot).is_ok()
                    {
                        app.modified = true;
                        app.request_chain_write();
                    }
                }));
                ui.close();
            }
        }
        ui.separator();
        let n = ed.slot_count();
        if ui.add_enabled(slot > 0, egui::Button::new(tr("block.move_left"))).clicked() {
            actions.push(Box::new(move |app| app.move_block(slot, slot - 1)));
            ui.close();
        }
        if ui.add_enabled(slot + 1 < n, egui::Button::new(tr("block.move_right"))).clicked() {
            actions.push(Box::new(move |app| app.move_block(slot, slot + 1)));
            ui.close();
        }
        let model = ed.slot_model_name(slot);
        let can_clear = catalog::swap_group(ed.slot_category(slot), model).len() > 1;
        if ui.add_enabled(can_clear, egui::Button::new(tr("block.clear"))).clicked() {
            actions.push(Box::new(move |app| app.clear_slot(slot)));
            ui.close();
        }
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(ed) = &self.editor else { return };
        let sel = self.selected;
        let (title, category, model, enabled) = match sel {
            Sel::Slot(s) => {
                let blk = ed.chain().ok().and_then(|c| c.get(s).cloned().flatten());
                let model = ed.slot_model_name(s);
                let title = match (&blk, model) {
                    (Some(_), Some(m)) => catalog::model_info(m)
                        .and_then(|i| i.display_name.clone())
                        .unwrap_or_else(|| catalog::short_name(m)),
                    (Some(b), None) => trf("inspector.model_id", &[("id", &b.model_id)]),
                    (None, _) => tr("inspector.empty").into(),
                };
                (title, model.and_then(catalog::display_category), model, blk.map(|b| b.enabled))
            }
            Sel::Io(Io::Input) => (tr("chain.input").into(), None, None, None),
            Sel::Io(Io::Output) => (tr("chain.output").into(), None, None, None),
            Sel::None => {
                ui.label(RichText::new(tr("inspector.select_block")).color(theme::LABEL));
                return;
            }
        };
        let color = if matches!(sel, Sel::Io(_)) { theme::GLYPH } else { theme::category_color(category) };
        let is_slot = matches!(sel, Sel::Slot(_));
        let fs_label = if let Sel::Slot(s) = sel { ed.bypass_target(s) } else { None };

        // Header.
        egui::Frame::new().fill(theme::tinted_bg(color)).inner_margin(6.0).corner_radius(4.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if is_slot && ui.selectable_label(self.mode == Mode::Models, tr("inspector.models")).clicked() {
                    self.mode = if self.mode == Mode::Models { Mode::Params } else { Mode::Models };
                }
                let preset_eq = model.and_then(catalog::eq_kind) == Some(EqKind::Preset);
                let icon = match model {
                    Some(m) => self.assets.model_icon(&ctx, m),
                    None if is_slot => self.assets.category_icon(&ctx, category, preset_eq),
                    None => None,
                };
                if let Some(t) = icon {
                    let s = t.size_vec2();
                    let h = 26.0;
                    ui.add(egui::Image::new((t.id(), vec2(s.x * h / s.y, h))));
                }
                if let Some(c) = category {
                    ui.label(RichText::new(c).color(color));
                }
                ui.label(RichText::new(&title).font(medium(16.0)).color(Color32::WHITE));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let (Sel::Slot(s), Some(en)) = (sel, enabled) {
                        let txt = RichText::new("⏻").size(16.0).color(if en { color } else { theme::LABEL });
                        if ui
                            .button(txt)
                            .on_hover_text(if en { tr("inspector.bypass_hover") } else { tr("inspector.enable_hover") })
                            .clicked()
                        {
                            self.toggle_bypass(s);
                        }
                    }
                    if let Some(fs) = fs_label {
                        ui.label(RichText::new(fs).color(theme::LABEL));
                    }
                });
            });
        });
        ui.add_space(6.0);

        let empty = matches!(sel, Sel::Slot(s) if enabled.is_none() && self.editor.as_ref().is_some_and(|e| e.chain().ok().and_then(|c| c.get(s).cloned().flatten()).is_none()));
        if is_slot && (self.mode == Mode::Models || empty) {
            if let Sel::Slot(s) = sel {
                self.model_picker(ui, s, category, model);
            }
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match sel {
            Sel::Slot(s) => self.block_params(ui, s, color),
            Sel::Io(io) => self.io_params(ui, io, color),
            Sel::None => {}
        });
    }

    fn block_params(&mut self, ui: &mut egui::Ui, slot: usize, color: Color32) {
        let Some(ed) = &self.editor else { return };
        let Some(blk) = ed.chain().ok().and_then(|c| c.get(slot).cloned().flatten()) else { return };
        let md = catalog::lookup(blk.model_id);
        let info = md.and_then(|m| catalog::model_info(&m.name));
        let mut changes: Vec<(usize, Value, bool)> = Vec::new();
        let mut ctl_actions: Vec<(usize, CtlAction)> = Vec::new();
        for (idx, value) in blk.params.iter().enumerate() {
            let (name, spec): (String, Option<&ParamSpec>) = match md.and_then(|m| m.params.get(idx)) {
                Some(p) => (p.trim_start_matches('@').to_string(), info.and_then(|i| i.params.get(p))),
                None => (trf("inspector.param", &[("n", &(idx + 1))]), None),
            };
            let control = catalog::param_control(matches!(value, Value::Boolean(_)), spec);
            if let Some((v, commit)) = param_row(ui, ("p", slot, idx), &name, value, &control, color) {
                changes.push((idx, v, commit));
            }
            if let Some(ctl) = ed.controller_assignment(slot, idx)
                && let Some(act) = controller_row(ui, ("ctl", slot, idx), &ctl, &control, color)
            {
                ctl_actions.push((idx, act));
            }
        }
        for (idx, act) in ctl_actions {
            let Some(ed) = self.editor.as_mut() else { break };
            match act {
                CtlAction::MinMax { lo, hi, commit } => {
                    if ed.set_controller_min_max(slot, idx, lo, hi).is_ok() {
                        self.modified = true;
                    }
                    if commit {
                        ed.end_gesture();
                        self.request_chain_write();
                    }
                }
                CtlAction::Clear => {
                    if ed.clear_controller_assign(slot, idx).is_ok() {
                        self.modified = true;
                        self.request_chain_write();
                    }
                }
            }
        }
        for (idx, v, commit) in changes {
            if let Some(ed) = self.editor.as_mut() {
                if !matches!(v, Value::Nil) && ed.set_param(slot, idx, v).is_ok() {
                    self.modified = true;
                }
                if commit {
                    ed.end_gesture();
                    self.write_param(slot, idx);
                }
            }
        }
    }

    fn io_params(&mut self, ui: &mut egui::Ui, io: Io, color: Color32) {
        let Some(ed) = &self.editor else { return };
        let Ok(values) = ed.io_values(io) else { return };
        let meta = catalog::io_param_meta(io);
        let mut changes = Vec::new();
        for (idx, value) in values.iter().enumerate() {
            let Some((_, label, spec)) = meta.get(idx) else { continue };
            let control = catalog::param_control(matches!(value, Value::Boolean(_)), Some(spec));
            if let Some((v, commit)) = param_row(ui, ("io", io.name(), idx), label, value, &control, color) {
                changes.push((idx, v, commit));
            }
        }
        for (idx, v, commit) in changes {
            if let Some(ed) = self.editor.as_mut() {
                if !matches!(v, Value::Nil) && ed.set_io_param(io, idx, v).is_ok() {
                    self.modified = true;
                }
                if commit {
                    ed.end_gesture();
                    self.write_io_param(io, idx);
                }
            }
        }
    }

    fn model_picker(&mut self, ui: &mut egui::Ui, slot: usize, category: Option<&str>, model: Option<&str>) {
        let ctx = ui.ctx().clone();
        let allowed = catalog::swap_group(category, model);
        let slot_eq =
            if model.and_then(catalog::eq_kind) == Some(EqKind::Preset) { EqKind::Preset } else { EqKind::Effects };
        let can_clear = allowed.len() > 1 && model.is_some();
        if self.pick_cat.as_deref().is_none_or(|c| !allowed.contains(&c)) {
            self.pick_cat = Some(category.filter(|c| allowed.contains(c)).unwrap_or(allowed[0]).to_string());
            self.pick_sub = None;
        }
        ui.horizontal_wrapped(|ui| {
            for cat in catalog::CATEGORY_ORDER.iter().filter(|c| allowed.contains(c)) {
                let sel = self.pick_cat.as_deref() == Some(*cat);
                let txt =
                    RichText::new(*cat).color(if sel { Color32::WHITE } else { theme::category_color(Some(cat)) });
                if ui.selectable_label(sel, txt).clicked() {
                    self.pick_cat = Some(cat.to_string());
                    self.pick_sub = None;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if can_clear && ui.button(tr("block.clear")).clicked() {
                    self.clear_slot(slot);
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.pick_filter)
                        .hint_text(tr("picker.search"))
                        .desired_width(160.0),
                );
            });
        });
        let cat = self.pick_cat.clone().unwrap_or_default();
        let subs = catalog::subcategories(&cat);
        if subs.len() >= 2 {
            ui.horizontal(|ui| {
                if ui.selectable_label(self.pick_sub.is_none(), tr("picker.all")).clicked() {
                    self.pick_sub = None;
                }
                for s in &subs {
                    if ui.selectable_label(self.pick_sub.as_deref() == Some(s), s).clicked() {
                        self.pick_sub = Some(s.clone());
                    }
                }
            });
        }
        ui.separator();
        let filter = self.pick_filter.to_lowercase();
        let models: Vec<&(String, String, String)> = catalog::available_models()
            .iter()
            .filter(|(name, disp, c)| {
                c == &cat
                    && (cat != "EQ" || catalog::eq_kind(name) == Some(slot_eq))
                    && self
                        .pick_sub
                        .as_ref()
                        .is_none_or(|s| catalog::model_info(name).and_then(|i| i.subcategory.as_ref()) == Some(s))
                    && (filter.is_empty()
                        || disp.to_lowercase().contains(&filter)
                        || name.to_lowercase().contains(&filter))
            })
            .collect();
        let mut chosen = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let cell = vec2(150.0, 92.0);
            let cols = ((ui.available_width() / (cell.x + 6.0)).floor() as usize).max(1);
            egui::Grid::new("models").spacing(vec2(6.0, 6.0)).show(ui, |ui| {
                for (k, (name, disp, _)) in models.iter().enumerate() {
                    let current = model == Some(name.as_str());
                    let (r, resp) = ui.allocate_exact_size(cell, Sense::click());
                    let p = ui.painter();
                    let bg = if current {
                        theme::tinted_bg(theme::category_color(Some(&cat)))
                    } else if resp.hovered() {
                        Color32::from_gray(45)
                    } else {
                        theme::BACKGROUND
                    };
                    p.rect_filled(r, CornerRadius::same(6), bg);
                    if current {
                        p.rect_stroke(
                            r,
                            CornerRadius::same(6),
                            Stroke::new(1.5, theme::category_color(Some(&cat))),
                            StrokeKind::Inside,
                        );
                    }
                    let icon_r = Rect::from_min_size(r.min + vec2(8.0, 6.0), vec2(r.width() - 16.0, 56.0));
                    if let Some(t) = self.assets.model_icon(&ctx, name) {
                        paint_fitted(p, &t, icon_r, Color32::WHITE);
                    }
                    p.text(
                        pos2(r.center().x, r.bottom() - 14.0),
                        Align2::CENTER_CENTER,
                        disp,
                        FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                    if resp.on_hover_text(name.as_str()).clicked() {
                        chosen = Some(name.clone());
                    }
                    if (k + 1) % cols == 0 {
                        ui.end_row();
                    }
                }
            });
            if models.is_empty() {
                ui.label(RichText::new(tr("picker.no_match")).color(theme::LABEL));
            }
        });
        if let Some(m) = chosen {
            self.apply_model(slot, &m);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        // Confirm discarding in-memory edits.
        if let Some(p) = self.confirm.clone() {
            let modal = egui::Modal::new(egui::Id::unique("openpodgo-confirm")).show(ctx, |ui| {
                ui.heading(tr("dialog.unsaved_title"));
                ui.label(tr("dialog.unsaved_text"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ok = ui.button(tr("dialog.unsaved_discard")).clicked();
                    let cancel = ui.button(tr("common.cancel")).clicked();
                    (ok, cancel)
                })
                .inner
            });
            let (ok, cancel) = modal.inner;
            if ok {
                self.confirm = None;
                match p {
                    Pending::Recall(slot) => self.activate(slot, true),
                    Pending::Import(path) => self.import_pgp(path),
                    Pending::Reread => self.reread(true),
                }
            } else if cancel || modal.should_close() {
                self.confirm = None;
            }
        }

        if let Some((blob, setlist, slot, name)) = self.import_write.clone() {
            let modal = egui::Modal::new(egui::Id::unique("openpodgo-import")).show(ctx, |ui| {
                ui.heading(tr("dialog.import_title"));
                let setlist_name = self.setlists.get(setlist as usize).map(String::as_str).unwrap_or("?");
                ui.label(trf(
                    "dialog.import_text",
                    &[("name", &name), ("slot", &slot_text(slot as usize)), ("setlist", &setlist_name)],
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    (ui.button(tr("dialog.import_write")).clicked(), ui.button(tr("dialog.import_keep")).clicked())
                })
                .inner
            });
            let (write, keep) = modal.inner;
            if write {
                self.import_write = None;
                self.worker.send(Cmd::Import { blob, setlist, slot, name });
            } else if keep || modal.should_close() {
                self.import_write = None;
            }
        }

        if let Some((slot, mut text)) = self.rename_fs.clone() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(tr("dialog.rename_fs_title"))
                .id(egui::Id::unique("rename-fs-window"))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    let r = ui.text_edit_singleline(&mut text);
                    r.request_focus();
                    if ui.button(tr("common.ok")).clicked()
                        || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        done = true;
                    }
                });
            if done {
                if let Some(ed) = self.editor.as_mut()
                    && ed.set_fs_label(slot, &text).is_ok()
                {
                    self.modified = true;
                    self.request_chain_write();
                }
                self.rename_fs = None;
            } else if !open {
                self.rename_fs = None;
            } else {
                self.rename_fs = Some((slot, text));
            }
        }

        if let Some(mut name) = self.save_as_name.clone() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(tr("dialog.save_as_title"))
                .id(egui::Id::unique("save-as-window"))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(trf("dialog.save_as_name", &[("slot", &self.slot_text_loaded())]));
                    let r = ui.add(egui::TextEdit::singleline(&mut name).char_limit(16));
                    if ui.button(tr("common.save")).clicked()
                        || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        done = true;
                    }
                });
            if done {
                self.save_as_name = None;
                self.save_to_pedal(Some(name));
            } else {
                self.save_as_name = if open { Some(name) } else { None };
            }
        }

        if self.show_settings {
            let mut open = true;
            let mut reload = false;
            let window = egui::Window::new(tr("settings.title")).id(egui::Id::unique("settings-window"));
            window.collapsible(false).default_width(520.0).open(&mut open).show(ctx, |ui| {
                ui.heading(tr("settings.language"));
                let mut language = self.settings.language;
                let system = i18n::system_lang(|n| std::env::var(n).ok());
                let system_name = i18n::LANGUAGES.iter().find(|l| l.lang == system).map_or("", |l| l.native_name);
                ui.horizontal(|ui| {
                    ui.radio_value(&mut language, None, trf("settings.language_system", &[("lang", &system_name)]));
                    for info in i18n::LANGUAGES {
                        ui.radio_value(&mut language, Some(info.lang), info.native_name);
                    }
                });
                if language != self.settings.language {
                    self.settings.language = language;
                    i18n::set_lang(i18n::effective(language));
                }
                ui.separator();
                ui.heading(tr("settings.display"));
                ui.horizontal(|ui| {
                    ui.label(tr("settings.zoom"));
                    let current = zoom::percent(ui.ctx().zoom_factor()) as f32;
                    let mut pct = self.zoom_edit.unwrap_or(current);
                    let range = zoom::percent(zoom::MIN) as f32..=zoom::percent(zoom::MAX) as f32;
                    let step = zoom::percent(zoom::STEP) as f64;
                    let r = ui.add(egui::Slider::new(&mut pct, range).step_by(step).suffix(" %"));
                    // Apply on release only: zooming while dragging would move
                    // the slider away under the mouse.
                    if r.drag_stopped() {
                        ui.ctx().set_zoom_factor(zoom::sanitize(pct / 100.0));
                        self.zoom_edit = None;
                    } else if r.dragged() {
                        self.zoom_edit = Some(pct);
                    } else if r.changed() {
                        ui.ctx().set_zoom_factor(zoom::sanitize(pct / 100.0));
                        self.zoom_edit = None;
                    }
                    let not_default = ui.ctx().zoom_factor() != zoom::DEFAULT;
                    if ui.add_enabled(not_default, egui::Button::new(tr("settings.zoom_reset"))).clicked() {
                        ui.ctx().set_zoom_factor(zoom::DEFAULT);
                        self.zoom_edit = None;
                    }
                });
                ui.label(RichText::new(tr("settings.zoom_shortcuts")).small().color(theme::LABEL));
                ui.separator();
                ui.heading(tr("artwork.heading"));
                ui.label(tr("artwork.intro"));
                ui.add_space(6.0);
                let mut mode = artwork::effective_mode(self.settings.artwork_mode, self.settings.res_dir.as_deref());
                let before = mode;
                ui.radio_value(&mut mode, ArtworkMode::Auto, tr("artwork.auto"));
                ui.indent("artwork-auto", |ui| {
                    let here = res::auto_res_dir().map(|p| p.display().to_string()).unwrap_or_else(|| "res/".into());
                    ui.label(RichText::new(trf("artwork.auto_looks", &[("path", &here)])).small().color(theme::LABEL));
                });
                ui.radio_value(&mut mode, ArtworkMode::Custom, tr("artwork.custom"));
                ui.indent("artwork-custom", |ui| {
                    ui.add_enabled_ui(mode == ArtworkMode::Custom, |ui| {
                        ui.horizontal(|ui| {
                            let mut txt =
                                self.settings.res_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut txt)
                                    .hint_text(tr("artwork.custom_hint"))
                                    .desired_width(320.0),
                            );
                            if r.changed() {
                                self.settings.res_dir = (!txt.trim().is_empty()).then(|| PathBuf::from(txt.trim()));
                            }
                            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                reload = true;
                            }
                            if ui.button(tr("common.browse")).clicked()
                                && let Some(dir) = rfd::FileDialog::new().pick_folder()
                            {
                                self.settings.res_dir = Some(dir);
                                reload = true;
                            }
                            if ui.button(tr("common.apply")).clicked() {
                                reload = true;
                            }
                        });
                        ui.label(RichText::new(tr("artwork.custom_note")).small().color(theme::LABEL));
                    });
                });
                ui.radio_value(&mut mode, ArtworkMode::Off, tr("artwork.off"));
                if mode != before || self.settings.artwork_mode.is_none() {
                    self.settings.artwork_mode = Some(mode);
                }
                if mode != before {
                    reload = true;
                }
                ui.add_space(6.0);
                let (level, text) = artwork::status_line(&self.res_status);
                let (icon, color) = match level {
                    artwork::Level::Ok => ("✔", Color32::LIGHT_GREEN),
                    artwork::Level::Info => ("ℹ", theme::LOADED_AMBER),
                    artwork::Level::Error => ("✘", Color32::LIGHT_RED),
                };
                ui.label(RichText::new(format!("{icon} {text}")).color(color));
            });
            if reload {
                self.reload_assets(ctx);
            }
            self.show_settings = open;
        }

        if self.show_footswitches {
            let mut open = true;
            self.footswitch_window(ctx, &mut open);
            self.show_footswitches = open;
        }

        if let Some((target, mut text)) = self.rename_target.clone() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(trf("dialog.rename_target_title", &[("target", &target)]))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut text).char_limit(16));
                    r.request_focus();
                    if ui.button(tr("common.ok")).clicked()
                        || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        done = true;
                    }
                });
            if done {
                if let Some(ed) = self.editor.as_mut()
                    && ed.set_fs_label_for(&target, &text).is_ok()
                {
                    self.modified = true;
                    self.request_chain_write();
                }
                self.rename_target = None;
            } else {
                self.rename_target = if open { Some((target, text)) } else { None };
            }
        }

        if self.show_about {
            let mut open = true;
            egui::Window::new(tr("about.title"))
                .id(egui::Id::unique("about-window"))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.heading(format!("openpodgo {}", env!("CARGO_PKG_VERSION")));
                    ui.label(tr("about.description"));
                    ui.label(tr("about.protocol"));
                    ui.label(RichText::new(tr("about.trademark")).small().color(theme::LABEL));
                });
            self.show_about = open;
        }
    }
}

impl PodGoApp {
    /// Per-footswitch overview ("See All Assignments", rename, LED color).
    fn footswitch_window(&mut self, ctx: &egui::Context, open: &mut bool) {
        let Some(ed) = &self.editor else {
            *open = false;
            return;
        };
        let mut actions: Vec<Action> = Vec::new();
        egui::Window::new(tr("fs.title"))
            .id(egui::Id::unique("footswitch-window"))
            .default_width(560.0)
            .open(open)
            .show(ctx, |ui| {
                ui.label(RichText::new(tr("fs.intro")).small().color(theme::LABEL));
                ui.add_space(4.0);
                egui::Grid::new("fs-grid").striped(true).spacing(vec2(10.0, 6.0)).show(ui, |ui| {
                    for target in BYPASS_TARGETS {
                        let slots = ed.bypass_blocks_on(target);
                        ui.label(RichText::new(target).strong());
                        let label = ed.footswitch_label_for(target).unwrap_or_default();
                        ui.label(if slots.is_empty() {
                            RichText::new("—").color(theme::LABEL)
                        } else {
                            RichText::new(&label)
                        });
                        ui.add_enabled_ui(!slots.is_empty(), |ui| {
                            let cur = ed.footswitch_color_index_for(target) as usize;
                            let mut sel = cur;
                            egui::ComboBox::from_id_salt(("fs-color", target))
                                .width(110.0)
                                .selected_text(FS_COLOR_NAMES.get(cur).copied().unwrap_or("Auto"))
                                .show_ui(ui, |ui| {
                                    for (i, n) in FS_COLOR_NAMES.iter().enumerate() {
                                        ui.selectable_value(&mut sel, i, *n);
                                    }
                                });
                            if sel != cur {
                                actions.push(Box::new(move |app| {
                                    if let Some(ed) = app.editor.as_mut()
                                        && ed.set_fs_color_index_for(target, sel as i64).is_ok()
                                    {
                                        app.modified = true;
                                        app.request_chain_write();
                                    }
                                }));
                            }
                            if ui.button(tr("fs.rename")).clicked() {
                                let l = label.clone();
                                actions.push(Box::new(move |app| app.rename_target = Some((target.to_string(), l))));
                            }
                            if ui.button(tr("fs.reset")).on_hover_text(tr("fs.reset_hover")).clicked() {
                                actions.push(Box::new(move |app| {
                                    if let Some(ed) = app.editor.as_mut() {
                                        ed.reset_fs_label_for(target);
                                        app.modified = true;
                                        app.request_chain_write();
                                    }
                                }));
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for s in slots.iter().filter(|s| **s >= 0).map(|s| *s as usize) {
                                let name = ed.model_display(s);
                                if ui.button(format!("{name} ✕")).on_hover_text(tr("fs.remove_hover")).clicked() {
                                    actions.push(Box::new(move |app| {
                                        if let Some(ed) = app.editor.as_mut() {
                                            ed.clear_bypass_assign(s);
                                            app.modified = true;
                                            app.request_chain_write();
                                        }
                                    }));
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
            });
        for a in actions {
            a(self);
        }
    }
}

/// User action on a controller row.
enum CtlAction {
    MinMax { lo: f64, hi: f64, commit: bool },
    Clear,
}

/// Controller (EXP pedal) assignment of a parameter: Min/Max + remove.
fn controller_row(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    ctl: &openpodgo_core::editor::ControllerAssignment,
    control: &ParamControl,
    color: Color32,
) -> Option<CtlAction> {
    let (vmin, vmax, knob) = match control {
        ParamControl::Cont { vmin, vmax, knob } => (*vmin, *vmax, *knob),
        ParamControl::Int { vmin, vmax } => (*vmin, *vmax, false),
        ParamControl::Enum { vmin, labels, .. } => (*vmin, *vmin + labels.len().saturating_sub(1) as f64, false),
    };
    let mut lo = mp::as_f64(&ctl.min).unwrap_or(vmin);
    let mut hi = mp::as_f64(&ctl.max).unwrap_or(vmax);
    ui.push_id(id, |ui| {
        let mut out = None;
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(format!("⇄ {}", ctl.source)).color(color).size(12.0));
            let speed = ((vmax - vmin).abs() / 300.0).max(1e-4);
            let fmt = move |x: f64, _: std::ops::RangeInclusive<usize>| {
                if knob { format!("{:.1}", x * 100.0) } else { fmt_g4(x) }
            };
            let parse =
                move |s: &str| s.trim().replace(',', ".").parse::<f64>().ok().map(|v| if knob { v / 100.0 } else { v });
            ui.label(RichText::new(tr("controller.min")).size(12.0).color(theme::LABEL));
            let a = ui.add(
                egui::DragValue::new(&mut lo)
                    .range(vmin..=vmax)
                    .speed(speed)
                    .custom_formatter(fmt)
                    .custom_parser(parse),
            );
            ui.label(RichText::new(tr("controller.max")).size(12.0).color(theme::LABEL));
            let b = ui.add(
                egui::DragValue::new(&mut hi)
                    .range(vmin..=vmax)
                    .speed(speed)
                    .custom_formatter(fmt)
                    .custom_parser(parse),
            );
            let changed = a.changed() || b.changed();
            let commit = a.drag_stopped() || b.drag_stopped() || (changed && !a.dragged() && !b.dragged());
            if changed || commit {
                out = Some(CtlAction::MinMax { lo, hi, commit });
            }
            if ui.small_button("✕").on_hover_text(tr("controller.remove_hover")).clicked() {
                out = Some(CtlAction::Clear);
            }
        });
        out
    })
    .inner
}

fn caret(painter: &egui::Painter, top: Pos2) {
    let pts = vec![top + vec2(-6.0, 0.0), top + vec2(6.0, 0.0), top + vec2(0.0, CARET_H - 4.0)];
    painter.add(Shape::convex_polygon(pts, theme::CARET, Stroke::NONE));
}

/// One parameter row. Returns `(new value, commit)` when the user acted;
/// `commit` = the gesture ended and the value should be written to the pedal.
fn param_row(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    value: &Value,
    control: &ParamControl,
    color: Color32,
) -> Option<(Value, bool)> {
    ui.push_id(id, |ui| {
        ui.label(RichText::new(label).color(theme::LABEL).size(12.0));
        let mut out = None;
        ui.horizontal(|ui| {
            let vis = ui.visuals_mut();
            vis.selection.bg_fill = color;
            vis.widgets.inactive.bg_fill = Color32::from_gray(40);
            let value_w = 92.0;
            ui.spacing_mut().slider_width = (ui.available_width() - value_w - 16.0).max(80.0);
            let cur = mp::as_f64(value).unwrap_or(0.0);
            match control {
                ParamControl::Enum { labels, vmin, emit_bool } => {
                    let mut idx = ((cur.round() - vmin.round()) as i64).clamp(0, labels.len() as i64 - 1) as usize;
                    let before = idx;
                    egui::ComboBox::from_id_salt("enum")
                        .width(220.0)
                        .selected_text(labels.get(idx).cloned().unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for (i, l) in labels.iter().enumerate() {
                                ui.selectable_value(&mut idx, i, l);
                            }
                        });
                    if idx != before {
                        let v =
                            if *emit_bool { Value::Boolean(idx != 0) } else { Value::from(*vmin as i64 + idx as i64) };
                        out = Some((v, true));
                    }
                }
                ParamControl::Int { vmin, vmax } => {
                    let mut v = cur.round() as i64;
                    let s = ui.add(
                        egui::Slider::new(&mut v, (*vmin as i64)..=(*vmax as i64))
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    let d = ui.add_sized(
                        [value_w, 20.0],
                        egui::DragValue::new(&mut v).range((*vmin as i64)..=(*vmax as i64)),
                    );
                    let changed = s.changed() || d.changed();
                    let commit = s.drag_stopped() || d.drag_stopped() || (changed && !s.dragged() && !d.dragged());
                    if changed || commit {
                        out = Some((if changed { Value::from(v) } else { Value::Nil }, commit));
                    }
                }
                ParamControl::Cont { vmin, vmax, knob } => {
                    let mut v = cur;
                    let s = ui.add(egui::Slider::new(&mut v, *vmin..=*vmax).show_value(false).trailing_fill(true));
                    let d = if *knob {
                        let mut disp = v * 100.0;
                        let r = ui.add_sized(
                            [value_w, 20.0],
                            egui::DragValue::new(&mut disp).range(0.0..=100.0).speed(0.5).fixed_decimals(1),
                        );
                        if r.changed() {
                            v = disp / 100.0;
                        }
                        r
                    } else {
                        let span = (vmax - vmin).abs().max(1e-6);
                        ui.add_sized(
                            [value_w, 20.0],
                            egui::DragValue::new(&mut v)
                                .range(*vmin..=*vmax)
                                .speed(span / 300.0)
                                .custom_formatter(|x, _| fmt_g4(x)),
                        )
                    };
                    let changed = s.changed() || d.changed();
                    let commit = s.drag_stopped() || d.drag_stopped() || (changed && !s.dragged() && !d.dragged());
                    if changed || commit {
                        out = Some((if changed { Value::F64(v) } else { Value::Nil }, commit));
                    }
                }
            }
        });
        ui.add_space(4.0);
        out
    })
    .inner
}

/// Compact numeric display (Python's `%.4g`).
fn fmt_g4(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let mag = x.abs().log10().floor() as i32;
    let decimals = (3 - mag).clamp(0, 6) as usize;
    let s = format!("{x:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_rereads_are_debounced() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut d = Debounce::default();
        assert!(!d.fire(t0), "nothing triggered");
        // Two snapshot events (the pedal sends them in pairs) and a third one later.
        d.trigger(t0);
        d.trigger(t0 + ms(10));
        d.trigger(t0 + ms(300));
        assert!(!d.fire(t0 + ms(600)), "500 ms after the last event, not the first");
        assert_eq!(d.due(), Some(t0 + ms(300) + REREAD_DELAY));
        assert!(d.fire(t0 + ms(800)), "fires once ...");
        assert!(!d.fire(t0 + ms(900)), "... and only once");
        assert_eq!(d.due(), None);
    }

    #[test]
    fn resume_rereads_without_edits() {
        assert_eq!(resume_action(false, true), ResumeAction::Reread);
        // Nothing loaded yet: reading the active preset is always safe.
        assert_eq!(resume_action(false, false), ResumeAction::Reread);
    }

    #[test]
    fn resume_keeps_unsaved_edits() {
        assert_eq!(resume_action(true, true), ResumeAction::KeepEdits);
    }

    #[test]
    fn old_settings_without_zoom_load_with_default() {
        // Settings as stored before the zoom option existed.
        let old = r#"{"res_dir":"/home/user/res","live_sync":false}"#;
        let s: Settings = serde_json::from_str(old).expect("old settings must still load");
        assert_eq!(s.res_dir, Some(PathBuf::from("/home/user/res")));
        assert!(!s.live_sync);
        assert_eq!(s.zoom, zoom::DEFAULT);
    }

    #[test]
    fn old_settings_without_artwork_mode_load() {
        let old = r#"{"res_dir":"/x","live_sync":true,"zoom":1.0}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.artwork_mode, None);
        assert_eq!(artwork::effective_mode(s.artwork_mode, s.res_dir.as_deref()), ArtworkMode::Custom);
        let s: Settings = serde_json::from_str(r#"{"res_dir":null}"#).unwrap();
        assert_eq!(artwork::effective_mode(s.artwork_mode, s.res_dir.as_deref()), ArtworkMode::Auto);
    }

    #[test]
    fn settings_roundtrip_keeps_artwork_mode_and_path() {
        // The custom path stays stored even while another mode is active.
        let s = Settings { artwork_mode: Some(ArtworkMode::Off), res_dir: Some("/x".into()), ..Settings::default() };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.artwork_mode, Some(ArtworkMode::Off));
        assert_eq!(back.res_dir, Some(PathBuf::from("/x")));
    }

    #[test]
    fn old_settings_without_language_load_as_system() {
        let old = r#"{"res_dir":null,"artwork_mode":"Auto","live_sync":true,"zoom":1.0}"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.language, None);
    }

    #[test]
    fn settings_roundtrip_keeps_language() {
        let s = Settings { language: Some(Lang::De), ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""language":"de""#), "{json}");
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.language, Some(Lang::De));
    }

    #[test]
    fn settings_roundtrip_keeps_zoom() {
        let s = Settings { zoom: 1.5, ..Settings::default() };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.zoom, 1.5);
        assert_eq!(back.res_dir, None);
        assert!(back.live_sync);
    }
}

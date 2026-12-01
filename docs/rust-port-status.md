# Rust-Portierung – Entwicklungsstand (2026-12-01, Sitzung 5)

Ziel: openpodgo nach Rust portieren + Linux-Desktop-App (egui/eframe 0.37).
Entscheidungen: **egui/eframe**, **Cargo-Workspace parallel zum Python-Code**
(Python bleibt Referenz/Testorakel bis zur Parität).

## Stand

Seit 2026-11-28 eigenes Repo **helmie1969/openpodgo-rs** (vorher `crates/` im Fork
helmie1969/openpodgo, Commit cfefc05). Python-Referenz: https://github.com/agarat/openpodgo
Dabei: `.gitignore` um `/target/` und `/res-*/` ergänzt; 13 versehentlich
versionierte `__pycache__/*.pyc` aus dem Index entfernt.

## res/-Ordner

- Seit 2026-11-28 liegen die Original-Dateien von Line 6 (POD Go Edit, ~46 MB) lokal
  in `res/`. Der Ordner bleibt **nur lokal**: per `/res/` in `.gitignore` ausgeschlossen,
  darf nie committet/gepusht werden (kein `git add -f`).
- `/res/` war schon in `.gitignore` und war **nie** in der Git-Historie → nichts davon auf GitHub.
- Quelle der Line-6-Artwork wählbar unter File → Settings → „Line 6 artwork“
  (Issue #5): **Automatic** (Standard) nimmt nur `res/` im selben Ordner wie
  die ausführbare Datei (Release-Layout; keine Elternordner, kein
  `$OPENPODGO_RES`, kein `~/.local/share`); **Custom folder** nimmt genau den
  Ordner (ungültig → Platzhalter + rote Meldung, kein stilles Ausweichen auf Auto);
  **No Line 6 artwork** → eingebettete Platzhalter + Standardschrift.

## Fertig

`crates/openpodgo-core` (Bibliothek, 1:1-Port): `mp` (Python-kompatibler
MessagePack-Encoder), `usb_transport` (rusb, `Transport`-Trait), `packets`,
`session`, `device` (`PodGo<T>`), `preset`, `l6helix`, `catalog` (JSON aus
`data/` per `include_str!`, Kopie aus openpodgo), `editor` (inkl. Undo, FS/Controller,
.pgp Import/Export), `notifications`, `midi` (amidi), `res`.

Tests: 43 grün (`cargo test --workspace`, davon 5 im App-Crate)
- `tests/parity.rs`: byte-genaue Parität mit Python über Golden-Files
  (`crates/openpodgo-core/tests/golden/`, erzeugt mit
  `tools/sync-from-python.sh ../openpodgo`)
- `tests/device_mock.rs`: Sessions/Cursor/Retry/Events gegen simuliertes Pedal

`crates/openpodgo-app` (Binary `openpodgo`): Librarian, Toolbar, Signalkette
(Drag&Drop, Kontextmenü, Doppelklick = Bypass), Inspector (Parameter, Modell-
Auswahl), Settings/About, Live-Sync über einen Geräte-Thread, `openpodgo datei.pgp`.
Offline-Start + Screenshots mit und ohne res/ geprüft.

Abweichungen vom Python-Original (bewusst):
- .pgp-Import: Blob wird erst per op 21 aufs Pedal geschrieben, dann gespeichert
  (Python speicherte nur den alten Edit-Buffer – Bug) + Rückfrage vor dem Überschreiben.
- Preset-Wechsel geprüft: MIDI zuerst, sonst Vendor-Op `change_preset` (USB), siehe Issue #15.
- `serde_json` mit `float_roundtrip` (sonst 1-ULP-Fehler beim .pgp-Parsen).

## Erledigt in Sitzung 3 (2026-11-28)

- Eigenes Repo helmie1969/openpodgo-rs, Daten per `tools/sync-from-python.sh`.
- Undo/Redo synchronisiert jetzt zum Pedal: beide stoßen denselben
  entprellten Ketten-Dump (op 21) an wie Verschieben/Bypass/Löschen
  (Python-Original: nur UI). Noch nicht am Pedal getestet.
- Eigenes App-Icon (`packaging/openpodgo.svg`, Signalkette; Fenster-Icon als
  eingebettetes PNG `crates/openpodgo-app/assets/icon-256.png`, Desktop-Datei
  `Icon=openpodgo`). PNG neu erzeugen:
  `rsvg-convert -w 256 -h 256 packaging/openpodgo.svg -o crates/openpodgo-app/assets/icon-256.png`

## Erledigt in Sitzung 4 (2026-11-28/29)

- `res/` mit den Line-6-Originaldateien liegt lokal (nur lokal, git-ignoriert), PR #1.
- GUI-Zoom (Issue #2): File → Settings → „Display“, Regler 75–250 % in
  5-%-Schritten (wirkt beim Loslassen), „Reset (100 %)“, Strg +/−/0.
  Wert in `Settings.zoom` gespeichert; `Settings` hat jetzt `#[serde(default)]`,
  ältere gespeicherte Einstellungen laden weiter. Logik in
  `crates/openpodgo-app/src/zoom.rs` (Unit-Tests), erste Tests im App-Crate.
  Vom Maintainer am Host geprüft, PR #3 gemergt.
- Hardware-Test-Checkliste als Issue #4 angelegt (43 Kästchen, 6 Stufen von
  „nur lesen“ bis „schreibt dauerhaft“). Noch nicht durchgeführt.
- Ablauf: Arbeitspakete mit `/plan-item` (Plan als Issue-Kommentar) und
  `/implement-item` (Branch `issue-<n>-…`, PR, Maintainer merged auf GitHub).
- App am Host starten (Projekt liegt dort unter
  `~/Claude/dev-sandbox/workspace-openpodgo-rs/openpodgo-rs`):
  `CARGO_TARGET_DIR=~/.cache/openpodgo-target cargo run -p openpodgo-app --release`
  (eigenes Target-Verzeichnis, damit Sandbox und Host sich nicht stören).
- Code-Formatierung (Issue #10): `rustfmt.toml` (`max_width = 120`,
  `use_small_heuristics = "Max"`), Code einmal mit `cargo fmt --all`
  formatiert (Commit in `.git-blame-ignore-revs`), CI prüft
  `cargo fmt --all --check` vor Clippy. Ab jetzt einfach `cargo fmt --all`.
- Line-6-Artwork-Option (Issue #5, Branch `issue-5-artwork-option`): Core
  `res::resolve(ResChoice) -> ResStatus` ersetzt `find_res_dir` (Unit-Tests mit
  Temp-Ordnern); App-Modul `artwork.rs` (`ArtworkMode`, Migration alter
  Settings: gesetztes `res_dir` → Custom, sonst Auto; `status_line`);
  `Settings.artwork_mode`, eigener Pfad bleibt beim Umschalten gespeichert.
  Settings-Dialog: drei Optionen, Statuszeile, bei Automatic der konkrete
  Pfad `<Programmordner>/res`. Auf Wunsch des Maintainers sucht Automatic
  nur neben der ausführbaren Datei (Planänderung im Issue).
  Folge für den Host-Start mit `CARGO_TARGET_DIR=~/.cache/openpodgo-target`:
  dort liegt kein `res/` → einmal „Custom folder“ auf `<Projekt>/res` setzen.
  **Noch nicht am Bildschirm geprüft.**
- Screenshots (Issue #7): vier Bilder vom Host (nur Platzhalter-Grafik,
  Home-Pfade geschwärzt) unter `docs/screenshots/`; README zeigt `user.png`
  oben und einen Abschnitt „Screenshots“ mit Hinweis auf die Platzhalter.
  Neue Screenshots nie mit Line-6-Artwork aus `res/` aufnehmen.
- Deutsche Übersetzung (Issue #6): Modul `crates/openpodgo-app/src/i18n.rs`,
  Texte in `crates/openpodgo-app/i18n/en.json` / `de.json` (139 Schlüssel,
  per `include_str!` eingebettet). Settings → „Language“: System (Standard,
  `LC_ALL` → `LC_MESSAGES` → `LANG`, `de*` → Deutsch) / English / Deutsch,
  wirkt sofort, gespeichert in `Settings.language`. Tests prüfen gleiche
  Schlüssel/Platzhalter und dass jeder im Code benutzte Schlüssel existiert.
  Unübersetzt bleiben Modell-/Parameternamen, Kürzel, Kategorie-Reiter,
  Pedal-Begriffe, LED-Farbnamen, Logs und angehängte technische Fehlertexte.
  **Noch nicht am Bildschirm geprüft.**
- Schärfere Grafik bei hohem Zoom (Issue #13): Logo aus `res/images/main/PODGoLogo.png`
  (870 × 150) statt `PODGoLogo-small.png` (98 × 21), Fallback small → Platzhalter;
  alle Texturen mit linearen Mipmaps (`assets::TEXTURE_OPTIONS`), damit 256-px-
  Modell-Icons bei 56 pt glatt verkleinert werden. Einschränkung: die
  Kategorie-Icons in `res/` gibt es nur in 64 × 36 – bei hohem Zoom bleiben
  sie unscharf (keine höhere Auflösung vorhanden). **Noch nicht am Bildschirm geprüft.**
- Preset-Wechsel repariert (Issue #15, Hardware-Test Stufe 2): Befund aus dem
  Log des Maintainers – MIDI-PC (`B0 20 01 C0 nn`) wird fehlerfrei gesendet,
  das Pedal wechselt aber nicht (auch mit `amidi` ohne App nicht); einmal war
  die ALSA-Karte kurz weg („Cannot get card index for 5“). Neues Modul
  `openpodgo_core::recall`: nach jedem Versuch wird der aktive Platz geprüft
  (4 × 0,3 s), sonst Fallback auf `change_preset` über USB; nach einem
  wirkungslosen MIDI-Versuch in dieser Verbindung zuerst USB; bei
  `amidi`-Fehler wird der MIDI-Port neu gesucht; wechselt nichts, meldet die
  Statuszeile „Das Pedal hat das Preset nicht gewechselt (MIDI und USB
  versucht)“. Log (INFO/WARN) nennt Weg und Ergebnis (`recall s/n: …`).
  **Nicht an der Hardware geprüft.**

## Erledigt in Sitzung 5 (2026-12-01)

- Hardware-Test (Checkliste #4) beim Maintainer: Stufe 1 und 2 bestanden
  (Preset-Wechsel #15 mit und ohne MIDI ok), Stufe 3: 8, 9a, 9c ok;
  9b rot → Issue #17 (Verbindungsabbruch in der Snapshot-Ansicht des Pedals),
  10 rot → Issue #18 (behoben, Nachtest grün).
- Live-Sync wieder einschalten (Issue #18): Ursache – beim Ausschalten pollt
  der Worker nicht mehr, beim Einschalten wurde der Event-Channel aber nicht
  neu geöffnet (Cursor/Sequenz veraltet, Pedal liefert nichts mehr; nur
  „Neu verbinden“ half). Jetzt öffnet `Cmd::SetLiveSync(true)` den Kanal per
  Handshake neu (`DeviceThread::reopen_events`, No-op ohne Gerät) und meldet
  `Msg::LiveSync`. Die App liest danach das aktive Preset neu
  (`ReadActive { keep_selection: true }`), außer es gibt ungespeicherte
  Änderungen (`resume_action` → Statuszeile „… nicht übernommen“).
  Fehlschlag → „Live-Sync nicht verfügbar: …“. Poll-Fehler stehen jetzt als
  WARN im Log (einmal pro Fehlerserie) – hilft auch bei #17.
  **Am Pedal geprüft (2026-12-01): Test 10 grün.**
- Snapshot-Ansicht verliert Live-Sync (Issue #17): Befund aus dem Log – das
  Pedal meldet `Snapshot` doppelt, die App las zweimal sofort neu; dabei
  verwarf `request()` Pakete vom Event-Kanal (`discarded packet from channel
  [f0, 03, 02, 10]`) und `drain()` Restpakete, danach kam kein Event mehr.
  Vermutung: das beschäftigte Pedal beantwortet das letzte Poll/ACK später
  als die 200 ms von `poll()`; ist diese späte Antwort ein Event-Datenpaket
  (cmd `0x04`), wird es nie bestätigt und das Pedal wartet für immer.
  Fix: `usb_transport::EventDemux` (umhüllt den Transport in `PodGo`) legt
  Event-Datenpakete aus `request()`/`drain()` beiseite statt sie zu verwerfen;
  `EventSession::poll` liefert sie beim nächsten Poll zuerst, rückt den Cursor
  weiter und bestätigt sie mit einem ACK. Neu-Öffnen des Kanals verwirft
  beiseitegelegte Pakete. Die App liest nach `Snapshot`/`PresetLoaded` nur
  noch einmal, 500 ms nach dem letzten Event (`Debounce`). Debug-Log nennt
  jetzt das cmd-Byte verworfener Pakete (`discarded … cmd …`, `drain: …`,
  `kept event frame for the next poll`). **Nicht an der Hardware geprüft.**

## Erledigt in Sitzung 2

- Clippy komplett sauber (CI prüft mit `-D warnings`).
- CI: `.github/workflows/ci.yml` (clippy + tests, libusb-1.0-0-dev).
- Doku: README (mit Verweis auf openpodgo) + res/-Suchreihenfolge, CLAUDE.md.
- `packaging/openpodgo.desktop` (Menüeintrag, öffnet .pgp per `%f`).
- Bypass/Control-Panel: Controller-Zeile pro Parameter (EXP 1/2, Min/Max,
  entfernen) und Fenster „Footswitch assignments“ (Toolbar-Button „FS“:
  pro Schalter umbenennen/zurücksetzen, LED-Farbe, Zuweisungen entfernen).

## Offen / nächste Schritte

1. UI-Interaktionen manuell testen (Klicks, Drag&Drop, Modellwahl, Dialoge,
   FS-Fenster) – auf Wayland nicht automatisierbar.
2. **Artwork-Option am Host prüfen** (Issue #5): „No Line 6 artwork“ → sofort
   Platzhalter-Icons/-Logo + Standardschrift; „Automatic“ → Status „next to
   the program“ bzw. „No res/ next to the program“; „Custom folder“ mit gültigem Ordner (Browse… / Enter /
   Apply) → „custom folder“; ungültiger/leerer Pfad → rote Meldung +
   Platzhalter; Neustart behält Option und Pfad; alte Settings mit `res_dir`
   starten als „Custom folder“.
3. **Deutsche Übersetzung am Host prüfen** (Issue #6): Settings → Deutsch →
   Menüs, Toolbar, Panels, Inspector, Modellauswahl, Dialoge (ungespeichert,
   Import, Umbenennen, Speichern unter, Fußschalter, Über) und Statuszeile auf
   Deutsch; zurück auf English; „System“ mit `LANG=de_AT.UTF-8` bzw.
   `LANG=en_US.UTF-8`; Neustart behält Wahl; Toolbar bei 960 px Breite nicht
   abgeschnitten; Fenster bleiben beim Sprachwechsel an ihrer Position.
4. **Grafikschärfe am Host prüfen** (Issue #13): Logo mit `res/` bei 100 % und
   250 % (vorher/nachher), Modell-Icons in Signalkette und Modellauswahl bei
   100 % ohne zackige Kanten; ohne `res/` weiterhin Platzhalter-Logo.
5. **Preset-Wechsel am Pedal prüfen** (Issue #15): Stufe 2 der Checkliste #4
   (Punkte 5, 6a, 6b) erneut; im Log `grep "recall" ~/openpodgo-test.log`
   zeigt, ob MIDI oder USB gewechselt hat. Wirkt auch USB nicht → Mitschnitt
   für die Protokollanalyse. Folge-Issues vorschlagen: (a) warum MIDI-PC am
   Pedal nicht wirkt, (b) warum die ALSA-MIDI-Karte während der Sitzung
   verschwindet (USB-Reset beim Öffnen durch `set_active_configuration`?).
6. **Snapshot-Ansicht am Pedal prüfen** (Issue #17, Test 9b): in der
   Snapshot-Ansicht 10× Snapshot wechseln → App folgt jedes Mal, danach
   Regler drehen → App folgt. Im Log
   `grep -nE "kept event frame|discarded packet|drain: packet" ~/openpodgo-test.log`
   zeigt, ob tatsächlich Event-Datenpakete (cmd 04) aufbewahrt wurden. Bleibt
   der Test rot: Folge-Issue „Sicherheitsnetz – Event-Kanal bei stummem Pedal
   automatisch neu öffnen“ (`reopen_events()` aus #18 ist vorbereitet).
   Vorschlag für openpodgo (Python): gleiches Muster in `EventSession.poll`
   und `Transport.request` – dort gehen Event-Pakete ebenso verloren.
7. **Hardware-Test mit Pedal nach Checkliste Issue #4** (Verbinden, Presets,
   set_param, Modelltausch, Verschieben, Speichern, Live-Sync, Import,
   Controller Min/Max, **Undo/Redo-Sync**). Fehler → je ein eigenes Issue,
   Ergebnisse hier eintragen.
8. Noch nicht portiert: `pgb.py`/`l6res.py`/`harvest.py` und `tools/`
   (bleiben vorerst Python).

## Befehle

```bash
cargo test --workspace
cargo run -p openpodgo-app --release            # App starten
cargo run -p openpodgo-app -- tests/fixtures/spec02_a.pgp
PODGO_LOGLEVEL=debug cargo run -p openpodgo-app # Protokoll-Log
```

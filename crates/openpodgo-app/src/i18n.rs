//! UI translations: one embedded JSON file per language (see `../i18n/`).
//!
//! Keys are flat (`area.name`), texts use named placeholders `{name}` filled by
//! [`trf`]. Lookup order: current language → English → the key itself.
//! To add a language: add `i18n/<code>.json` with all keys of `en.json`, a
//! variant to [`Lang`] and an entry to [`LANGUAGES`]; the tests check the rest.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// A UI language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    De,
}

/// A selectable language with its embedded texts.
pub struct LangInfo {
    pub lang: Lang,
    /// Name of the language in that language (shown in the selector).
    pub native_name: &'static str,
    pub json: &'static str,
}

/// All languages, in selector order. English must come first (fallback).
pub const LANGUAGES: &[LangInfo] = &[
    LangInfo { lang: Lang::En, native_name: "English", json: include_str!("../i18n/en.json") },
    LangInfo { lang: Lang::De, native_name: "Deutsch", json: include_str!("../i18n/de.json") },
];

/// Language from the environment: the first non-empty of `LC_ALL`,
/// `LC_MESSAGES`, `LANG`; German if it starts with `de`, else English.
pub fn system_lang(var: impl Fn(&str) -> Option<String>) -> Lang {
    let value = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|n| var(n).filter(|v| !v.is_empty()));
    match value {
        Some(v) if v.starts_with("de") => Lang::De,
        _ => Lang::En,
    }
}

/// Language in effect for a setting (`None` = follow the system).
pub fn effective(setting: Option<Lang>) -> Lang {
    effective_with(setting, |n| std::env::var(n).ok())
}

fn effective_with(setting: Option<Lang>, var: impl Fn(&str) -> Option<String>) -> Lang {
    setting.unwrap_or_else(|| system_lang(var))
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Set the UI language for all threads.
pub fn set_lang(lang: Lang) {
    CURRENT.store(index(lang) as u8, Ordering::Relaxed);
}

/// The current UI language.
pub fn current() -> Lang {
    LANGUAGES.get(CURRENT.load(Ordering::Relaxed) as usize).map_or(Lang::En, |l| l.lang)
}

fn index(lang: Lang) -> usize {
    LANGUAGES.iter().position(|l| l.lang == lang).unwrap_or(0)
}

fn parse(json: &str) -> HashMap<String, String> {
    serde_json::from_str(json).expect("language file must be a flat JSON object of strings")
}

fn table(lang: Lang) -> &'static HashMap<String, String> {
    static TABLES: OnceLock<Vec<HashMap<String, String>>> = OnceLock::new();
    &TABLES.get_or_init(|| LANGUAGES.iter().map(|l| parse(l.json)).collect())[index(lang)]
}

fn lookup_in<'a>(primary: &'a HashMap<String, String>, fallback: &'a HashMap<String, String>, key: &'a str) -> &'a str {
    primary.get(key).or_else(|| fallback.get(key)).map_or(key, String::as_str)
}

/// Text for `key` in `lang` (English, then the key itself as fallback).
pub fn lookup(lang: Lang, key: &'static str) -> &'static str {
    lookup_in(table(lang), table(Lang::En), key)
}

/// Text for `key` in the current language.
pub fn tr(key: &'static str) -> &'static str {
    lookup(current(), key)
}

/// Text for `key` in the current language with `{name}` placeholders filled.
pub fn trf(key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    fill(tr(key), args)
}

/// Like [`trf`], but for an explicit language (tests, English log output).
pub fn trf_in(lang: Lang, key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    fill(lookup(lang, key), args)
}

fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    args.iter().fold(text.to_string(), |acc, (name, value)| acc.replace(&format!("{{{name}}}"), &value.to_string()))
}

/// Placeholder names used in a text (for consistency checks).
#[cfg_attr(not(test), allow(dead_code))]
fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split('{').skip(1).filter_map(|s| s.split_once('}').map(|(name, _)| name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    }

    #[test]
    fn system_lang_precedence() {
        // LC_ALL wins over LC_MESSAGES wins over LANG; empty values are skipped.
        assert_eq!(system_lang(env(&[("LC_ALL", "de_DE.UTF-8"), ("LANG", "en_US.UTF-8")])), Lang::De);
        assert_eq!(system_lang(env(&[("LC_ALL", "en_US.UTF-8"), ("LANG", "de_DE.UTF-8")])), Lang::En);
        assert_eq!(system_lang(env(&[("LC_MESSAGES", "de_CH.UTF-8"), ("LANG", "en_GB.UTF-8")])), Lang::De);
        assert_eq!(system_lang(env(&[("LC_ALL", ""), ("LANG", "de_DE.UTF-8")])), Lang::De);
    }

    #[test]
    fn system_lang_german_variants() {
        for v in ["de", "de_DE", "de_AT.UTF-8", "de_CH.utf8", "de_DE@euro"] {
            assert_eq!(system_lang(env(&[("LANG", v)])), Lang::De, "{v}");
        }
    }

    #[test]
    fn system_lang_defaults_to_english() {
        for v in ["en_US.UTF-8", "fr_FR", "C", "POSIX", "C.UTF-8"] {
            assert_eq!(system_lang(env(&[("LANG", v)])), Lang::En, "{v}");
        }
        assert_eq!(system_lang(env(&[])), Lang::En);
    }

    #[test]
    fn effective_none_means_system() {
        assert_eq!(effective_with(Some(Lang::De), env(&[("LANG", "en_US")])), Lang::De);
        assert_eq!(effective_with(None, env(&[("LANG", "de_AT")])), Lang::De);
    }

    #[test]
    fn de_has_same_keys_as_en() {
        let en: BTreeSet<_> = table(Lang::En).keys().collect();
        let de: BTreeSet<_> = table(Lang::De).keys().collect();
        assert_eq!(en.difference(&de).collect::<Vec<_>>(), Vec::<&&String>::new(), "missing in de.json");
        assert_eq!(de.difference(&en).collect::<Vec<_>>(), Vec::<&&String>::new(), "only in de.json");
    }

    #[test]
    fn placeholders_match() {
        for (key, en) in table(Lang::En) {
            let de = &table(Lang::De)[key];
            assert_eq!(placeholders(en), placeholders(de), "placeholders differ for {key}");
        }
    }

    #[test]
    fn every_language_is_complete() {
        let en: BTreeSet<_> = table(Lang::En).keys().collect();
        for info in LANGUAGES {
            let t = parse(info.json);
            assert_eq!(t.keys().collect::<BTreeSet<_>>(), en, "{:?}", info.lang);
            for (key, text) in &t {
                assert_eq!(placeholders(text), placeholders(&table(Lang::En)[key]), "{:?} {key}", info.lang);
            }
        }
        assert_eq!(LANGUAGES.iter().map(|l| l.lang).collect::<Vec<_>>(), vec![Lang::En, Lang::De]);
    }

    #[test]
    fn missing_key_falls_back_to_english() {
        let en = parse(r#"{"a": "A en", "b": "B en"}"#);
        let de = parse(r#"{"a": "A de"}"#);
        assert_eq!(lookup_in(&de, &en, "a"), "A de");
        assert_eq!(lookup_in(&de, &en, "b"), "B en");
    }

    #[test]
    fn unknown_key_returns_key() {
        assert_eq!(lookup(Lang::De, "no.such.key"), "no.such.key");
        assert_eq!(lookup(Lang::En, "no.such.key"), "no.such.key");
    }

    #[test]
    fn format_named_placeholders() {
        assert_eq!(fill("Rename {target} to {name}", &[("target", &"FS1"), ("name", &5)]), "Rename FS1 to 5");
        assert_eq!(fill("no args", &[]), "no args");
    }

    /// String-literal keys passed to `tr(`/`trf(`/`*_in(` in the app sources.
    fn used_keys() -> BTreeSet<String> {
        let sources =
            [include_str!("app.rs"), include_str!("artwork.rs"), include_str!("worker.rs"), include_str!("main.rs")];
        let mut keys = BTreeSet::new();
        for src in sources {
            for call in ["tr(\"", "trf(\"", "lookup(lang, \"", "trf_in(lang, \""] {
                for part in src.split(call).skip(1) {
                    if let Some((key, _)) = part.split_once('"') {
                        keys.insert(key.to_string());
                    }
                }
            }
        }
        keys
    }

    #[test]
    fn all_used_keys_exist() {
        let used = used_keys();
        assert!(used.len() > 5, "key scan found too little: {used:?}");
        let missing: Vec<_> = used.iter().filter(|k| !table(Lang::En).contains_key(k.as_str())).collect();
        assert!(missing.is_empty(), "keys used in code but missing in en.json: {missing:?}");
    }

    #[test]
    fn pedal_terms_untranslated() {
        // Fixed pedal terms stay as on the device, also in German.
        for (key, term) in [
            ("toolbar.snapshot", "Snapshot"),
            ("menu.reread", "Preset"),
            ("editor.no_preset", "Preset"),
            ("block.bypass", "Bypass"),
        ] {
            assert!(lookup(Lang::De, key).contains(term), "{key} must keep '{term}'");
        }
    }

    #[test]
    fn switch_language_changes_text() {
        // The only test touching the global language.
        set_lang(Lang::De);
        assert_eq!(tr("settings.title"), "Einstellungen");
        set_lang(Lang::En);
        assert_eq!(tr("settings.title"), "Settings");
    }
}

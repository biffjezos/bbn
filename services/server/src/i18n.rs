// ============================================================
// i18n — translations from i18n/<lang>/*.toml
//
// Layout:   i18n/en/messages.toml, i18n/de/messages.toml, ...
// A language is a folder; every *.toml file in it is merged. Keys are
// written as dotted keys, one message per line:
//
//     favourites.compass.tooltip = "Track distance on the map"
//
// Convention: <page>.<element>.<type>  (type: label, button, tooltip,
// placeholder, title, text, hint, error, notice, option, ...)
//
// Messages may contain {name} placeholders, filled by the caller.
// Missing keys fall back to the default language (en), then to the key.
// ============================================================

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::http::{HeaderMap, header};

pub const DEFAULT_LANG: &str = "en";
pub const LANG_COOKIE: &str = "bbn_lang";

pub type Messages = HashMap<String, String>;

#[derive(Clone, Debug, serde::Serialize)]
pub struct LangInfo {
    pub code: String,
    pub name: String,
}

pub struct I18n {
    /// Own messages of each language, exactly as written in its files.
    own: HashMap<String, Messages>,
    /// Default-language messages with the language's own on top (what is served).
    merged: HashMap<String, Arc<Messages>>,
    available: Vec<LangInfo>,
}

fn valid_lang_code(code: &str) -> bool {
    // "de", "fil", "de-AT", "zh-Hans" — letters/digits and single dashes only (it becomes a folder name)
    !code.is_empty()
        && code.len() <= 12
        && code.split('-').all(|p| !p.is_empty() && p.len() <= 8 && p.chars().all(|c| c.is_ascii_alphanumeric()))
        && code.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

fn flatten(prefix: &str, value: &toml::Value, out: &mut Messages) {
    match value {
        toml::Value::Table(t) => {
            for (k, v) in t {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, v, out);
            }
        }
        toml::Value::String(s) => { out.insert(prefix.to_string(), s.clone()); }
        other => tracing::warn!("i18n: key '{prefix}' is not a string ({}), ignored", other.type_str()),
    }
}

impl I18n {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut own: HashMap<String, Messages> = HashMap::new();
        let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read i18n dir {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() { continue; }
            let Some(code) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            if !valid_lang_code(&code) {
                tracing::warn!("i18n: ignoring folder '{code}' (not a language code)");
                continue;
            }
            let mut files: Vec<_> = std::fs::read_dir(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?
                .flatten().map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "toml"))
                .collect();
            files.sort();
            let mut messages = Messages::new();
            for f in files {
                let text = std::fs::read_to_string(&f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
                let value: toml::Value = text.parse().map_err(|e| format!("{}: {e}", f.display()))?;
                flatten("", &value, &mut messages);
            }
            own.insert(code, messages);
        }
        Self::from_own(own)
    }

    pub fn from_own(own: HashMap<String, Messages>) -> Result<Self, String> {
        let default = own.get(DEFAULT_LANG).ok_or_else(|| format!("i18n: the default language '{DEFAULT_LANG}' is missing"))?.clone();
        let mut merged = HashMap::new();
        let mut available = Vec::new();
        for (code, msgs) in &own {
            let mut all = default.clone();
            all.extend(msgs.iter().map(|(k, v)| (k.clone(), v.clone())));
            let name = msgs.get("meta.language.name").cloned().unwrap_or_else(|| code.clone());
            available.push(LangInfo { code: code.clone(), name });
            merged.insert(code.clone(), Arc::new(all));
        }
        available.sort_by(|a, b| (a.code != DEFAULT_LANG, &a.code).cmp(&(b.code != DEFAULT_LANG, &b.code)));
        Ok(I18n { own, merged, available })
    }

    pub fn available(&self) -> &[LangInfo] { &self.available }
    pub fn codes(&self) -> impl Iterator<Item = &String> { self.own.keys() }
    pub fn own_messages(&self, lang: &str) -> Option<&Messages> { self.own.get(lang) }

    /// Messages to serve for `lang` (default language underneath).
    pub fn messages(&self, lang: &str) -> Option<Arc<Messages>> { self.merged.get(lang).cloned() }

    /// "de-AT" -> "de-AT" if it exists, else "de" if it exists.
    pub fn match_code(&self, wanted: &str) -> Option<String> {
        let wanted = wanted.trim();
        if wanted.is_empty() || !valid_lang_code(wanted) { return None; }
        if let Some(c) = self.merged.keys().find(|c| c.eq_ignore_ascii_case(wanted)) { return Some(c.clone()); }
        let base = wanted.split('-').next().unwrap_or("");
        self.merged.keys().find(|c| c.eq_ignore_ascii_case(base)).cloned()
    }

    /// Language of a request: cookie, then Accept-Language, then the default.
    pub fn resolve(&self, headers: &HeaderMap) -> String {
        if let Some(c) = cookie_value(headers, LANG_COOKIE).and_then(|v| self.match_code(&v)) {
            return c;
        }
        if let Some(h) = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) {
            for tag in accept_language_tags(h) {
                if let Some(c) = self.match_code(&tag) { return c; }
            }
        }
        DEFAULT_LANG.to_string()
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for h in headers.get_all(header::COOKIE) {
        let Ok(s) = h.to_str() else { continue };
        for part in s.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                if k == name { return Some(v.to_string()); }
            }
        }
    }
    None
}

/// Tags of an Accept-Language header, best (highest q) first.
fn accept_language_tags(h: &str) -> Vec<String> {
    let mut v: Vec<(f32, usize, String)> = h.split(',').enumerate().filter_map(|(i, item)| {
        let mut parts = item.trim().split(';');
        let tag = parts.next()?.trim();
        if tag.is_empty() || tag == "*" { return None; }
        let q = parts.find_map(|p| p.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok())).unwrap_or(1.0);
        (q > 0.0).then(|| (q, i, tag.to_string()))
    }).collect();
    v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    v.into_iter().map(|(_, _, t)| t).collect()
}

/// Replaces {name} placeholders. Unknown placeholders are left as they are.
pub fn fill(template: &str, vars: &HashMap<String, tera::Value>) -> String {
    if vars.is_empty() || !template.contains('{') { return template.to_string(); }
    let mut out = template.to_string();
    for (k, v) in vars {
        let val = match v { tera::Value::String(s) => s.clone(), other => other.to_string() };
        out = out.replace(&format!("{{{k}}}"), &val);
    }
    out
}

/// A Tera function `t(key="a.b.c", name=value, ...)` bound to one language.
pub fn tera_function(messages: Arc<Messages>) -> impl tera::Function {
    move |args: &HashMap<String, tera::Value>| -> tera::Result<tera::Value> {
        let key = args.get("key").and_then(|v| v.as_str())
            .ok_or_else(|| tera::Error::msg("t(): the 'key' argument is required"))?;
        let Some(msg) = messages.get(key) else {
            tracing::warn!("i18n: missing key '{key}'");
            return Ok(tera::Value::String(key.to_string()));
        };
        let vars: HashMap<String, tera::Value> = args.iter().filter(|(k, _)| k.as_str() != "key").map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(tera::Value::String(fill(msg, &vars)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tera::Function;

    fn sample() -> I18n {
        let mut en = Messages::new();
        en.insert("meta.language.name".into(), "English".into());
        en.insert("a.b.c".into(), "Hello {name}".into());
        en.insert("only.en".into(), "Only English".into());
        let mut de = Messages::new();
        de.insert("meta.language.name".into(), "Deutsch".into());
        de.insert("a.b.c".into(), "Hallo {name}".into());
        let mut de_at = Messages::new();
        de_at.insert("meta.language.name".into(), "Deutsch (Österreich)".into());
        let mut own = HashMap::new();
        own.insert("en".into(), en);
        own.insert("de".into(), de);
        own.insert("de-AT".into(), de_at);
        I18n::from_own(own).unwrap()
    }

    fn headers(cookie: Option<&str>, accept: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(c) = cookie { h.insert(header::COOKIE, c.parse().unwrap()); }
        if let Some(a) = accept { h.insert(header::ACCEPT_LANGUAGE, a.parse().unwrap()); }
        h
    }

    #[test]
    fn missing_default_language_is_an_error() {
        let mut own = HashMap::new();
        own.insert("de".to_string(), Messages::new());
        assert!(I18n::from_own(own).is_err());
    }

    #[test]
    fn falls_back_to_default_language_messages() {
        let i = sample();
        let de = i.messages("de").unwrap();
        assert_eq!(de["a.b.c"], "Hallo {name}");
        assert_eq!(de["only.en"], "Only English");
    }

    #[test]
    fn available_lists_default_first_with_native_names() {
        let i = sample();
        let a: Vec<_> = i.available().iter().map(|l| (l.code.as_str(), l.name.as_str())).collect();
        assert_eq!(a[0], ("en", "English"));
        assert!(a.contains(&("de", "Deutsch")));
    }

    #[test]
    fn cookie_wins_over_accept_language() {
        let i = sample();
        assert_eq!(i.resolve(&headers(Some("x=1; bbn_lang=de; y=2"), Some("en-US,en;q=0.9"))), "de");
    }

    #[test]
    fn accept_language_uses_q_values_and_base_language() {
        let i = sample();
        assert_eq!(i.resolve(&headers(None, Some("fr;q=0.9, de-CH;q=0.8, en;q=0.1"))), "de");
        assert_eq!(i.resolve(&headers(None, Some("en;q=0.2, de;q=0.9"))), "de");
    }

    #[test]
    fn region_matches_exactly_then_falls_back_to_base() {
        let i = sample();
        assert_eq!(i.match_code("de-AT").as_deref(), Some("de-AT"));
        assert_eq!(i.match_code("de-CH").as_deref(), Some("de"));
        assert_eq!(i.match_code("fr"), None);
    }

    #[test]
    fn unknown_or_hostile_values_fall_back_to_default() {
        let i = sample();
        assert_eq!(i.resolve(&headers(Some("bbn_lang=../../etc"), None)), "en");
        assert_eq!(i.resolve(&headers(Some("bbn_lang=zz"), Some("xx"))), "en");
        assert_eq!(i.resolve(&headers(None, None)), "en");
    }

    #[test]
    fn placeholders_are_filled() {
        let mut vars = HashMap::new();
        vars.insert("name".to_string(), tera::Value::String("Biff".into()));
        vars.insert("n".to_string(), serde_json::json!(5));
        assert_eq!(fill("Hello {name}, {n} left, {other}", &vars), "Hello Biff, 5 left, {other}");
    }

    #[test]
    fn tera_function_returns_the_key_when_missing_and_fills_values() {
        let i = sample();
        let f = tera_function(i.messages("en").unwrap());
        let mut a = HashMap::new();
        a.insert("key".to_string(), tera::Value::String("a.b.c".into()));
        a.insert("name".to_string(), tera::Value::String("Ann".into()));
        assert_eq!(f.call(&a).unwrap(), tera::Value::String("Hello Ann".into()));
        let mut m = HashMap::new();
        m.insert("key".to_string(), tera::Value::String("no.such.key".into()));
        assert_eq!(f.call(&m).unwrap(), tera::Value::String("no.such.key".into()));
    }

    #[test]
    fn flatten_turns_nested_tables_and_dotted_keys_into_the_same_keys() {
        let v: toml::Value = "favourites.compass.tooltip = \"Track\"\n[login.submit]\nbutton = \"Log in\"\n".parse().unwrap();
        let mut out = Messages::new();
        flatten("", &v, &mut out);
        assert_eq!(out["favourites.compass.tooltip"], "Track");
        assert_eq!(out["login.submit.button"], "Log in");
    }
}

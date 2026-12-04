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
    /// Extra browser language tags that select a language, from `meta.language.aliases`
    /// (e.g. "zh-hk, zh-mo" -> yue). Lower case.
    aliases: HashMap<String, String>,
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
        toml::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        other => tracing::warn!("i18n: key '{prefix}' is not a string ({}), ignored", other.type_str()),
    }
}

impl I18n {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut own: HashMap<String, Messages> = HashMap::new();
        let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read i18n dir {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(code) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            if !valid_lang_code(&code) {
                tracing::warn!("i18n: ignoring folder '{code}' (not a language code)");
                continue;
            }
            let mut files: Vec<_> = std::fs::read_dir(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?
                .flatten()
                .map(|e| e.path())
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
        let default = own
            .get(DEFAULT_LANG)
            .ok_or_else(|| format!("i18n: the default language '{DEFAULT_LANG}' is missing"))?
            .clone();
        let mut merged = HashMap::new();
        let mut available = Vec::new();
        let mut aliases = HashMap::new();
        for (code, msgs) in &own {
            if let Some(list) = msgs.get("meta.language.aliases") {
                for a in list.split(',').map(|a| a.trim().to_ascii_lowercase()).filter(|a| !a.is_empty()) {
                    aliases.insert(a, code.clone());
                }
            }
            let mut all = default.clone();
            all.extend(msgs.iter().map(|(k, v)| (k.clone(), v.clone())));
            let name = msgs.get("meta.language.name").cloned().unwrap_or_else(|| code.clone());
            available.push(LangInfo { code: code.clone(), name });
            merged.insert(code.clone(), Arc::new(all));
        }
        available.sort_by(|a, b| (a.code != DEFAULT_LANG, &a.code).cmp(&(b.code != DEFAULT_LANG, &b.code)));
        Ok(I18n { own, merged, available, aliases })
    }

    pub fn available(&self) -> &[LangInfo] {
        &self.available
    }
    pub fn codes(&self) -> impl Iterator<Item = &String> {
        self.own.keys()
    }

    /// Messages to serve for `lang` (default language underneath).
    pub fn messages(&self, lang: &str) -> Option<Arc<Messages>> {
        self.merged.get(lang).cloned()
    }

    /// "de-AT" -> "de-AT" if it exists, else "de" if it exists.
    pub fn match_code(&self, wanted: &str) -> Option<String> {
        let wanted = wanted.trim();
        if wanted.is_empty() || !valid_lang_code(wanted) {
            return None;
        }
        if let Some(c) = self.merged.keys().find(|c| c.eq_ignore_ascii_case(wanted)) {
            return Some(c.clone());
        }
        let base = wanted.split('-').next().unwrap_or("");
        if let Some(c) = self.merged.keys().find(|c| c.eq_ignore_ascii_case(base)) {
            return Some(c.clone());
        }
        // alias: the tag, then the tag with trailing parts dropped (zh-Hant-HK -> zh-hant -> zh)
        let mut tag = wanted.to_ascii_lowercase();
        loop {
            if let Some(c) = self.aliases.get(&tag) {
                return Some(c.clone());
            }
            match tag.rfind('-') {
                Some(i) => tag.truncate(i),
                None => return None,
            }
        }
    }

    /// Language of a request: cookie, then Accept-Language, then the default.
    pub fn resolve(&self, headers: &HeaderMap) -> String {
        if let Some(c) = cookie_value(headers, LANG_COOKIE).and_then(|v| self.match_code(&v)) {
            return c;
        }
        if let Some(h) = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) {
            for tag in accept_language_tags(h) {
                if let Some(c) = self.match_code(&tag) {
                    return c;
                }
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
                if k == name {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Tags of an Accept-Language header, best (highest q) first.
fn accept_language_tags(h: &str) -> Vec<String> {
    let mut v: Vec<(f32, usize, String)> = h
        .split(',')
        .enumerate()
        .filter_map(|(i, item)| {
            let mut parts = item.trim().split(';');
            let tag = parts.next()?.trim();
            if tag.is_empty() || tag == "*" {
                return None;
            }
            let q = parts.find_map(|p| p.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok())).unwrap_or(1.0);
            (q > 0.0).then(|| (q, i, tag.to_string()))
        })
        .collect();
    v.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    v.into_iter().map(|(_, _, t)| t).collect()
}

/// Replaces {name} placeholders. Unknown placeholders are left as they are.
pub fn fill(template: &str, vars: &HashMap<String, tera::Value>) -> String {
    if vars.is_empty() || !template.contains('{') {
        return template.to_string();
    }
    let mut out = template.to_string();
    for (k, v) in vars {
        let val = match v {
            tera::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out = out.replace(&format!("{{{k}}}"), &val);
    }
    out
}

/// A Tera function `t(key="a.b.c", name=value, ...)` bound to one language.
pub fn tera_function(messages: Arc<Messages>) -> impl tera::Function {
    move |args: &HashMap<String, tera::Value>| -> tera::Result<tera::Value> {
        let key = args
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| tera::Error::msg("t(): the 'key' argument is required"))?;
        let Some(msg) = messages.get(key) else {
            tracing::warn!("i18n: missing key '{key}'");
            return Ok(tera::Value::String(key.to_string()));
        };
        let vars: HashMap<String, tera::Value> =
            args.iter().filter(|(k, _)| k.as_str() != "key").map(|(k, v)| (k.clone(), v.clone())).collect();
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
        if let Some(c) = cookie {
            h.insert(header::COOKIE, c.parse().unwrap());
        }
        if let Some(a) = accept {
            h.insert(header::ACCEPT_LANGUAGE, a.parse().unwrap());
        }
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
    fn aliases_select_a_language_for_other_region_tags() {
        let mut own = HashMap::new();
        own.insert("en".to_string(), Messages::new());
        let mut yue = Messages::new();
        yue.insert("meta.language.name".into(), "廣東話".into());
        yue.insert("meta.language.aliases".into(), "zh-HK, zh-mo , yue-hk".into());
        own.insert("yue".to_string(), yue);
        let i = I18n::from_own(own).unwrap();
        assert_eq!(i.match_code("zh-HK").as_deref(), Some("yue"));
        assert_eq!(i.match_code("zh-Hant-HK").as_deref(), None); // not listed, and "zh-hant" is not an alias
        assert_eq!(i.match_code("zh-MO").as_deref(), Some("yue"));
        assert_eq!(i.match_code("yue-HK").as_deref(), Some("yue")); // also base-language match
        assert_eq!(i.match_code("zh-TW"), None);
        assert_eq!(i.resolve(&headers(None, Some("zh-HK,zh;q=0.9,en;q=0.8"))), "yue");
        assert_eq!(i.resolve(&headers(None, Some("zh-TW,zh;q=0.9,en;q=0.8"))), "en");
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
        let v: toml::Value =
            "favourites.compass.tooltip = \"Track\"\n[login.submit]\nbutton = \"Log in\"\n".parse().unwrap();
        let mut out = Messages::new();
        flatten("", &v, &mut out);
        assert_eq!(out["favourites.compass.tooltip"], "Track");
        assert_eq!(out["login.submit.button"], "Log in");
    }
}

// Coverage: every key used in a template or script must exist in i18n/en, and
// all keys must follow <page>.<element>.<type> (lower-case, digits, underscores).
#[cfg(test)]
mod coverage {
    use super::*;
    use std::path::{Path, PathBuf};

    fn repo(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
    }

    fn walk(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, ext, out);
            } else if p.extension().is_some_and(|x| x == ext) {
                out.push(p);
            }
        }
    }

    fn valid_key(k: &str) -> bool {
        let parts: Vec<&str> = k.split('.').collect();
        parts.len() >= 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
    }

    /// Text after each `needle`, up to the next quote of the same kind that opened the key.
    fn keys_after(text: &str, needle: &str, require_boundary: bool, out: &mut Vec<String>) {
        let mut from = 0;
        while let Some(i) = text[from..].find(needle) {
            let at = from + i;
            from = at + needle.len();
            if require_boundary {
                let prev = text[..at].chars().next_back();
                if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '.') {
                    continue;
                }
            }
            let rest = &text[from..];
            let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            if let Some(end) = rest[1..].find(q) {
                out.push(rest[1..1 + end].to_string());
            }
        }
    }

    fn used_in_templates() -> Vec<(String, String)> {
        let mut files = Vec::new();
        walk(&repo("templates"), "html", &mut files);
        let mut used = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            let mut keys = Vec::new();
            for needle in ["t(key=", "t(key =", "t( key="] {
                keys_after(&text, needle, true, &mut keys);
            }
            for k in keys {
                used.push((k, f.display().to_string()));
            }
        }
        used
    }

    fn used_in_scripts() -> Vec<(String, String)> {
        let mut files = Vec::new();
        walk(&repo("../../ui/scripts"), "js", &mut files);
        let mut used = Vec::new();
        for f in files {
            let name = f.display().to_string();
            if name.ends_with("lib/i18n.js") || name.contains("opaque-client") {
                continue;
            }
            let text = std::fs::read_to_string(&f).unwrap();
            let mut keys = Vec::new();
            for needle in ["t(", "bbnT("] {
                keys_after(&text, needle, true, &mut keys);
            }
            for k in keys {
                used.push((k, name.clone()));
            }
        }
        used
    }

    fn load_en_files() -> Vec<(String, Messages)> {
        let mut files = Vec::new();
        walk(&repo("../../i18n/en"), "toml", &mut files);
        files.sort();
        files
            .into_iter()
            .map(|f| {
                let v: toml::Value =
                    std::fs::read_to_string(&f).unwrap().parse().unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                let mut m = Messages::new();
                flatten("", &v, &mut m);
                (f.display().to_string(), m)
            })
            .collect()
    }

    // ── One password rule ────────────────────────────────────────────────────────────────
    // The server defines PASSWORD_MIN_LENGTH once (the browser enforces it: passwords never reach the
    // server). This test fails if a password feature starts using a rule of its own.

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn password_rules_have_one_source() {
        let mut problems: Vec<String> = Vec::new();

        // 1. Templates: every new-password input takes its minlength from the server's value, and no
        //    password input carries a hand-written number.
        let mut templates = Vec::new();
        walk(&repo("templates"), "html", &mut templates);
        assert!(!templates.is_empty(), "no templates found: the password check would pass without checking anything");
        let mut password_inputs = 0;
        for f in &templates {
            let text = read(f);
            for (i, _) in text.match_indices("<input") {
                let end = text[i..].find("/>").map_or(text.len(), |j| i + j);
                let el = &text[i..end];
                if !el.contains("type=\"password\"") {
                    continue;
                }
                password_inputs += 1;
                if el.contains("autocomplete=\"new-password\"") && !el.contains("minlength=\"{{ password_min }}\"") {
                    problems.push(format!(
                        "{}: a new-password input must use minlength=\"{{{{ password_min }}}}\"",
                        f.display()
                    ));
                }
                if let Some(k) = el.find("minlength=\"") {
                    if el[k + 11..].starts_with(|c: char| c.is_ascii_digit()) {
                        problems.push(format!("{}: hand-written minlength on a password input", f.display()));
                    }
                }
            }
        }

        assert!(password_inputs >= 3, "expected the login, register and lock password inputs, found {password_inputs}");

        // 2. Scripts: new-password inputs only in files that use the policy module; passwords are only
        //    registered through OpaqueClient.registerStart (called from api.js), and that function
        //    validates.
        let mut scripts = Vec::new();
        walk(&repo("../../ui/scripts"), "js", &mut scripts);
        assert!(scripts.len() > 5, "no scripts found: the password check would pass without checking anything");
        for f in &scripts {
            let name = f.display().to_string();
            if name.contains("/opaque-client/") {
                continue;
            } // generated browser client
            let text = read(f);
            if text.contains("autocomplete=\"new-password\"")
                && !(text.contains("password-policy.js")
                    && text.contains("PASSWORD_MIN_LENGTH")
                    && text.contains("validateNewPassword("))
            {
                problems.push(format!("{name}: builds a new-password input without using lib/password-policy.js"));
            }
            let is_bridge = name.ends_with("lib/opaque-client.js");
            if text.contains("registerStart(") && !is_bridge && !name.ends_with("lib/api.js") {
                problems.push(format!("{name}: registers a password directly; go through lib/api.js"));
            }
            if is_bridge {
                let start = text.find("async registerStart(").expect("OpaqueClient.registerStart exists");
                let body = &text[start..text[start..].find("\n  },").map_or(text.len(), |j| start + j)];
                if !body.contains("validateNewPassword(") {
                    problems.push(format!("{name}: registerStart must call validateNewPassword()"));
                }
            }
        }

        // 3. Messages: the number comes from {min}, in every language.
        let root = repo("../../i18n");
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let code = entry.file_name().to_string_lossy().to_string();
            let mut files = Vec::new();
            walk(&dir, "toml", &mut files);
            let mut m = Messages::new();
            for f in files {
                let v: toml::Value = read(&f).parse().unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                flatten("", &v, &mut m);
            }
            for key in ["register.password.placeholder", "profile.new_password.placeholder", "password.too_short.error"]
            {
                match m.get(key) {
                    Some(text) if text.contains("{min}") => {}
                    Some(_) => problems.push(format!("{code}: {key} must contain {{min}}, not a fixed number")),
                    None if code == DEFAULT_LANG => problems.push(format!("{code}: {key} is missing")),
                    None => {} // falls back to English
                }
            }
        }

        assert!(problems.is_empty(), "password rule is not defined in one place:\n  {}", problems.join("\n  "));
    }

    #[test]
    fn every_used_key_exists_in_english() {
        let en: Messages = load_en_files().into_iter().flat_map(|(_, m)| m).collect();
        let mut missing: Vec<String> = Vec::new();
        for (k, file) in used_in_templates().into_iter().chain(used_in_scripts()) {
            // keys that are built at run time (t('a.' + x)) end up here without a closing quote: skipped
            if !valid_key(&k) {
                missing.push(format!("{k}  (invalid key format, in {file})"));
                continue;
            }
            if !en.contains_key(&k) {
                missing.push(format!("{k}  (in {file})"));
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "keys used but not defined in i18n/en:\n  {}", missing.join("\n  "));
    }

    fn placeholders(text: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut rest = text;
        while let Some(i) = rest.find('{') {
            let after = &rest[i + 1..];
            if let Some(j) = after.find('}') {
                let name = &after[..j];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    v.push(name.to_string());
                }
                rest = &after[j + 1..];
            } else {
                break;
            }
        }
        v.sort();
        v.dedup();
        v
    }

    /// The HTML tags of a message, in order, e.g. ["<span class=\"accent-pink\">", "</span>"].
    fn tags(text: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut rest = text;
        while let Some(i) = rest.find('<') {
            let after = &rest[i..];
            let looks_like_tag = after[1..].chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
            match after.find('>') {
                Some(j) if looks_like_tag => {
                    v.push(after[..=j].to_string());
                    rest = &after[j + 1..];
                }
                _ => rest = &after[1..],
            }
        }
        v
    }

    #[test]
    fn other_languages_keep_the_html_tags_of_english() {
        let en: Messages = load_en_files().into_iter().flat_map(|(_, m)| m).collect();
        let root = repo("../../i18n");
        let mut problems = Vec::new();
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let dir = entry.path();
            let code = entry.file_name().to_string_lossy().to_string();
            if !dir.is_dir() || code == DEFAULT_LANG {
                continue;
            }
            let mut files = Vec::new();
            walk(&dir, "toml", &mut files);
            for f in files {
                let v: toml::Value =
                    std::fs::read_to_string(&f).unwrap().parse().unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                let mut m = Messages::new();
                flatten("", &v, &mut m);
                for (k, text) in m {
                    if let Some(base) = en.get(&k) {
                        if tags(base) != tags(&text) {
                            problems.push(format!(
                                "{code}: {k} has other HTML tags than English: {:?} vs {:?}",
                                tags(&text),
                                tags(base)
                            ));
                        }
                    }
                }
            }
        }
        problems.sort();
        assert!(problems.is_empty(), "\n  {}", problems.join("\n  "));
    }

    #[test]
    fn tag_scanner() {
        assert_eq!(tags("a <b>c</b> 1 < 2 <i class=\"x\">d"), vec!["<b>", "</b>", "<i class=\"x\">"]);
    }

    #[test]
    fn other_languages_only_use_known_keys_and_the_same_placeholders() {
        let en: Messages = load_en_files().into_iter().flat_map(|(_, m)| m).collect();
        let root = repo("../../i18n");
        let mut problems = Vec::new();
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let dir = entry.path();
            let code = entry.file_name().to_string_lossy().to_string();
            if !dir.is_dir() || code == DEFAULT_LANG {
                continue;
            }
            let mut files = Vec::new();
            walk(&dir, "toml", &mut files);
            for f in files {
                let v: toml::Value =
                    std::fs::read_to_string(&f).unwrap().parse().unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                let mut m = Messages::new();
                flatten("", &v, &mut m);
                for (k, text) in m {
                    match en.get(&k) {
                        // language-specific settings that English does not need
                        None if k == "meta.language.aliases" => {}
                        None => problems.push(format!("{code}: unknown key {k}")),
                        Some(base) if placeholders(base) != placeholders(&text) => {
                            problems.push(format!("{code}: {k} has other {{placeholders}} than English"))
                        }
                        _ => {}
                    }
                }
            }
        }
        problems.sort();
        assert!(problems.is_empty(), "\n  {}", problems.join("\n  "));
    }

    #[test]
    fn placeholder_scanner() {
        assert_eq!(placeholders("a {max} b {name} {max} {x y} {}"), vec!["max", "name"]);
    }

    #[test]
    fn english_keys_follow_the_convention_and_are_defined_once() {
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut problems = Vec::new();
        for (file, msgs) in load_en_files() {
            for (k, v) in msgs {
                if !valid_key(&k) {
                    problems.push(format!("{k}: key does not follow <page>.<element>.<type> ({file})"));
                }
                if v.trim().is_empty() {
                    problems.push(format!("{k}: empty message ({file})"));
                }
                if let Some(other) = seen.insert(k.clone(), file.clone()) {
                    problems.push(format!("{k}: defined in both {other} and {file}"));
                }
            }
        }
        problems.sort();
        assert!(problems.is_empty(), "\n  {}", problems.join("\n  "));
    }
}

//! The port's own settings for a run (`docs/port-settings.md`): what a port
//! changes outside the game's settings menu (VRAM budget, texture cache,
//! upscaler, render threads...). Two runs with the same game settings can run
//! under very different port settings; this records them and fingerprints
//! them as `port_cfg#...`, next to the game settings' `cfg#...`.
//!
//! Sources, in order: a manifest the port publishes (`port.json`), else the
//! values of the environment variables the known ports read. Values that look
//! like a path, a user name or a secret never reach the run documents.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::report::sha256_hex;

/// The known ports: their name, the start of their executable's name, and
/// the prefixes of the environment variables they read.
pub const PORTS: &[(&str, &str, &[&str])] = &[
    ("victory", "victory", &["VICTORY_"]),
    ("kelvaroq", "kelvaroq", &["KELVAROQ_"]),
    ("vodka", "vodka", &["VODKA_", "LARP_"]),
    ("larp", "larp", &["LARP_"]),
    ("minixs", "minixs", &["LARP_"]),
    ("xel", "xel", &["XEL_"]),
];
/// The manifest's schema version this build reads.
pub const MANIFEST_SCHEMA_VERSION: u64 = 1;
/// The comparison verdict when two sides' port settings differ.
pub const MISMATCH: &str = "PORT SETTINGS MISMATCH";
/// Versioned domain of the fingerprint's hashed text.
const FINGERPRINT_DOMAIN: &str = "virage.port_settings.v1\n";
const MAX_SETTINGS: usize = 256;
const MAX_VALUE_CHARS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The port published `port.json`.
    Manifest,
    /// Read from the port's environment variables (none set: its defaults).
    Environment,
    /// Nothing known.
    Unknown,
}

impl Source {
    pub fn key(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Environment => "environment",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortSettings {
    pub source: Source,
    pub port: Option<String>,
    pub version: Option<String>,
    pub commit: Option<String>,
    /// Comparable settings: hashed into `port_cfg#`.
    pub settings: BTreeMap<String, String>,
    /// Informational fields from the manifest (build id, live budgets...):
    /// recorded, never hashed.
    pub info: BTreeMap<String, String>,
}

impl Default for PortSettings {
    fn default() -> Self {
        Self {
            source: Source::Unknown,
            port: None,
            version: None,
            commit: None,
            settings: BTreeMap::new(),
            info: BTreeMap::new(),
        }
    }
}

/// The port named by an executable's file name (`vodka.exe`, `kelvaroq-engine.exe`),
/// `None` for another program. The name is only matched, never recorded.
pub fn port_of_executable(file_name: &str) -> Option<&'static str> {
    let n = file_name.to_ascii_lowercase();
    PORTS.iter().find(|(_, exe, _)| n.starts_with(exe)).map(|(name, _, _)| *name)
}

fn prefixes_of(port: &str) -> &'static [&'static str] {
    PORTS.iter().find(|(name, _, _)| *name == port).map_or(&[], |(_, _, p)| p)
}

/// A variable that names a file or folder, loads code, identifies the user or
/// the machine, or holds a secret: left out entirely.
fn excluded_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    const WORDS: &[&str] = &[
        "DIR", "DIRS", "PATH", "PATHS", "FILE", "FILES", "DLL", "DLLS", "MODS", "LOG", "LOGS", "ROOT", "FOLDER",
        "TOKEN", "TOKENS", "SECRET", "SECRETS", "PASSWORD", "PASSWORDS", "PASSWD", "KEY", "KEYS", "COOKIE",
        "COOKIES", "SESSION", "ACCOUNT", "EMAIL", "LICENSE", "LICENCE", "PROFILE", "HOME", "HOST", "HOSTNAME",
        "PROXY", "SAVE", "SAVES", "TARGET", "PROCESS", "PID", "URL", "ADDR", "ADDRESS",
    ];
    n.split('_').any(|part| {
        WORDS.contains(&part)
            || ["AUTH", "USER", "PASS", "SECRET", "TOKEN", "CRED"].iter().any(|w| part.starts_with(w))
    })
}

/// A value safe to record (short, not a path, an address, a user or an
/// environment reference); `None`: the setting is left out.
fn safe_value(value: &str) -> Option<String> {
    let v = value.trim();
    let b = v.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let env_ref = v.matches('%').count() >= 2;
    let looks_unsafe = v.contains('\\')
        || v.contains('/')
        || v.contains('@')
        || v.contains("://")
        || v.starts_with('~')
        || drive
        || env_ref
        || v.chars().count() > MAX_VALUE_CHARS
        || v.chars().any(char::is_control);
    (!looks_unsafe).then(|| v.to_owned())
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Up to `MAX_SETTINGS` entries in key order, whatever the input order.
fn capped(mut m: BTreeMap<String, String>) -> BTreeMap<String, String> {
    while m.len() > MAX_SETTINGS {
        m.pop_last();
    }
    m
}

impl PortSettings {
    /// The settings of `port` (from its executable, [`port_of_executable`])
    /// among `vars` (name, value). A known port with none of its variables
    /// set runs on its defaults: that is recorded too, with no setting.
    /// Without a known port, nothing is recorded.
    pub fn from_environment<I, K, V>(port: Option<&str>, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let Some(port) = port.filter(|p| !prefixes_of(p).is_empty()) else {
            return Self::default();
        };
        let prefixes = prefixes_of(port);
        let mut settings = BTreeMap::new();
        for (k, v) in vars {
            let name = k.as_ref();
            let upper = name.to_ascii_uppercase();
            if !prefixes.iter().any(|p| upper.starts_with(p)) || excluded_name(name) || !valid_key(name) {
                continue;
            }
            if let Some(v) = safe_value(v.as_ref()) {
                settings.insert(upper, v);
            }
        }
        Self { source: Source::Environment, port: Some(port.to_owned()), settings: capped(settings), ..Self::default() }
    }

    /// A port manifest (`port.json`): `{"schema_version": 1, "port", "version",
    /// "commit", "settings": {key: string | number | bool}, "info": {...}}`.
    /// `settings` are compared and fingerprinted; `info` (build ids, live
    /// budgets) is recorded only.
    pub fn from_manifest(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("port.json is not JSON: {e}"))?;
        if v.get("schema_version").and_then(Value::as_u64) != Some(MANIFEST_SCHEMA_VERSION) {
            return Err(format!("port.json: schema_version must be {MANIFEST_SCHEMA_VERSION}"));
        }
        let text_of = |k: &str| v.get(k).and_then(Value::as_str).and_then(safe_value).filter(|s| !s.is_empty());
        let port = text_of("port").ok_or("port.json: `port` (a name) is required")?;
        let Some(map) = v.get("settings").and_then(Value::as_object) else {
            return Err("port.json: `settings` must be an object".into());
        };
        let read = |m: &serde_json::Map<String, Value>| {
            let mut out = BTreeMap::new();
            for (k, val) in m {
                if !valid_key(k) || excluded_name(k) {
                    continue;
                }
                let s = match val {
                    Value::String(s) => safe_value(s),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                };
                if let Some(s) = s {
                    out.insert(k.clone(), s);
                }
            }
            capped(out)
        };
        let info = match v.get("info") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(Value::Object(m)) => read(m),
            Some(_) => return Err("port.json: `info` must be an object".into()),
        };
        Ok(Self {
            source: Source::Manifest,
            port: Some(port),
            version: text_of("version"),
            commit: text_of("commit"),
            settings: read(map),
            info,
        })
    }

    /// `port_cfg#` and 12 hex digits of the SHA-256 of a versioned domain,
    /// the port's name and the sorted `key=value` lines; `None` when unknown.
    pub fn fingerprint(&self) -> Option<String> {
        (self.source != Source::Unknown).then(|| fingerprint_of(self.port.as_deref().unwrap_or(""), &self.settings))
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source.key(),
            "port": self.port,
            "version": self.version,
            "commit": self.commit,
            "settings": self.settings,
            "info": self.info,
            "fingerprint": self.fingerprint(),
        })
    }
}

fn fingerprint_of<'a, I>(port: &str, settings: I) -> String
where
    I: IntoIterator<Item = (&'a String, &'a String)>,
{
    let mut text = format!("{FINGERPRINT_DOMAIN}port={port}\n");
    for (k, v) in settings {
        text += &format!("{k}={v}\n");
    }
    format!("port_cfg#{}", &sha256_hex(text.as_bytes())[..12])
}

/// The fingerprint a recorded `port_settings` member should carry, from its
/// own `port` and `settings` (for the verifier); `None` when unknown.
pub fn expected_fingerprint(p: &Value) -> Option<String> {
    if p.get("source").and_then(Value::as_str).is_none_or(|s| s == "unknown") {
        return None;
    }
    let settings: BTreeMap<String, String> = p
        .get("settings")
        .and_then(Value::as_object)?
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    Some(fingerprint_of(p.get("port").and_then(Value::as_str).unwrap_or(""), &settings))
}

/// A recorded `port_settings` member: its shape (as the schema), and a
/// fingerprint that matches its port and settings.
pub fn check_recorded(p: &Value) -> Result<(), String> {
    let o = p.as_object().ok_or("must be null or an object")?;
    const KEYS: [&str; 7] = ["source", "port", "version", "commit", "settings", "info", "fingerprint"];
    if !o.keys().all(|k| KEYS.contains(&k.as_str())) || !["source", "port", "settings", "fingerprint"].iter().all(|k| o.contains_key(*k)) {
        return Err(format!("members must be among {}", KEYS.join(", ")));
    }
    let source = o["source"].as_str().ok_or("`source` must be a string")?;
    if !["manifest", "environment", "unknown"].contains(&source) {
        return Err("`source` must be manifest, environment or unknown".into());
    }
    for k in ["port", "version", "commit"] {
        if let Some(v) = o.get(k)
            && !(v.is_null() || v.is_string())
        {
            return Err(format!("`{k}` must be null or a string"));
        }
    }
    for k in ["settings", "info"] {
        if let Some(v) = o.get(k)
            && !v.as_object().is_some_and(|m| m.values().all(Value::is_string))
        {
            return Err(format!("`{k}` must be an object of strings"));
        }
    }
    let fp = &o["fingerprint"];
    let expected = expected_fingerprint(p);
    match (fp, &expected) {
        (Value::Null, None) => Ok(()),
        (Value::String(f), Some(e)) if f == e => Ok(()),
        _ => Err(format!(
            "fingerprint {} does not match its settings (expected {})",
            fp.as_str().unwrap_or("null"),
            expected.as_deref().unwrap_or("null")
        )),
    }
}

/// The keys whose values differ between two `port_settings` members of the
/// **same port** (a key set on one side only counts; a port on its defaults
/// has no key). Empty when both are equal, either is unknown, or the ports
/// differ: comparing two ports is not a mismatch (see [`different_ports`]).
pub fn differences(a: &Value, b: &Value) -> Vec<String> {
    let known = |x: &Value| x.get("source").and_then(Value::as_str).is_some_and(|s| s != "unknown");
    if !known(a) || !known(b) || different_ports(a, b).is_some() || a.get("fingerprint") == b.get("fingerprint") {
        return Vec::new();
    }
    let map = |x: &Value| x.get("settings").and_then(Value::as_object).cloned().unwrap_or_default();
    let (ma, mb) = (map(a), map(b));
    let mut keys: Vec<String> = ma.keys().chain(mb.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().filter(|k| ma.get(k) != mb.get(k)).collect()
}

/// The two port names when both sides name a port and they differ.
pub fn different_ports(a: &Value, b: &Value) -> Option<(String, String)> {
    let port = |x: &Value| x.get("port").and_then(Value::as_str).map(str::to_owned);
    match (port(a), port(b)) {
        (Some(x), Some(y)) if x != y => Some((x, y)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(port: &str, vars: &[(&str, &str)]) -> Value {
        PortSettings::from_environment(Some(port), vars.iter().copied()).to_json()
    }

    #[test]
    fn the_port_comes_from_the_executable_and_only_its_variables_count() {
        assert_eq!(port_of_executable("Kelvaroq-Engine.exe"), Some("kelvaroq"));
        assert_eq!(port_of_executable("vodka.exe"), Some("vodka"));
        assert_eq!(port_of_executable("notepad.exe"), None);
        // record.py sets VICTORY_CONTROLS for every port: a Kelvaroq run stays Kelvaroq's.
        let p = PortSettings::from_environment(
            Some("kelvaroq"),
            [("VICTORY_CONTROLS", "keyboard"), ("KELVAROQ_ADAPTER", "default"), ("LARP_X", "1")],
        );
        assert_eq!(p.port.as_deref(), Some("kelvaroq"));
        assert_eq!(p.settings, BTreeMap::from([("KELVAROQ_ADAPTER".to_owned(), "default".to_owned())]));
        assert_eq!(PortSettings::from_environment(None, [("VICTORY_X", "1")]), PortSettings::default());
        assert_eq!(PortSettings::default().fingerprint(), None);
    }

    #[test]
    fn paths_names_and_secrets_never_reach_the_documents() {
        let p = PortSettings::from_environment(
            Some("vodka"),
            [
                ("VODKA_LIGHT_REFRESH", "2"),
                ("VODKA_ASPECT", "21:9"),
                ("LARP_DATA_DIR", r"C:\Users\alice\data"),
                ("LARP_KEYS", ""),
                ("VODKA_USERNAME", "alice"),
                ("VODKA_AUTHTOKEN", "s3cr3t"),
                ("VODKA_SAVE_DATA", r"D:\saves"),
                ("VODKA_LICENSE", "abc-123"),
                ("VODKA_HOSTNAME", "pc1"),
                ("VODKA_TRACE", "%appdata%\\x"),
                ("VODKA_OUT", "d:out"),
                ("VODKA_NOTE", "alice@example.com"),
                ("PATH", r"C:\Windows"),
            ],
        );
        assert_eq!(
            p.settings,
            BTreeMap::from([
                ("VODKA_ASPECT".to_owned(), "21:9".to_owned()),
                ("VODKA_LIGHT_REFRESH".to_owned(), "2".to_owned()),
            ])
        );
        let text = p.to_json().to_string();
        for leak in ["alice", "Users", "s3cr3t", "abc-123", "pc1", "saves", "appdata", "redacted"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
    }

    #[test]
    fn a_port_on_its_defaults_is_known_and_differs_from_an_override() {
        let defaults = env("victory", &[("VICTORY_DATA_DIR", r"C:\x")]);
        assert_eq!(defaults["source"], "environment");
        assert_eq!(defaults["settings"], json!({}));
        let set = env("victory", &[("VICTORY_LIGHT_REFRESH", "2")]);
        assert_eq!(differences(&defaults, &set), vec!["VICTORY_LIGHT_REFRESH"]);
        // A path set on one machine only is left out: no false mismatch.
        assert!(differences(&defaults, &env("victory", &[("VICTORY_SAVE_DATA", r"D:\s")])).is_empty());
    }

    #[test]
    fn two_ports_are_compared_not_mismatched() {
        let a = env("victory", &[("VICTORY_X", "1")]);
        let b = env("vodka", &[("VODKA_X", "1")]);
        assert!(differences(&a, &b).is_empty());
        assert_eq!(different_ports(&a, &b), Some(("victory".to_owned(), "vodka".to_owned())));
    }

    #[test]
    fn a_manifest_splits_compared_settings_from_information() {
        let m = r#"{"schema_version":1,"port":"vodka","version":"0.7.6","commit":"abc123",
            "settings":{"vram_budget_mib":12288,"upscaler":"fsr3","frame_generation":false,
            "trace_path":"C:\\Users\\bob","api_key":"s3cret","nested":{"x":1}},
            "info":{"build_id":"b99f876b","dxgi_budget_mib":15100}}"#;
        let p = PortSettings::from_manifest(m).unwrap();
        assert_eq!(p.source, Source::Manifest);
        assert_eq!(p.settings.len(), 3, "{:?}", p.settings);
        assert_eq!(p.info["build_id"], "b99f876b");
        let mut other = p.clone();
        other.info.insert("dxgi_budget_mib".into(), "14000".into());
        assert_eq!(p.fingerprint(), other.fingerprint(), "info is never hashed");
        let f = p.fingerprint().unwrap();
        assert!(f.starts_with("port_cfg#") && f.len() == 9 + 12, "{f}");
        assert!(check_recorded(&p.to_json()).is_ok());
        for bad in [
            r#"{"schema_version":2,"port":"x","settings":{}}"#,
            r#"{"schema_version":1,"settings":{}}"#,
            r#"{"schema_version":1,"port":"","settings":{}}"#,
            r#"{"schema_version":1,"port":"x","settings":{},"info":3}"#,
        ] {
            assert!(PortSettings::from_manifest(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_forged_fingerprint_is_caught() {
        let mut p = env("victory", &[("VICTORY_LIGHT_REFRESH", "2")]);
        assert!(check_recorded(&p).is_ok());
        p["settings"]["VICTORY_LIGHT_REFRESH"] = json!("1");
        assert!(check_recorded(&p).is_err());
        assert!(check_recorded(&PortSettings::default().to_json()).is_ok());
        assert!(check_recorded(&json!("garbage")).is_err());
    }

    #[test]
    fn settings_are_capped_in_key_order() {
        let vars: Vec<(String, String)> = (0..300).rev().map(|i| (format!("VICTORY_S{i:03}"), "1".to_owned())).collect();
        let p = PortSettings::from_environment(Some("victory"), vars);
        assert_eq!(p.settings.len(), MAX_SETTINGS);
        assert!(p.settings.contains_key("VICTORY_S000") && !p.settings.contains_key("VICTORY_S299"));
    }
}

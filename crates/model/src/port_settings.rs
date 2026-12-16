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

/// Prefixes of the environment variables the known ports read.
pub const PORT_PREFIXES: &[&str] = &["VICTORY_", "KELVAROQ_", "LARP_", "VODKA_"];
/// The manifest's schema version this build reads.
pub const MANIFEST_SCHEMA_VERSION: u64 = 1;
/// The comparison verdict when two sides' port settings differ.
pub const MISMATCH: &str = "PORT SETTINGS MISMATCH";
const MAX_SETTINGS: usize = 256;
const MAX_VALUE_CHARS: usize = 64;
const REDACTED: &str = "<redacted>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The port published `port.json`.
    Manifest,
    /// Read from the port's environment variables.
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
    pub settings: BTreeMap<String, String>,
}

impl Default for PortSettings {
    fn default() -> Self {
        Self { source: Source::Unknown, port: None, version: None, commit: None, settings: BTreeMap::new() }
    }
}

/// A variable that names a file or folder, loads code, or holds a secret:
/// left out entirely (its value is never a rendering setting).
fn excluded_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    ["DIR", "PATH", "FILE", "DLL", "DLLS", "MODS", "LOG", "CACHE_DIR"]
        .iter()
        .any(|w| n.ends_with(&format!("_{w}")))
        || ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "KEY", "AUTH", "COOKIE", "SESSION", "USER", "ACCOUNT", "EMAIL"]
            .iter()
            .any(|w| n.split('_').any(|part| part == *w))
}

/// A value safe to record: short, and not a path, an address or a user name.
fn safe_value(value: &str) -> String {
    let v = value.trim();
    let looks_like_path = v.contains('\\')
        || v.contains('/')
        || v.contains(':')
        || v.contains('@')
        || v.starts_with('~')
        || v.contains("%USERPROFILE%");
    if looks_like_path || v.chars().count() > MAX_VALUE_CHARS || v.chars().any(char::is_control) {
        REDACTED.to_owned()
    } else {
        v.to_owned()
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

impl PortSettings {
    /// The variables of the known ports among `vars` (name, value), with
    /// their values made safe.
    pub fn from_environment<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut settings = BTreeMap::new();
        for (k, v) in vars {
            let name = k.as_ref();
            let upper = name.to_ascii_uppercase();
            if !PORT_PREFIXES.iter().any(|p| upper.starts_with(p)) || excluded_name(name) || !valid_key(name) {
                continue;
            }
            if settings.len() < MAX_SETTINGS {
                settings.insert(upper, safe_value(v.as_ref()));
            }
        }
        if settings.is_empty() {
            return Self::default();
        }
        let port = PORT_PREFIXES
            .iter()
            .find(|p| settings.keys().any(|k| k.starts_with(*p)))
            .map(|p| p.trim_end_matches('_').to_ascii_lowercase());
        Self { source: Source::Environment, port, version: None, commit: None, settings }
    }

    /// A port manifest (`port.json`): `{"schema_version": 1, "port", "version",
    /// "commit", "settings": {key: string | number | bool}}`.
    pub fn from_manifest(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("port.json is not JSON: {e}"))?;
        if v.get("schema_version").and_then(Value::as_u64) != Some(MANIFEST_SCHEMA_VERSION) {
            return Err(format!("port.json: schema_version must be {MANIFEST_SCHEMA_VERSION}"));
        }
        let text_of = |k: &str| v.get(k).and_then(Value::as_str).map(safe_value);
        let port = text_of("port").ok_or("port.json: `port` (a name) is required")?;
        let Some(map) = v.get("settings").and_then(Value::as_object) else {
            return Err("port.json: `settings` must be an object".into());
        };
        let mut settings = BTreeMap::new();
        for (k, val) in map.iter().take(MAX_SETTINGS) {
            if !valid_key(k) || excluded_name(k) {
                continue;
            }
            let s = match val {
                Value::String(s) => safe_value(s),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            settings.insert(k.clone(), s);
        }
        Ok(Self {
            source: Source::Manifest,
            port: Some(port),
            version: text_of("version"),
            commit: text_of("commit"),
            settings,
        })
    }

    /// `port_cfg#` and 12 hex digits of the SHA-256 of the sorted
    /// `key=value` lines, with the port's name first; `None` when unknown.
    pub fn fingerprint(&self) -> Option<String> {
        if self.source == Source::Unknown {
            return None;
        }
        let mut text = format!("port={}\n", self.port.as_deref().unwrap_or(""));
        for (k, v) in &self.settings {
            text += &format!("{k}={v}\n");
        }
        Some(format!("port_cfg#{}", &sha256_hex(text.as_bytes())[..12]))
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source.key(),
            "port": self.port,
            "version": self.version,
            "commit": self.commit,
            "settings": self.settings,
            "fingerprint": self.fingerprint(),
        })
    }
}

/// The keys whose values differ between two `port_settings` members (a key
/// present on one side only counts). Empty when both are equal or either is
/// missing or unknown.
pub fn differences(a: &Value, b: &Value) -> Vec<String> {
    let known = |x: &Value| x.get("source").and_then(Value::as_str).is_some_and(|s| s != "unknown");
    if !known(a) || !known(b) || a.get("fingerprint") == b.get("fingerprint") {
        return Vec::new();
    }
    let map = |x: &Value| x.get("settings").and_then(Value::as_object).cloned().unwrap_or_default();
    let (ma, mb) = (map(a), map(b));
    let mut keys: Vec<String> = ma.keys().chain(mb.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    let mut diff: Vec<String> = keys.into_iter().filter(|k| ma.get(k) != mb.get(k)).collect();
    if a.get("port") != b.get("port") {
        diff.insert(0, "port".to_owned());
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_keeps_port_settings_and_drops_paths_and_secrets() {
        let p = PortSettings::from_environment([
            ("VICTORY_LIGHT_REFRESH", "2"),
            ("VICTORY_DATA_DIR", r"C:\Users\alice\data"),
            ("VICTORY_LOAD_DLLS", "x.dll"),
            ("VICTORY_API_TOKEN", "abc"),
            ("VICTORY_SHADER_CACHE", r"D:\cache"),
            ("VICTORY_NOTE", "alice@example.com"),
            ("PATH", "C:\\Windows"),
            ("HOME_PORT", "1"),
        ]);
        assert_eq!(p.source, Source::Environment);
        assert_eq!(p.port.as_deref(), Some("victory"));
        assert_eq!(
            p.settings,
            BTreeMap::from([
                ("VICTORY_LIGHT_REFRESH".to_owned(), "2".to_owned()),
                ("VICTORY_NOTE".to_owned(), REDACTED.to_owned()),
                ("VICTORY_SHADER_CACHE".to_owned(), REDACTED.to_owned()),
            ])
        );
        let text = p.to_json().to_string();
        for leak in ["alice", "Users", "abc", "x.dll", "D:"] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        assert_eq!(PortSettings::from_environment([("PATH", "x")]), PortSettings::default());
        assert_eq!(PortSettings::default().fingerprint(), None);
    }

    #[test]
    fn a_manifest_is_read_and_fingerprinted() {
        let m = r#"{"schema_version":1,"port":"vodka","version":"0.7.6","commit":"abc123",
            "settings":{"vram_budget_mib":12288,"upscaler":"fsr3","frame_generation":false,
            "trace_path":"C:\\Users\\bob","api_key":"s3cret","nested":{"x":1}}}"#;
        let p = PortSettings::from_manifest(m).unwrap();
        assert_eq!(p.source, Source::Manifest);
        assert_eq!(p.version.as_deref(), Some("0.7.6"));
        assert_eq!(p.settings.len(), 3, "{:?}", p.settings);
        assert_eq!(p.settings["vram_budget_mib"], "12288");
        assert_eq!(p.settings["frame_generation"], "false");
        let f = p.fingerprint().unwrap();
        assert!(f.starts_with("port_cfg#") && f.len() == 9 + 12, "{f}");
        assert!(PortSettings::from_manifest(r#"{"schema_version":2,"port":"x","settings":{}}"#).is_err());
        assert!(PortSettings::from_manifest(r#"{"schema_version":1,"settings":{}}"#).is_err());
    }

    #[test]
    fn differences_name_the_keys_that_differ() {
        let a = PortSettings::from_environment([("VICTORY_LIGHT_REFRESH", "1"), ("VICTORY_X", "a")]).to_json();
        let b = PortSettings::from_environment([("VICTORY_LIGHT_REFRESH", "2"), ("VICTORY_X", "a")]).to_json();
        assert_ne!(a["fingerprint"], b["fingerprint"]);
        assert_eq!(differences(&a, &b), vec!["VICTORY_LIGHT_REFRESH"]);
        assert!(differences(&a, &a).is_empty());
        assert!(differences(&a, &PortSettings::default().to_json()).is_empty());
        assert!(differences(&a, &Value::Null).is_empty());
    }
}

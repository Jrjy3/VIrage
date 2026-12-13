// SPDX-License-Identifier: GPL-3.0-or-later
//! Privacy of everything BenchFlight writes: the log, the run and series
//! documents and their text forms.
//!
//! The documents hold numbers, fixed schema words and file names only.
//! Free text (notes, reasons) can still quote a path, and a Windows profile
//! path (`C:\Users\<name>\...`) carries the account name. Every such text
//! passes [`redact_user_paths`]; [`redact_json`] applies it to a whole
//! document before it is hashed, and the verifier rejects a document in
//! which [`profile_paths_in`] still finds one.

use std::borrow::Cow;

use serde_json::Value;

/// What replaces the account folder of a profile path.
pub const USER_PLACEHOLDER: &str = "<user>";

/// Replaces the account folder of Windows profile paths (`X:\Users\<name>`,
/// any case, either slash) with `<user>`. The name ends at the next path
/// separator, quote, `<`, `>`, `|` or line break; a name followed by text
/// without a separator is cut generously (over-redaction is the safe side).
/// Returns the input unchanged (borrowed) when there is nothing to redact.
pub fn redact_user_paths(s: &str) -> Cow<'_, str> {
    const KEY_LEN: usize = r":\users\".len();
    let b = s.as_bytes();
    let is_sep = |c: u8| c == b'\\' || c == b'/';
    let mut out = String::new();
    let (mut copied, mut i) = (0, 0);
    while i + KEY_LEN <= b.len() {
        let hit = b[i] == b':' && is_sep(b[i + 1]) && b[i + 2..i + 7].eq_ignore_ascii_case(b"users") && is_sep(b[i + 7]);
        if !hit {
            i += 1;
            continue;
        }
        let name_start = i + KEY_LEN;
        let name_end = b[name_start..]
            .iter()
            .position(|&c| is_sep(c) || matches!(c, b'"' | b'\'' | b'<' | b'>' | b'|' | b'\r' | b'\n'))
            .map_or(b.len(), |n| name_start + n);
        if name_end > name_start {
            // Both ends are ASCII bytes (or the end of the text), so the
            // slices fall on character boundaries.
            out.push_str(&s[copied..name_start]);
            out.push_str(USER_PLACEHOLDER);
            copied = name_end;
        }
        i = name_end.max(i + 1);
    }
    if copied == 0 {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[copied..]);
    Cow::Owned(out)
}

/// Applies [`redact_user_paths`] to every string value of `v` (object keys
/// are fixed schema names and stay as they are). Returns how many strings
/// changed.
pub fn redact_json(v: &mut Value) -> usize {
    match v {
        Value::String(s) => match redact_user_paths(s) {
            Cow::Borrowed(_) => 0,
            Cow::Owned(r) => {
                *s = r;
                1
            }
        },
        Value::Array(a) => a.iter_mut().map(redact_json).sum(),
        Value::Object(o) => o.values_mut().map(redact_json).sum(),
        _ => 0,
    }
}

/// JSON pointers of the string values of `v` that still name a profile path.
pub fn profile_paths_in(v: &Value) -> Vec<String> {
    fn walk(v: &Value, at: &mut String, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                if matches!(redact_user_paths(s), Cow::Owned(_)) {
                    out.push(at.clone());
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    let len = at.len();
                    at.push_str(&format!("/{i}"));
                    walk(x, at, out);
                    at.truncate(len);
                }
            }
            Value::Object(o) => {
                for (k, x) in o {
                    let len = at.len();
                    at.push('/');
                    at.push_str(&k.replace('~', "~0").replace('/', "~1"));
                    walk(x, at, out);
                    at.truncate(len);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut String::new(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profile_paths_lose_the_account_name() {
        let cases = [
            (r"loaded from C:\Users\Alice\Games\GTA6\mods\BenchFlight.asi", r"loaded from C:\Users\<user>\Games\GTA6\mods\BenchFlight.asi"),
            (r"d:/users/bob.smith/x and E:\USERS\Carol Ann\y", r"d:/users/<user>/x and E:\USERS\<user>\y"),
            (r"cannot read 'C:\Users\Dave'", r"cannot read 'C:\Users\<user>'"),
            (r"\\?\C:\Users\Eve\a.flight not found", r"\\?\C:\Users\<user>\a.flight not found"),
            ("C:\\Users\\Zoë\\x", "C:\\Users\\<user>\\x"),
            ("C:\\Users\\Zoë", "C:\\Users\\<user>"),
            // Not a profile path: unchanged.
            (r"I:\1-gta6xbox\GTA6\mods\BenchFlight.asi", r"I:\1-gta6xbox\GTA6\mods\BenchFlight.asi"),
            (r"C:\Users\", r"C:\Users\"),
            (r"C:\Users\<user>\x", r"C:\Users\<user>\x"),
            ("users: 3, cpu 4 %", "users: 3, cpu 4 %"),
            (r"C:\UsersX\a", r"C:\UsersX\a"),
        ];
        for (input, want) in cases {
            assert_eq!(redact_user_paths(input), want, "{input}");
        }
        assert!(matches!(redact_user_paths("plain line"), Cow::Borrowed(_)));
        assert!(matches!(redact_user_paths(r"C:\Users\<user>\x"), Cow::Borrowed(_)));
    }

    #[test]
    fn whole_documents_are_redacted_and_found() {
        let mut doc = json!({
            "notes": [r"C:\Users\Alice\mods\routes\x.flight not found", "player follow ok"],
            "system": { "host_exe": "GTA6.exe", "cpu": "Test CPU" },
            "deep": [[{ "why": "d:/users/bob/x" }]],
            "n": 3,
        });
        let found = profile_paths_in(&doc);
        assert_eq!(found, vec!["/deep/0/0/why".to_owned(), "/notes/0".to_owned()]);
        assert_eq!(redact_json(&mut doc), 2);
        assert!(profile_paths_in(&doc).is_empty());
        assert_eq!(doc["notes"][0], json!(r"C:\Users\<user>\mods\routes\x.flight not found"));
        assert_eq!(doc["notes"][1], json!("player follow ok"));
        assert_eq!(redact_json(&mut doc), 0, "idempotent");
        // Pointer escaping for odd keys.
        let odd = json!({ "a/b~c": r"C:\Users\Q\x" });
        assert_eq!(profile_paths_in(&odd), vec!["/a~1b~0c".to_owned()]);
    }
}

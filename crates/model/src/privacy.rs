// SPDX-License-Identifier: GPL-3.0-or-later
//! Privacy of everything BenchFlight writes: the log, the run and series
//! documents and their text forms.
//!
//! The documents hold numbers, fixed schema words and file names only.
//! Free text (notes, reasons) can still quote a path: an absolute path names
//! the machine's folders, and a Windows profile path (`C:\Users\<name>\...`)
//! the account. Every such text passes [`redact_paths`], which keeps only
//! the last part of each absolute path; [`redact_json`] applies it to a
//! whole document before it is hashed, and the verifier rejects a document
//! in which [`absolute_paths_in`] still finds one ([`profile_paths_in`]
//! names the worst case, an account name). The log uses the same rule.

use std::borrow::Cow;

use serde_json::Value;

/// What replaces the account folder of a profile path.
pub const USER_PLACEHOLDER: &str = "<user>";
/// What replaces the folders of an absolute path.
pub const PATH_PLACEHOLDER: &str = "<path>";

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

/// Applies [`redact_paths`] to every string value of `v` (object keys are
/// fixed schema names and stay as they are). Returns how many strings
/// changed.
pub fn redact_json(v: &mut Value) -> usize {
    match v {
        Value::String(s) => match redact_paths(s) {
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

/// An absolute Windows path starts at byte `i` of `b`: a drive path (`C:\`,
/// `d:/`; the letter is not the end of a longer word, so `https://` is
/// none), a UNC or device path (`\\server\share`, `\\?\C:\`, `\\.\pipe`)
/// or an NT path (`\Device\`, `\??\`). Every such start holds a separator.
fn path_at(b: &[u8], i: usize) -> bool {
    let rest = &b[i..];
    let drive = rest.len() >= 3
        && rest[0].is_ascii_alphabetic()
        && rest[1] == b':'
        && matches!(rest[2], b'\\' | b'/')
        && (i == 0 || !b[i - 1].is_ascii_alphanumeric());
    drive
        || rest.starts_with(br"\\")
        || rest.starts_with(br"\??\")
        || rest.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(br"\device\"))
}

/// True if `s` contains an absolute Windows path (see [`redact_paths`]).
pub fn has_absolute_path(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len()).any(|i| path_at(b, i))
}

/// True when `prefix_with_sep` ends with a Windows profile directory prefix
/// (`:\users\` or `:/users/`, case-insensitive), so whatever follows it in the
/// same path is the account folder name and must not be kept as a "last part".
fn ends_with_users_prefix(prefix_with_sep: &[u8]) -> bool {
    const KEY_LEN: usize = r":\users\".len();
    if prefix_with_sep.len() < KEY_LEN {
        return false;
    }
    let tail = &prefix_with_sep[prefix_with_sep.len() - KEY_LEN..];
    tail[0] == b':'
        && matches!(tail[1], b'\\' | b'/')
        && tail[2..7].eq_ignore_ascii_case(b"users")
        && matches!(tail[7], b'\\' | b'/')
}

/// Replaces the folders of every absolute Windows path in `s` (drive, UNC,
/// device and NT paths) with `<path>`: from the start of the path to its
/// last separator before the path ends at a quote, `<`, `>`, `|`, a line
/// break or the end of the text. `C:\Users\Al\mods\x.flight not found`
/// becomes `<path>\x.flight not found`; a bare profile directory such as
/// `C:\Users\Al` becomes `<path>\<user>` so the account name never survives
/// as the final component; a path followed by more text loses that text up to
/// its last separator too (over-redaction is the safe side). Returns the input
/// unchanged (borrowed) when there is nothing to redact.
pub fn redact_paths(s: &str) -> Cow<'_, str> {
    let b = s.as_bytes();
    let mut out = String::new();
    let (mut copied, mut i, mut any) = (0, 0, false);
    while i < b.len() {
        if !path_at(b, i) {
            i += 1;
            continue;
        }
        let end = b[i..]
            .iter()
            .position(|&c| matches!(c, b'"' | b'\'' | b'<' | b'>' | b'|' | b'\r' | b'\n'))
            .map_or(b.len(), |n| i + n);
        // A path start holds a separator and no end character, so the span
        // has a last separator; all three indices are ASCII bytes (or the
        // end of the text), so the slices fall on character boundaries.
        let last_sep = b[i..end].iter().rposition(|&c| matches!(c, b'\\' | b'/')).map_or(end, |n| i + n);
        out.push_str(&s[copied..i]);
        out.push_str(PATH_PLACEHOLDER);
        if last_sep < end && last_sep + 1 < end && ends_with_users_prefix(&b[i..=last_sep]) {
            // Bare Windows profile path (`X:\Users\<name>`): keep the separator
            // and replace the account name with `<user>` rather than leaking it.
            out.push(b[last_sep] as char);
            out.push_str(USER_PLACEHOLDER);
            copied = end;
        } else {
            copied = last_sep;
        }
        any = true;
        i = end.max(i + 1);
    }
    if !any {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[copied..]);
    Cow::Owned(out)
}

/// JSON pointers of the string values of `v` for which `hit` is true.
fn strings_where(v: &Value, hit: &dyn Fn(&str) -> bool) -> Vec<String> {
    fn walk(v: &Value, hit: &dyn Fn(&str) -> bool, at: &mut String, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                if hit(s) {
                    out.push(at.clone());
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    let len = at.len();
                    at.push_str(&format!("/{i}"));
                    walk(x, hit, at, out);
                    at.truncate(len);
                }
            }
            Value::Object(o) => {
                for (k, x) in o {
                    let len = at.len();
                    at.push('/');
                    at.push_str(&k.replace('~', "~0").replace('/', "~1"));
                    walk(x, hit, at, out);
                    at.truncate(len);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, hit, &mut String::new(), &mut out);
    out
}

/// JSON pointers of the string values of `v` that still name a profile path.
pub fn profile_paths_in(v: &Value) -> Vec<String> {
    strings_where(v, &|s| matches!(redact_user_paths(s), Cow::Owned(_)))
}

/// JSON pointers of the string values of `v` that contain an absolute path
/// ([`has_absolute_path`]).
pub fn absolute_paths_in(v: &Value) -> Vec<String> {
    strings_where(v, &has_absolute_path)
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
            "notes": [r"C:\Users\Alice\mods\routes\x.flight not found", "player follow ok", r"cannot write E:\bench\out"],
            "system": { "host_exe": "GTA6.exe", "cpu": "Test CPU" },
            "deep": [[{ "why": "d:/users/bob/x" }]],
            "n": 3,
        });
        let found = profile_paths_in(&doc);
        assert_eq!(found, vec!["/deep/0/0/why".to_owned(), "/notes/0".to_owned()]);
        assert_eq!(absolute_paths_in(&doc).len(), 3);
        assert_eq!(redact_json(&mut doc), 3);
        assert!(profile_paths_in(&doc).is_empty());
        assert!(absolute_paths_in(&doc).is_empty());
        assert_eq!(doc["notes"][0], json!(r"<path>\x.flight not found"));
        assert_eq!(doc["notes"][1], json!("player follow ok"));
        assert_eq!(doc["notes"][2], json!(r"cannot write <path>\out"));
        assert_eq!(doc["deep"][0][0]["why"], json!("<path>/x"));
        assert_eq!(redact_json(&mut doc), 0, "idempotent");
        // Pointer escaping for odd keys.
        let odd = json!({ "a/b~c": r"C:\Users\Q\x" });
        assert_eq!(profile_paths_in(&odd), vec!["/a~1b~0c".to_owned()]);
    }

    #[test]
    fn absolute_paths_are_found_anywhere_and_ordinary_text_is_not() {
        for s in [
            r"C:\Games\GTA6\mods",
            r"cannot open d:/bench/out",
            r"(E:\x)",
            r"'z:\'",
            r"\\nas\share\results",
            r"\\?\C:\x",
            r"\\.\pipe\x",
            r"\Device\HarddiskVolume3\x",
            r"\??\C:\x",
            r"C:\Users\<user>\x",
        ] {
            assert!(has_absolute_path(s), "{s}");
        }
        for s in [
            "camManager::CommitRenderedFrame",
            "1440p | Render 1706x960 | Base:X | Motion blur: Off",
            "FG:Off (presented 1800 / title 1800)",
            "see https://github.com/fixafail/BenchFlight/releases",
            r"GPU Engine(*)\Utilization Percentage",
            r"routes\city_60s.flight",
            "15:00",
            "a:b",
            "",
        ] {
            assert!(!has_absolute_path(s), "{s}");
        }
        let doc = json!({ "notes": ["ok", r"wrote D:\out"], "system": { "host_exe": "GTA6.exe" }, "x": [[r"\\srv\s"]] });
        assert_eq!(absolute_paths_in(&doc), vec!["/notes/1".to_owned(), "/x/0/0".to_owned()]);
    }

    #[test]
    fn absolute_paths_keep_only_their_last_part() {
        let cases = [
            (r"loaded from C:\Users\Alice\Games\GTA6\mods\BenchFlight.asi", r"loaded from <path>\BenchFlight.asi"),
            (r"cannot read 'D:\bench\run_01.json': denied", r"cannot read '<path>\run_01.json': denied"),
            (r"open \\nas\share\x.csv failed", r"open <path>\x.csv failed"),
            (r"\\?\C:\Users\Eve\a.flight", r"<path>\a.flight"),
            (r"\Device\HarddiskVolume3\Games\x.exe", r"<path>\x.exe"),
            (r"a C:\x | b d:/y/z", r"a <path>\x | b <path>/z"),
            ("C:\\Zo\u{eb}\\x\nnext C:\\", "<path>\\x\nnext <path>\\"),
            (r"C:\", r"<path>\"),
            // Bare profile directories must never preserve the account name.
            (r"C:\Users\Alice", r"<path>\<user>"),
            (r"cannot read 'C:\Users\Alice'", r"cannot read '<path>\<user>'"),
            (r"d:/users/bob.smith", r"<path>/<user>"),
            (r"\\?\C:\Users\Eve", r"<path>\<user>"),
            ("C:\\Users\\Zo\u{eb}", "<path>\\<user>"),
            (r"C:\Users\", r"<path>\"),
            (r"[C:\Users\alice]", r"[<path>\<user>"),
            // No absolute path: unchanged.
            (r"routes\city_60s.flight", r"routes\city_60s.flight"),
            ("see https://example.org/a/b", "see https://example.org/a/b"),
            ("Base:X | FG:Off", "Base:X | FG:Off"),
        ];
        for (input, want) in cases {
            assert_eq!(redact_paths(input), want, "{input}");
            assert!(!has_absolute_path(&redact_paths(input)), "{input}");
        }
        assert!(matches!(redact_paths("plain line"), Cow::Borrowed(_)));
        assert!(matches!(redact_paths(r"<path>\x"), Cow::Borrowed(_)));
    }
}

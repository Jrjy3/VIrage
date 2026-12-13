// SPDX-License-Identifier: GPL-3.0-or-later
//! The privacy guarantee as a test: no source file of this crate calls an
//! API that hands out another process's name or path, a window's title or
//! class, or the user's name. Process IDs, counts and sums are all the
//! background-load code needs (see `background.rs`).
//!
//! The list is matched against every `.rs` file under `src/` at test time,
//! so a new file cannot slip past it. The forbidden names are assembled from
//! two halves so that this file can be scanned like every other.

#[cfg(test)]
mod tests {
    /// `(first half, second half, what it would reveal)`.
    const FORBIDDEN: &[(&str, &str, &str)] = &[
        ("szExe", "File", "process image names (Toolhelp process entries)"),
        ("PROCESS", "ENTRY32", "process image names (Toolhelp process entries)"),
        ("Process32", "First", "process image names (Toolhelp)"),
        ("Process32", "Next", "process image names (Toolhelp)"),
        ("TH32CS_SNAP", "PROCESS", "a process snapshot with names"),
        ("QueryFullProcess", "ImageName", "another process's path"),
        ("GetModuleBase", "Name", "another process's module name"),
        ("GetModuleFile", "NameEx", "another process's module path"),
        ("GetProcessImage", "FileName", "another process's path"),
        ("EnumProcess", "Modules", "another process's modules"),
        ("NtQuerySystem", "Information", "process names (system process list)"),
        ("WTSEnumerate", "Processes", "process and user names"),
        ("GetWindow", "Text", "window titles"),
        ("GetClass", "Name", "window class names"),
        ("InternalGetWindow", "Text", "window titles"),
        ("GetUser", "Name", "the user's name"),
        ("LookupAccount", "Sid", "user names"),
        ("NetUser", "GetInfo", "user names"),
        ("\"USER", "NAME\"", "the user's name (environment)"),
        ("\"USER", "PROFILE\"", "the user's profile path (environment)"),
    ];

    fn sources() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).expect("src readable") {
                let p = e.expect("entry").path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).expect("source readable");
                    out.push((p.display().to_string(), text));
                }
            }
        }
        out
    }

    #[test]
    fn no_source_reads_foreign_process_window_or_user_names() {
        let files = sources();
        assert!(files.len() >= 15, "scanned only {} files", files.len());
        assert!(files.iter().any(|(p, _)| p.ends_with("background.rs")));
        let mut hits = Vec::new();
        for (path, text) in &files {
            for (a, b, why) in FORBIDDEN {
                let word = format!("{a}{b}");
                if let Some(line) = text.lines().position(|l| l.contains(&word)) {
                    hits.push(format!("{path}:{}: {word} ({why})", line + 1));
                }
            }
        }
        assert!(hits.is_empty(), "privacy violations:\n{}", hits.join("\n"));
    }

    #[test]
    fn the_scan_would_catch_a_violation() {
        let (a, b, _) = FORBIDDEN[0];
        let planted = format!("let n = entry.{a}{b};");
        assert!(FORBIDDEN.iter().any(|(a, b, _)| planted.contains(&format!("{a}{b}"))));
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The privacy guarantee as a test: no source file of BenchFlight calls an
//! API that hands out another process's name or path, a window's title or
//! class, the user's or the computer's name, or the user's profile folders.
//! Process IDs, counts and sums are all the background-load code needs (see
//! `background.rs`).
//!
//! The list is matched against every `.rs` file under `src/` and
//! `examples/` of every crate of the workspace at test time, so a new file
//! cannot slip past it. The forbidden names are assembled from two halves
//! so that this file can be scanned like every other.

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
        ("MODULE", "ENTRY32", "module names and paths (Toolhelp module entries)"),
        ("Module32", "First", "module names and paths (Toolhelp)"),
        ("Module32", "Next", "module names and paths (Toolhelp)"),
        ("szExe", "Path", "module paths (Toolhelp module entries)"),
        ("NtQueryInformation", "Process", "another process's image path"),
        ("WTSQuerySession", "Information", "the session's user name"),
        ("Token", "User", "the account behind a process"),
        ("GetWindowModule", "FileName", "the module path behind a window"),
        ("RealGetWindow", "Class", "window class names"),
        ("EnumWin", "dows", "every window of the desktop"),
        ("GetComputer", "Name", "the computer's name"),
        ("GetUserProfile", "Directory", "the user's profile path"),
        ("SHGetKnownFolder", "Path", "the user's folders"),
        ("SHGetFolder", "Path", "the user's folders"),
        ("home", "_dir", "the user's profile path"),
        ("\"COMPUTER", "NAME\"", "the computer's name (environment)"),
        ("\"USER", "DOMAIN\"", "the user's domain (environment)"),
        ("\"HOME", "PATH\"", "the user's profile path (environment)"),
        ("\"APP", "DATA\"", "the user's profile path (environment)"),
        ("\"LOCALAPP", "DATA\"", "the user's profile path (environment)"),
    ];

    /// Every `.rs` file under `src/` and `examples/` of every crate in
    /// `crates/`.
    fn sources() -> Vec<(String, String)> {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut stack = Vec::new();
        for c in std::fs::read_dir(&crates).expect("crates folder readable") {
            let c = c.expect("entry").path();
            stack.extend(["src", "examples"].map(|d| c.join(d)).into_iter().filter(|d| d.is_dir()));
        }
        let mut out = Vec::new();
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
        assert!(files.len() >= 30, "scanned only {} files", files.len());
        // Files of every crate, its examples included.
        let has = |tail: [&str; 3]| {
            files.iter().any(|(p, _)| {
                let parts: Vec<String> = std::path::Path::new(p)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                parts.len() >= 3 && parts[parts.len() - 3..] == tail
            })
        };
        assert!(has(["asi", "src", "background.rs"]));
        assert!(has(["sys", "src", "background.rs"]));
        assert!(has(["model", "src", "verify.rs"]));
        assert!(has(["gui", "src", "main.rs"]));
        assert!(has(["model", "examples", "demo_report.rs"]));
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

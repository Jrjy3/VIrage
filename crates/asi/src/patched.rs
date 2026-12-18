// SPDX-License-Identifier: GPL-3.0-or-later
//! The title code this DLL may write to, as RVA ranges of build 1.0.2.1.
//!
//! Published for ports in `sdk/virage-patched-ranges.txt` (one line per
//! range), so a port can check that none of its own hooks or patches overlap
//! ours. Each range is the whole verified site: the DLL writes at most that
//! many bytes there. A test keeps the published file in step with this list.

use crate::title::{self, CodeSite, direct};

/// One code range the DLL may write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchedRange {
    /// Start, relative to the title's image base.
    pub rva: usize,
    /// Length in bytes.
    pub len: usize,
    /// `entry_gate`, `direct_boot` or `hook`.
    pub kind: &'static str,
    pub name: &'static str,
}

fn range(kind: &'static str, site: CodeSite) -> PatchedRange {
    PatchedRange {
        rva: site.rva,
        len: site.bytes.len(),
        kind,
        name: site.name,
    }
}

/// Every range, sorted by RVA.
pub fn patched_ranges() -> Vec<PatchedRange> {
    let mut ranges = vec![PatchedRange {
        rva: title::ENTRY_POINT_RVA,
        len: title::ENTRY_POINT_BYTES.len(),
        kind: "entry_gate",
        name: "title entry point (only when the port does not call the mapped-title export)",
    }];
    ranges.extend(direct::SITES.into_iter().map(|s| range("direct_boot", s)));
    ranges.extend(
        [title::SCR_THREAD_UPDATE_ALL, title::COMMIT_RENDERED_FRAME]
            .into_iter()
            .map(|s| range("hook", s)),
    );
    ranges.sort_by_key(|r| r.rva);
    ranges
}

/// The text of `sdk/virage-patched-ranges.txt`.
pub fn render() -> String {
    let mut out = format!(
        "# VIrage DLL: title code it may write, build {} (RVA from the image base).\n\
         # start_rva end_rva_exclusive kind name\n",
        title::BUILD_NAME
    );
    for r in patched_ranges() {
        out.push_str(&format!(
            "{:#010x} {:#010x} {} {}\n",
            r.rva,
            r.rva + r.len,
            r.kind,
            r.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_do_not_overlap_and_stay_in_text() {
        let ranges = patched_ranges();
        for pair in ranges.windows(2) {
            assert!(
                pair[0].rva + pair[0].len <= pair[1].rva,
                "{:?} overlaps {:?}",
                pair[0],
                pair[1]
            );
        }
        for r in &ranges {
            assert!(r.len > 0);
            assert!(
                r.rva >= title::TEXT.0 && r.rva + r.len <= title::TEXT.1,
                "{r:?}"
            );
        }
    }

    #[test]
    fn the_published_list_matches_this_build() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../sdk/virage-patched-ranges.txt"
        );
        let published = std::fs::read_to_string(path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        if std::env::var_os("VIRAGE_BLESS").is_some() {
            std::fs::write(path, render()).unwrap();
            return;
        }
        assert_eq!(
            published,
            render(),
            "run `VIRAGE_BLESS=1 cargo test -p benchflight-asi patched` to update sdk/"
        );
    }
}

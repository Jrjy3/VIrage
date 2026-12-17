// SPDX-License-Identifier: GPL-3.0-or-later
//! Non-invasive post-run verification snapshots (ROADMAP F6.5).
//!
//! Never hooks DXGI `Present` or D3D12 queues, and never runs during the
//! measured window. Under `interactive` builds, captures the client area of
//! this process's own foreground window via Win32 `PrintWindow` with
//! `PW_RENDERFULLCONTENT` (refusing `BitBlt` and any background/minimized
//! window so desktop contents behind the title can never leak), downsamples to
//! at most [`MAX_WIDTH`] pixels wide, encodes a standard RGB PNG in pure Rust
//! (zero external C codecs), writes it atomically next to `run_NN.json`, and
//! returns its SHA-256 [`SnapshotEntry`].
//!
//! Under `--no-default-features` (headless), all Win32 GDI/User32 code is
//! compiled out so headless builds keep zero `user32.dll` / `gdi32.dll`
//! imports.

use std::path::Path;

use benchflight_model::report::{SnapshotEntry, sha256_hex};

/// Maximum snapshot width in pixels (keeps verification PNGs compact).
pub const MAX_WIDTH: u32 = 640;

/// Encodes a 24-bit RGB image (`rgb.len() == width * height * 3`) into a
/// standards-compliant PNG file (uncompressed zlib/DEFLATE stored blocks,
/// pure Rust, zero external dependencies).
pub fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err("snapshot dimensions out of PNG range".into());
    }
    let row_bytes = (width as usize)
        .checked_mul(3)
        .ok_or_else(|| "snapshot row size overflow".to_owned())?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "snapshot buffer size overflow".to_owned())?;
    if rgb.len() != expected {
        return Err(format!(
            "snapshot RGB length {} != expected {expected}",
            rgb.len()
        ));
    }

    // Build filtered scanlines (filter type 0 = None per row).
    let raw_len = (row_bytes + 1)
        .checked_mul(height as usize)
        .ok_or_else(|| "PNG raw stream overflow".to_owned())?;
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0u8);
        raw.extend_from_slice(&rgb[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Wrap raw scanlines in a valid zlib stream using uncompressed DEFLATE
    // stored blocks (max 65,535 bytes per block) + Adler-32 trailer.
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65_535 + 1) * 5 + 6);
    zlib.push(0x78); // CMF: DEFLATE, 32 KiB window
    zlib.push(0x01); // FLG: no dict, fastest, (0x78*256 + 0x01) % 31 == 0
    let mut offset = 0usize;
    while offset < raw.len() {
        let take = (raw.len() - offset).min(65_535);
        let is_final = offset + take == raw.len();
        zlib.push(u8::from(is_final)); // BFINAL | BTYPE=00 (stored)
        let len = take as u16;
        let nlen = !len;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + take]);
        offset += take;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    if zlib.len() > i32::MAX as usize {
        return Err("PNG IDAT chunk exceeds 2 GiB specification limit".into());
    }

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 2; // truecolor RGB
    ihdr[10] = 0; // deflate
    ihdr[11] = 0; // adaptive filtering
    ihdr[12] = 0; // no interlace
    push_chunk(&mut png, *b"IHDR", &ihdr);
    push_chunk(&mut png, *b"IDAT", &zlib);
    push_chunk(&mut png, *b"IEND", &[]);
    Ok(png)
}

fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&kind, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

/// Converts a top-down 32-bit BGRA buffer into a 24-bit RGB image scaled to at
/// most `max_width` pixels wide (preserving aspect ratio).
pub fn bgra_to_scaled_rgb(bgra: &[u8], src_w: u32, src_h: u32, max_width: u32) -> Result<(u32, u32, Vec<u8>), String> {
    if src_w == 0 || src_h == 0 || max_width == 0 {
        return Err("invalid image dimensions".into());
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "BGRA buffer size overflow".to_owned())?;
    if bgra.len() < expected {
        return Err("BGRA buffer truncated".into());
    }
    let (dst_w, dst_h) = if src_w > max_width {
        let h = ((u64::from(src_h) * u64::from(max_width)) / u64::from(src_w)).max(1) as u32;
        (max_width, h)
    } else {
        (src_w, src_h)
    };
    let mut rgb = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 3);
    for dy in 0..dst_h {
        let sy = (u64::from(dy) * u64::from(src_h) / u64::from(dst_h)) as usize;
        for dx in 0..dst_w {
            let sx = (u64::from(dx) * u64::from(src_w) / u64::from(dst_w)) as usize;
            let i = (sy * src_w as usize + sx) * 4;
            rgb.push(bgra[i + 2]); // R
            rgb.push(bgra[i + 1]); // G
            rgb.push(bgra[i]);     // B
        }
    }
    Ok((dst_w, dst_h, rgb))
}

/// Encodes `rgb` as PNG, writes `<dir>/<stem>_snap_<nn>.png` atomically, and
/// returns the sealed [`SnapshotEntry`].
pub fn write_rgb_snapshot(
    dir: &Path,
    stem: &str,
    pose_index: u32,
    t_s: f64,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> Result<SnapshotEntry, String> {
    let png = encode_rgb_png(width, height, rgb)?;
    let sha256 = sha256_hex(&png);
    let file = format!("{stem}_snap_{:02}.png", pose_index + 1);
    crate::worker::write_atomic(&dir.join(&file), &png)
        .map_err(|e| format!("cannot write snapshot {file}: {e}"))?;
    Ok(SnapshotEntry {
        pose_index,
        t_s,
        file,
        sha256,
        width,
        height,
    })
}

/// Captures this process's own foreground client window non-invasively (no
/// DXGI/D3D12 hook) and writes `<dir>/<stem>_snap_<nn>.png`.
#[cfg(feature = "interactive")]
pub fn capture_and_write(
    dir: &Path,
    stem: &str,
    pose_index: u32,
    t_s: f64,
) -> Result<SnapshotEntry, String> {
    let (w, h, bgra) = win::capture_own_window_bgra()?;
    let (sw, sh, rgb) = bgra_to_scaled_rgb(&bgra, w, h, MAX_WIDTH)?;
    write_rgb_snapshot(dir, stem, pose_index, t_s, sw, sh, &rgb)
}

#[cfg(not(feature = "interactive"))]
pub fn capture_and_write(
    _dir: &Path,
    _stem: &str,
    _pose_index: u32,
    _t_s: f64,
) -> Result<SnapshotEntry, String> {
    Err("headless_disabled".to_owned())
}

#[cfg(feature = "interactive")]
mod win {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{BOOL, HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GdiFlush, GetDC, ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    };

    const PW_CLIENTONLY: u32 = 0x0000_0001;
    const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

    type PrintWindowFn = unsafe extern "system" fn(HWND, windows_sys::Win32::Graphics::Gdi::HDC, u32) -> BOOL;

    fn print_window_fn() -> Option<PrintWindowFn> {
        let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        // SAFETY: `user32.dll` is already linked in interactive builds; we only
        // resolve `PrintWindow` by exact name without loading any new DLL.
        let h = unsafe { GetModuleHandleW(user32.as_ptr()) };
        if h.is_null() {
            return None;
        }
        // SAFETY: `h` is a valid loaded module handle for `user32.dll` and `c"PrintWindow"` is NUL-terminated.
        let p = unsafe { GetProcAddress(h, c"PrintWindow".as_ptr().cast()) }?;
        // SAFETY: `PrintWindow` matches `PrintWindowFn` on Win64.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, PrintWindowFn>(p) })
    }

    pub(super) fn capture_own_window_bgra() -> Result<(u32, u32, Vec<u8>), String> {
        // SAFETY: inspects only the foreground HWND's owning PID and client rect
        // (never enumerates windows or reads window titles).
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return Err("no foreground window".into());
        }
        let mut pid = 0u32;
        // SAFETY: `hwnd` is non-null and `&mut pid` is a valid aligned out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        // SAFETY: `GetCurrentProcessId` is always safe to call.
        if pid != unsafe { GetCurrentProcessId() } {
            return Err("title window is not in the foreground".into());
        }
        // SAFETY: `hwnd` belongs to this process.
        if unsafe { IsIconic(hwnd) } != 0 {
            return Err("title window is minimized".into());
        }
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `hwnd` belongs to this process and `&mut rc` is a valid out-pointer.
        if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
            return Err("GetClientRect failed".into());
        }
        let w = (rc.right - rc.left).max(0) as u32;
        let h = (rc.bottom - rc.top).max(0) as u32;
        if w == 0 || h == 0 {
            return Err("title window client area is empty".into());
        }
        let byte_len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "window capture buffer overflow".to_owned())?;

        // SAFETY: standard Win32 GDI DIB section lifecycle with guaranteed cleanup.
        unsafe {
            let win_dc = GetDC(hwnd);
            if win_dc.is_null() {
                return Err("GetDC failed".into());
            }
            let mem_dc = CreateCompatibleDC(win_dc);
            if mem_dc.is_null() {
                ReleaseDC(hwnd, win_dc);
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if dib.is_null() || bits.is_null() {
                if !dib.is_null() {
                    DeleteObject(dib);
                }
                DeleteDC(mem_dc);
                ReleaseDC(hwnd, win_dc);
                return Err("CreateDIBSection failed".into());
            }
            let prev = SelectObject(mem_dc, dib);
            let hgdi_error = (-1isize) as *mut c_void;
            if prev.is_null() || prev == hgdi_error {
                DeleteObject(dib);
                DeleteDC(mem_dc);
                ReleaseDC(hwnd, win_dc);
                return Err("SelectObject failed".into());
            }
            // Strictly fail closed: use `PrintWindow(PW_CLIENTONLY | PW_RENDERFULLCONTENT)`
            // only so foreign overlapping (`WS_EX_TOPMOST`) or Alt-Tabbed windows can
            // never bleed into a shareable snapshot (never fall back to `BitBlt`).
            let ok = match print_window_fn() {
                Some(pw) => pw(hwnd, mem_dc, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0,
                None => false,
            };
            // Synchronize batched GDI drawing and deselect the DIB before CPU reads of `bits`.
            GdiFlush();
            SelectObject(mem_dc, prev);
            let out = if ok {
                let slice = std::slice::from_raw_parts(bits as *const u8, byte_len);
                Ok((w, h, slice.to_vec()))
            } else {
                Err("PrintWindow failed (refusing BitBlt fallback for privacy)".into())
            };
            DeleteObject(dib);
            DeleteDC(mem_dc);
            ReleaseDC(hwnd, win_dc);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_png_encoder_emits_valid_signature_chunks_and_crcs() {
        let mut rgb = Vec::with_capacity(8 * 4 * 3);
        for y in 0..4u8 {
            for x in 0..8u8 {
                rgb.extend_from_slice(&[x * 30, y * 60, 128]);
            }
        }
        let png = encode_rgb_png(8, 4, &rgb).unwrap();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 8);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 4);
        // Verify every chunk CRC-32 cleanly walks to IEND.
        let mut off = 8usize;
        let mut chunks = Vec::new();
        while off < png.len() {
            let len = u32::from_be_bytes(png[off..off + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = png[off + 4..off + 8].try_into().unwrap();
            let data = &png[off + 8..off + 8 + len];
            let stored = u32::from_be_bytes(png[off + 8 + len..off + 12 + len].try_into().unwrap());
            assert_eq!(stored, crc32(&kind, data), "CRC mismatch on {:?}", std::str::from_utf8(&kind));
            chunks.push(kind);
            off += 12 + len;
        }
        assert_eq!(chunks, vec![*b"IHDR", *b"IDAT", *b"IEND"]);
    }

    #[test]
    fn bgra_scaling_and_snapshot_write_produce_verifiable_sha256() {
        let (w, h) = (1280u32, 720u32);
        let bgra = [0x10u8, 0x20, 0x30, 0xFF].repeat((w * h) as usize);
        let (sw, sh, rgb) = bgra_to_scaled_rgb(&bgra, w, h, MAX_WIDTH).unwrap();
        assert_eq!((sw, sh), (640, 360));
        assert_eq!(&rgb[0..3], &[0x30, 0x20, 0x10]);

        let dir = std::env::temp_dir().join(format!("bf-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = write_rgb_snapshot(&dir, "run_01", 0, 0.0, sw, sh, &rgb).unwrap();
        assert_eq!(entry.file, "run_01_snap_01.png");
        assert_eq!((entry.width, entry.height), (640, 360));
        let disk = std::fs::read(dir.join(&entry.file)).unwrap();
        assert_eq!(sha256_hex(&disk), entry.sha256);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

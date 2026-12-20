// SPDX-License-Identifier: GPL-3.0-or-later
//! Modern precision-telemetry visual design system, native Windows font loader,
//! procedural window icon, and crisp custom-painted vector widgets for the
//! BenchFlight × VIrage companion GUI.
//!
//! Uses zero `unsafe` code, zero external icon/font assets (loads only native
//! Windows system fonts from `%SystemRoot%\Fonts`), and zero network access.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind,
    TextStyle, Ui, Vec2, Visuals, epaint::Shadow,
};

/// Font family name registered for Segoe UI Semibold (falls back cleanly to regular).
pub const FONT_SEMIBOLD: &str = "semibold";
/// Font family name registered for Segoe UI Bold (falls back cleanly to semibold/regular).
pub const FONT_BOLD: &str = "bold";

static FAMILY_SEMIBOLD: LazyLock<FontFamily> =
    LazyLock::new(|| FontFamily::Name(Arc::from(FONT_SEMIBOLD)));
static FAMILY_BOLD: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(Arc::from(FONT_BOLD)));

/// Semantic design tokens for VIrage Dark ("Obsidian Volt") and Light ("Chalk Volt") themes,
/// derived directly from `assets/brand/virage-wordmark.png` (`#101018` obsidian, `#E0F050`
/// volt-lime `VI` mark, `#F4F4EE` warm alabaster text).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg_canvas: Color32,
    pub bg_header: Color32,
    pub bg_surface: Color32,
    pub bg_surface_alt: Color32,
    pub bg_elevated: Color32,
    pub bg_console: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    pub accent_fill: Color32,
    pub accent_fill_hover: Color32,
    pub accent_soft: Color32,
    pub accent_border: Color32,
    pub emerald: Color32,
    pub emerald_fill: Color32,
    pub emerald_fill_hover: Color32,
    pub emerald_soft: Color32,
    pub emerald_border: Color32,
    pub amber: Color32,
    pub amber_soft: Color32,
    pub amber_border: Color32,
    pub rose: Color32,
    pub rose_fill: Color32,
    pub rose_fill_hover: Color32,
    pub rose_soft: Color32,
    pub rose_border: Color32,
    pub purple: Color32,
    pub purple_soft: Color32,
    pub purple_border: Color32,
    /// High-contrast dark obsidian ink for volt-lime primary buttons.
    pub on_accent: Color32,
    /// Crisp white ink for dark semantic filled buttons (emerald / crimson).
    pub on_semantic: Color32,
}

impl Palette {
    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            bg_canvas: Color32::from_rgb(16, 16, 24),
            bg_header: Color32::from_rgb(19, 19, 29),
            bg_surface: Color32::from_rgb(23, 23, 34),
            bg_surface_alt: Color32::from_rgb(30, 30, 44),
            bg_elevated: Color32::from_rgb(38, 38, 56),
            bg_console: Color32::from_rgb(11, 11, 17),
            border_subtle: Color32::from_rgb(42, 43, 60),
            border_strong: Color32::from_rgb(67, 69, 94),
            text_primary: Color32::from_rgb(244, 244, 238),
            text_secondary: Color32::from_rgb(198, 199, 210),
            text_dim: Color32::from_rgb(162, 164, 178),
            accent: Color32::from_rgb(224, 240, 80),
            accent_fill: Color32::from_rgb(216, 234, 62),
            accent_fill_hover: Color32::from_rgb(230, 245, 94),
            accent_soft: Color32::from_rgba_unmultiplied(224, 240, 80, 30),
            accent_border: Color32::from_rgba_unmultiplied(224, 240, 80, 118),
            emerald: Color32::from_rgb(88, 224, 140),
            emerald_fill: Color32::from_rgb(18, 120, 56),
            emerald_fill_hover: Color32::from_rgb(21, 134, 64),
            emerald_soft: Color32::from_rgba_unmultiplied(34, 197, 94, 34),
            emerald_border: Color32::from_rgba_unmultiplied(88, 224, 140, 125),
            amber: Color32::from_rgb(246, 196, 69),
            amber_soft: Color32::from_rgba_unmultiplied(245, 158, 11, 36),
            amber_border: Color32::from_rgba_unmultiplied(246, 196, 69, 125),
            rose: Color32::from_rgb(255, 152, 152),
            rose_fill: Color32::from_rgb(196, 38, 46),
            rose_fill_hover: Color32::from_rgb(212, 48, 56),
            rose_soft: Color32::from_rgba_unmultiplied(239, 68, 68, 36),
            rose_border: Color32::from_rgba_unmultiplied(255, 152, 152, 135),
            purple: Color32::from_rgb(200, 186, 255),
            purple_soft: Color32::from_rgba_unmultiplied(152, 135, 239, 38),
            purple_border: Color32::from_rgba_unmultiplied(200, 186, 255, 135),
            on_accent: Color32::from_rgb(16, 16, 24),
            on_semantic: Color32::from_rgb(255, 255, 255),
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            bg_canvas: Color32::from_rgb(244, 244, 238),
            bg_header: Color32::from_rgb(255, 255, 255),
            bg_surface: Color32::from_rgb(255, 255, 255),
            bg_surface_alt: Color32::from_rgb(236, 236, 228),
            bg_elevated: Color32::from_rgb(226, 226, 216),
            bg_console: Color32::from_rgb(240, 240, 232),
            border_subtle: Color32::from_rgb(216, 216, 206),
            border_strong: Color32::from_rgb(180, 180, 166),
            text_primary: Color32::from_rgb(20, 20, 29),
            text_secondary: Color32::from_rgb(60, 61, 74),
            text_dim: Color32::from_rgb(80, 82, 96),
            accent: Color32::from_rgb(62, 78, 0),
            accent_fill: Color32::from_rgb(216, 234, 62),
            accent_fill_hover: Color32::from_rgb(199, 218, 44),
            accent_soft: Color32::from_rgba_unmultiplied(116, 144, 0, 22),
            accent_border: Color32::from_rgba_unmultiplied(62, 78, 0, 108),
            emerald: Color32::from_rgb(8, 98, 46),
            emerald_fill: Color32::from_rgb(15, 120, 58),
            emerald_fill_hover: Color32::from_rgb(12, 102, 50),
            emerald_soft: Color32::from_rgba_unmultiplied(16, 145, 72, 20),
            emerald_border: Color32::from_rgba_unmultiplied(8, 98, 46, 105),
            amber: Color32::from_rgb(128, 64, 0),
            amber_soft: Color32::from_rgba_unmultiplied(217, 134, 14, 22),
            amber_border: Color32::from_rgba_unmultiplied(128, 64, 0, 105),
            rose: Color32::from_rgb(166, 20, 30),
            rose_fill: Color32::from_rgb(188, 30, 40),
            rose_fill_hover: Color32::from_rgb(164, 24, 34),
            rose_soft: Color32::from_rgba_unmultiplied(214, 46, 54, 20),
            rose_border: Color32::from_rgba_unmultiplied(166, 20, 30, 105),
            purple: Color32::from_rgb(78, 46, 190),
            purple_soft: Color32::from_rgba_unmultiplied(106, 76, 226, 20),
            purple_border: Color32::from_rgba_unmultiplied(78, 46, 190, 105),
            on_accent: Color32::from_rgb(16, 16, 24),
            on_semantic: Color32::from_rgb(255, 255, 255),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Purple,
}

impl Tone {
    pub fn colors(self, p: &Palette) -> (Color32, Color32, Color32) {
        match self {
            Self::Neutral => (p.text_secondary, p.bg_surface_alt, p.border_subtle),
            Self::Accent => (p.accent, p.accent_soft, p.accent_border),
            Self::Success => (p.emerald, p.emerald_soft, p.emerald_border),
            Self::Warning => (p.amber, p.amber_soft, p.amber_border),
            Self::Danger => (p.rose, p.rose_soft, p.rose_border),
            Self::Purple => (p.purple, p.purple_soft, p.purple_border),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Icon {
    Sliders,
    Gauge,
    Chart,
    Info,
    Play,
    Stop,
    Refresh,
    Folder,
    ShieldCheck,
    Alert,
    Sun,
    Moon,
    Save,
    Community,
    Repo,
    ExternalLink,
    Check,
    Report,
    Plus,
    Queue,
    Trash,
    ArrowUp,
    ArrowDown,
}

pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, FAMILY_SEMIBOLD.clone())
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FAMILY_BOLD.clone())
}

pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Loads native Windows system TrueType fonts from `%SystemRoot%\Fonts` so
/// `BenchFlightRunner.exe` embeds zero third-party font files (avoiding
/// `Ubuntu-font-1.0` / `OFL-1.1` licensing conflicts with GPL-3.0-or-later).
pub fn install_system_fonts(ctx: &egui::Context, system_root: &Path) -> Result<(), String> {
    let fonts_dir = system_root.join("Fonts");
    let read_first = |names: &[&str]| -> Option<Vec<u8>> {
        for name in names {
            let path = fonts_dir.join(name);
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
        None
    };

    let prop_bytes = read_first(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]).ok_or_else(|| {
        format!(
            "cannot load Windows system UI font (segoeui.ttf / arial.ttf / tahoma.ttf) from {}",
            fonts_dir.display()
        )
    })?;
    let semibold_bytes = read_first(&["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);
    let bold_bytes = read_first(&["segoeuib.ttf", "seguisb.ttf", "arialbd.ttf"]);
    let mono_bytes = read_first(&["CascadiaMono.ttf", "consola.ttf", "lucon.ttf", "cour.ttf"]);

    let mut defs = FontDefinitions::empty();
    defs.font_data.insert(
        "win_proportional".to_owned(),
        Arc::new(FontData::from_owned(prop_bytes)),
    );
    defs.families
        .entry(FontFamily::Proportional)
        .or_default()
        .push("win_proportional".to_owned());

    let semibold_key = if let Some(bytes) = semibold_bytes {
        defs.font_data.insert(
            "win_semibold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        "win_semibold"
    } else {
        "win_proportional"
    };
    defs.families
        .entry(FontFamily::Name(Arc::from(FONT_SEMIBOLD)))
        .or_default()
        .extend([semibold_key.to_owned(), "win_proportional".to_owned()]);

    let bold_key = if let Some(bytes) = bold_bytes {
        defs.font_data
            .insert("win_bold".to_owned(), Arc::new(FontData::from_owned(bytes)));
        "win_bold"
    } else {
        semibold_key
    };
    defs.families
        .entry(FontFamily::Name(Arc::from(FONT_BOLD)))
        .or_default()
        .extend([
            bold_key.to_owned(),
            semibold_key.to_owned(),
            "win_proportional".to_owned(),
        ]);

    let mono_key = if let Some(bytes) = mono_bytes {
        defs.font_data.insert(
            "win_monospace".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        "win_monospace"
    } else {
        "win_proportional"
    };
    defs.families
        .entry(FontFamily::Monospace)
        .or_default()
        .extend([mono_key.to_owned(), "win_proportional".to_owned()]);

    ctx.set_fonts(defs);
    Ok(())
}

/// Applies the full custom Dark or Light precision design system to `egui::Context`
/// and explicitly pins `egui::Theme` so `eframe` system-theme detection never overrides
/// the user's chosen Dark/Light mode.
pub fn apply_theme(ctx: &egui::Context, dark: bool) {
    let target_theme = if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(target_theme);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
        egui::SystemTheme::Dark
    } else {
        egui::SystemTheme::Light
    }));

    let p = Palette::for_mode(dark);
    let mut style = (*ctx.style_of(target_theme)).clone();

    style.text_styles = [
        (TextStyle::Small, font_regular(11.5)),
        (TextStyle::Body, font_regular(13.5)),
        (TextStyle::Button, font_semibold(13.0)),
        (TextStyle::Monospace, font_mono(12.5)),
        (TextStyle::Heading, font_bold(17.5)),
    ]
    .into();

    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size = Vec2::new(40.0, 28.0);
    style.spacing.indent = 16.0;
    style.spacing.combo_width = 220.0;
    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(8);
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.floating = true;

    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    v.panel_fill = p.bg_canvas;
    v.window_fill = p.bg_surface;
    v.faint_bg_color = if dark {
        Color32::from_rgb(34, 34, 50)
    } else {
        Color32::from_rgb(232, 232, 223)
    };
    v.extreme_bg_color = p.bg_console;
    v.code_bg_color = p.bg_console;
    v.override_text_color = Some(p.text_primary);
    v.weak_text_color = Some(p.text_dim);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.amber;
    v.error_fg_color = p.rose;
    v.striped = false;
    v.slider_trailing_fill = true;

    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(7);
    v.window_stroke = Stroke::new(1.0_f32, p.border_strong);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 140 } else { 36 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 120 } else { 28 }),
    };

    v.selection.bg_fill = p.accent_soft;
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);

    let r_ctrl = CornerRadius::same(6);

    v.widgets.noninteractive.bg_fill = p.bg_surface;
    v.widgets.noninteractive.weak_bg_fill = p.bg_surface_alt;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_secondary);
    v.widgets.noninteractive.corner_radius = r_ctrl;

    v.widgets.inactive.bg_fill = p.bg_surface_alt;
    v.widgets.inactive.weak_bg_fill = p.bg_surface_alt;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    v.widgets.inactive.corner_radius = r_ctrl;

    v.widgets.hovered.bg_fill = p.bg_elevated;
    v.widgets.hovered.weak_bg_fill = p.bg_elevated;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent_border);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    v.widgets.hovered.corner_radius = r_ctrl;
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = p.accent_soft;
    v.widgets.active.weak_bg_fill = p.accent_soft;
    v.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    v.widgets.active.corner_radius = r_ctrl;
    v.widgets.active.expansion = 0.0;

    v.widgets.open.bg_fill = p.bg_elevated;
    v.widgets.open.weak_bg_fill = p.bg_elevated;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.accent);
    v.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    v.widgets.open.corner_radius = r_ctrl;

    style.visuals = v;
    ctx.set_style_of(target_theme, style.clone());
    ctx.set_style(style);
}

/// Generates a crisp 32x32 procedural RGBA window/taskbar icon matching
/// `assets/brand/virage-icon.png` (deep `#101018` obsidian badge with electric
/// `#E0F050` volt-lime road-bend `VI` mark).
pub fn build_app_icon() -> egui::IconData {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let half = (SIZE as f32) * 0.5;
    let radius = 6.0f32;
    let inner_box = half - radius;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = (px - half).abs() - inner_box;
            let dy = (py - half).abs() - inner_box;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;

            let alpha = (0.5 - dist).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }

            // Deep VIrage obsidian `#101018`
            let mut r = 16.0f32;
            let mut g = 16.0f32;
            let mut b = 24.0f32;

            // Subtle crisp hairline border
            if dist > -1.3 {
                let border_t = ((dist + 1.3) / 1.0).clamp(0.0, 1.0);
                r += (54.0 - r) * border_t;
                g += (56.0 - g) * border_t;
                b += (76.0 - b) * border_t;
            }

            // Iconic VIrage road-bend `V` (flat upper-left lead-in -> dip -> climb)
            let d_v = dist_seg(px, py, 6.0, 12.5, 11.2, 12.5)
                .min(dist_seg(px, py, 11.2, 12.5, 15.8, 20.5))
                .min(dist_seg(px, py, 15.8, 20.5, 20.5, 12.5));
            // Bold vertical `I` bar
            let d_i = dist_seg(px, py, 24.8, 12.2, 24.8, 20.6);
            let d_mark = d_v.min(d_i);
            if d_mark < 2.25 {
                let t = ((2.25 - d_mark) / 0.95).clamp(0.0, 1.0);
                r += (224.0 - r) * t;
                g += (240.0 - g) * t;
                b += (80.0 - b) * t;
            }

            let idx = (y * SIZE + x) * 4;
            rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

fn dist_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 <= f32::EPSILON {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0);
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    (px - cx).hypot(py - cy)
}

/// Primary content surface container (flat, quiet 1px hairline).
pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
}

/// Slightly recessed inner well for plan steps, tables, or grouped metadata.
pub fn well_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.bg_surface_alt)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 10))
}

/// Terminal-style dark log console box.
pub fn console_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.bg_console)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 8))
}

/// Tinted callout/banner frame for safety checks, warnings, and hints.
pub fn callout_frame(p: &Palette, tone: Tone) -> Frame {
    let (_, bg, border) = tone.colors(p);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 9))
}

/// Clean card section title with right-aligned controls on the top row and the
/// optional subtitle cleanly full-width underneath (preventing any horizontal
/// collision between subtitles and right-side pills/buttons on narrow columns).
pub fn section_header(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    subtitle: Option<&str>,
    right_ui: impl FnOnce(&mut Ui),
) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(title)
                    .font(font_bold(15.0))
                    .color(p.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                right_ui(ui);
            });
        });
        if let Some(sub) = subtitle {
            ui.label(
                RichText::new(sub)
                    .font(font_regular(12.0))
                    .color(p.text_secondary),
            );
        }
    });
    ui.add_space(6.0);
}

/// Crisp small uppercase eyebrow label above form groups.
pub fn eyebrow_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(
        RichText::new(text.to_ascii_uppercase())
            .font(font_semibold(10.5))
            .color(p.text_dim),
    );
}

/// Muted form field label aligned consistently.
pub fn field_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(
        RichText::new(text)
            .font(font_semibold(12.5))
            .color(p.text_secondary),
    );
}

/// Paints a small glowing status dot (outer soft halo + solid core).
pub fn status_dot(ui: &mut Ui, color: Color32, glow: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    let c = rect.center();
    if glow {
        let halo = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 56);
        ui.painter().circle_filled(c, 5.0, halo);
    }
    ui.painter().circle_filled(c, 3.2, color);
}

/// Rounded status pill badge with optional leading glowing dot.
pub fn pill_badge(ui: &mut Ui, p: &Palette, text: &str, tone: Tone, dot: bool) {
    let (fg, bg, border) = tone.colors(p);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(20))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if dot {
                    status_dot(ui, fg, true);
                }
                ui.label(RichText::new(text).font(font_semibold(11.5)).color(fg));
            });
        });
}

/// Paints the official VIrage obsidian badge with the volt-lime road-bend `VI`
/// mark (`assets/brand/virage-icon.png`).
pub fn paint_brand_emblem(ui: &mut Ui, size: f32, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let cr = CornerRadius::same((size * 0.20).round().clamp(4.0, 10.0) as u8);

    let bg = Color32::from_rgb(16, 16, 24);
    let border = if p.dark {
        Color32::from_rgb(54, 56, 76)
    } else {
        Color32::from_rgb(28, 28, 40)
    };
    painter.rect_filled(rect, cr, bg);
    painter.rect_stroke(rect, cr, Stroke::new(1.0_f32, border), StrokeKind::Inside);

    let pt = |nx: f32, ny: f32| -> Pos2 {
        Pos2::new(
            rect.left() + nx * rect.width(),
            rect.top() + ny * rect.height(),
        )
    };
    let s = (size / 30.0).max(0.85);
    let volt = Color32::from_rgb(224, 240, 80);

    // Road-bend `V` polyline: flat lead-in -> diagonal dip -> crisp apex -> diagonal climb
    let v_stroke = Stroke::new(3.1 * s, volt);
    let pts = vec![
        pt(0.16, 0.37),
        pt(0.35, 0.37),
        pt(0.50, 0.65),
        pt(0.65, 0.37),
    ];
    painter.add(Shape::line(pts, v_stroke));

    // Vertical `I` bar right beside the `V`
    let i_bar = Rect::from_min_max(pt(0.73, 0.31), pt(0.84, 0.69));
    painter.rect_filled(i_bar, CornerRadius::same(1), volt);
}

/// Paints a crisp geometric vector icon inside `rect`.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let pt = |nx: f32, ny: f32| -> Pos2 {
        Pos2::new(
            rect.left() + nx * rect.width(),
            rect.top() + ny * rect.height(),
        )
    };
    let s = (rect.width() / 16.0).max(0.85);
    let stroke = Stroke::new(1.55 * s, color);
    let thin = Stroke::new(1.3 * s, color);

    match icon {
        Icon::Sliders => {
            for (y, kx) in [(0.26, 0.34), (0.50, 0.68), (0.74, 0.42)] {
                painter.line_segment([pt(0.14, y), pt(0.86, y)], thin);
                painter.circle_filled(pt(kx, y), 2.1 * s, color);
            }
        }
        Icon::Gauge => {
            // Semicircular speedometer arc
            let c = pt(0.50, 0.66);
            let r = rect.width() * 0.36;
            let segs = 12;
            let start = std::f32::consts::PI * 1.12;
            let end = -std::f32::consts::PI * 0.12;
            for i in 0..segs {
                let t0 = i as f32 / segs as f32;
                let t1 = (i + 1) as f32 / segs as f32;
                let a0 = start + (end - start) * t0;
                let a1 = start + (end - start) * t1;
                painter.line_segment(
                    [
                        Pos2::new(c.x + a0.cos() * r, c.y - a0.sin() * r),
                        Pos2::new(c.x + a1.cos() * r, c.y - a1.sin() * r),
                    ],
                    stroke,
                );
            }
            // Needle
            painter.line_segment([c, pt(0.73, 0.36)], stroke);
            painter.circle_filled(c, 1.9 * s, color);
        }
        Icon::Chart => {
            for (x0, top) in [(0.16, 0.52), (0.42, 0.24), (0.68, 0.38)] {
                let bar = Rect::from_min_max(pt(x0, top), pt(x0 + 0.17, 0.84));
                painter.rect_filled(bar, CornerRadius::same(2), color);
            }
        }
        Icon::Info => {
            painter.circle_stroke(rect.center(), rect.width() * 0.39, thin);
            painter.circle_filled(pt(0.50, 0.32), 1.15 * s, color);
            painter.line_segment([pt(0.50, 0.47), pt(0.50, 0.72)], stroke);
        }
        Icon::Play => {
            let pts = vec![pt(0.28, 0.18), pt(0.84, 0.50), pt(0.28, 0.82)];
            painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Stop => {
            let sq = Rect::from_min_max(pt(0.22, 0.22), pt(0.78, 0.78));
            painter.rect_filled(sq, CornerRadius::same(2), color);
        }
        Icon::Refresh => {
            let c = rect.center();
            let r = rect.width() * 0.34;
            let segs = 12;
            let start = 0.45f32;
            let end = std::f32::consts::TAU - 0.55;
            for i in 0..segs {
                let t0 = i as f32 / segs as f32;
                let t1 = (i + 1) as f32 / segs as f32;
                let a0 = start + (end - start) * t0;
                let a1 = start + (end - start) * t1;
                painter.line_segment(
                    [
                        Pos2::new(c.x + a0.cos() * r, c.y + a0.sin() * r),
                        Pos2::new(c.x + a1.cos() * r, c.y + a1.sin() * r),
                    ],
                    stroke,
                );
            }
            painter.line_segment([pt(0.68, 0.14), pt(0.84, 0.30)], stroke);
            painter.line_segment([pt(0.84, 0.30), pt(0.64, 0.34)], stroke);
        }
        Icon::Folder => {
            let body = Rect::from_min_max(pt(0.12, 0.32), pt(0.88, 0.82));
            painter.rect_stroke(body, CornerRadius::same(2), thin, StrokeKind::Inside);
            painter.line_segment([pt(0.14, 0.32), pt(0.24, 0.20)], thin);
            painter.line_segment([pt(0.24, 0.20), pt(0.46, 0.20)], thin);
            painter.line_segment([pt(0.46, 0.20), pt(0.54, 0.32)], thin);
        }
        Icon::ShieldCheck => {
            let outline = [
                pt(0.50, 0.12),
                pt(0.84, 0.24),
                pt(0.80, 0.58),
                pt(0.50, 0.88),
                pt(0.20, 0.58),
                pt(0.16, 0.24),
            ];
            for i in 0..outline.len() {
                painter.line_segment([outline[i], outline[(i + 1) % outline.len()]], thin);
            }
            painter.line_segment([pt(0.34, 0.52), pt(0.46, 0.64)], stroke);
            painter.line_segment([pt(0.46, 0.64), pt(0.68, 0.38)], stroke);
        }
        Icon::Alert => {
            let tri = [pt(0.50, 0.14), pt(0.88, 0.84), pt(0.12, 0.84)];
            for i in 0..3 {
                painter.line_segment([tri[i], tri[(i + 1) % 3]], thin);
            }
            painter.line_segment([pt(0.50, 0.38), pt(0.50, 0.60)], stroke);
            painter.circle_filled(pt(0.50, 0.72), 1.15 * s, color);
        }
        Icon::Sun => {
            let c = rect.center();
            painter.circle_stroke(c, rect.width() * 0.20, stroke);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let p0 = Pos2::new(
                    c.x + a.cos() * rect.width() * 0.30,
                    c.y + a.sin() * rect.width() * 0.30,
                );
                let p1 = Pos2::new(
                    c.x + a.cos() * rect.width() * 0.42,
                    c.y + a.sin() * rect.width() * 0.42,
                );
                painter.line_segment([p0, p1], thin);
            }
        }
        Icon::Moon => {
            let c = rect.center();
            let r = rect.width() * 0.34;
            let segs = 12;
            let start = -0.7f32;
            let end = std::f32::consts::PI + 1.0;
            for i in 0..segs {
                let t0 = i as f32 / segs as f32;
                let t1 = (i + 1) as f32 / segs as f32;
                let a0 = start + (end - start) * t0;
                let a1 = start + (end - start) * t1;
                painter.line_segment(
                    [
                        Pos2::new(c.x + a0.cos() * r, c.y + a0.sin() * r),
                        Pos2::new(c.x + a1.cos() * r, c.y + a1.sin() * r),
                    ],
                    stroke,
                );
            }
            painter.line_segment([pt(0.70, 0.24), pt(0.50, 0.46)], thin);
            painter.line_segment([pt(0.50, 0.46), pt(0.68, 0.74)], thin);
        }
        Icon::Save => {
            let box_r = Rect::from_min_max(pt(0.16, 0.16), pt(0.84, 0.84));
            painter.rect_stroke(box_r, CornerRadius::same(2), thin, StrokeKind::Inside);
            let inner = Rect::from_min_max(pt(0.30, 0.18), pt(0.70, 0.42));
            painter.rect_stroke(inner, CornerRadius::same(1), thin, StrokeKind::Inside);
            painter.line_segment([pt(0.30, 0.66), pt(0.70, 0.66)], thin);
        }
        Icon::Community => {
            let b1 = Rect::from_min_max(pt(0.12, 0.18), pt(0.72, 0.62));
            painter.rect_stroke(b1, CornerRadius::same(3), thin, StrokeKind::Inside);
            painter.line_segment([pt(0.24, 0.62), pt(0.18, 0.78)], thin);
            painter.line_segment([pt(0.18, 0.78), pt(0.38, 0.62)], thin);
            let b2 = Rect::from_min_max(pt(0.46, 0.46), pt(0.88, 0.82));
            painter.rect_stroke(b2, CornerRadius::same(3), thin, StrokeKind::Inside);
        }
        Icon::Repo => {
            // Crisp git branch icon
            painter.circle_stroke(pt(0.30, 0.26), 2.1 * s, thin);
            painter.circle_stroke(pt(0.30, 0.74), 2.1 * s, thin);
            painter.circle_stroke(pt(0.72, 0.36), 2.1 * s, thin);
            painter.line_segment([pt(0.30, 0.38), pt(0.30, 0.62)], thin);
            painter.line_segment([pt(0.30, 0.62), pt(0.72, 0.48)], thin);
        }
        Icon::ExternalLink => {
            painter.line_segment([pt(0.24, 0.76), pt(0.78, 0.22)], stroke);
            painter.line_segment([pt(0.44, 0.22), pt(0.78, 0.22)], stroke);
            painter.line_segment([pt(0.78, 0.22), pt(0.78, 0.56)], stroke);
        }
        Icon::Check => {
            painter.line_segment([pt(0.20, 0.54), pt(0.42, 0.76)], stroke);
            painter.line_segment([pt(0.42, 0.76), pt(0.82, 0.26)], stroke);
        }
        Icon::Report => {
            let sheet = Rect::from_min_max(pt(0.18, 0.12), pt(0.82, 0.88));
            painter.rect_stroke(sheet, CornerRadius::same(2), thin, StrokeKind::Inside);
            painter.line_segment([pt(0.32, 0.36), pt(0.68, 0.36)], thin);
            painter.line_segment([pt(0.32, 0.54), pt(0.58, 0.54)], thin);
            painter.line_segment([pt(0.32, 0.72), pt(0.68, 0.72)], thin);
        }
        Icon::Plus => {
            painter.line_segment([pt(0.50, 0.20), pt(0.50, 0.80)], stroke);
            painter.line_segment([pt(0.20, 0.50), pt(0.80, 0.50)], stroke);
        }
        Icon::Queue => {
            for y in [0.26, 0.50, 0.74] {
                painter.circle_filled(pt(0.20, y), 1.45 * s, color);
                painter.line_segment([pt(0.36, y), pt(0.86, y)], stroke);
            }
        }
        Icon::Trash => {
            painter.line_segment([pt(0.18, 0.28), pt(0.82, 0.28)], thin);
            painter.line_segment([pt(0.38, 0.18), pt(0.62, 0.18)], thin);
            let body = Rect::from_min_max(pt(0.26, 0.28), pt(0.74, 0.84));
            painter.rect_stroke(body, CornerRadius::same(2), thin, StrokeKind::Inside);
            painter.line_segment([pt(0.42, 0.42), pt(0.42, 0.70)], thin);
            painter.line_segment([pt(0.58, 0.42), pt(0.58, 0.70)], thin);
        }
        Icon::ArrowUp => {
            painter.line_segment([pt(0.50, 0.24), pt(0.24, 0.54)], stroke);
            painter.line_segment([pt(0.50, 0.24), pt(0.76, 0.54)], stroke);
            painter.line_segment([pt(0.50, 0.26), pt(0.50, 0.78)], stroke);
        }
        Icon::ArrowDown => {
            painter.line_segment([pt(0.50, 0.76), pt(0.24, 0.46)], stroke);
            painter.line_segment([pt(0.50, 0.76), pt(0.76, 0.46)], stroke);
            painter.line_segment([pt(0.50, 0.22), pt(0.50, 0.74)], stroke);
        }
    }
}

/// Segmented header navigation pill button with custom icon and bottom accent indicator.
pub fn nav_pill(ui: &mut Ui, p: &Palette, icon: Icon, label: &str, active: bool) -> Response {
    let font = font_semibold(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let desired = Vec2::new(galley.size().x + 42.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, border, fg) = if active {
        (p.accent_soft, p.accent_border, p.text_primary)
    } else if resp.hovered() {
        (p.bg_elevated, p.border_subtle, p.text_primary)
    } else {
        (Color32::TRANSPARENT, Color32::TRANSPARENT, p.text_secondary)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    if border != Color32::TRANSPARENT {
        painter.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0_f32, border),
            StrokeKind::Inside,
        );
    }

    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        Vec2::splat(15.0),
    );
    paint_icon(painter, icon_rect, icon, if active { p.accent } else { fg });

    let text_pos = Pos2::new(rect.left() + 31.0, rect.center().y - galley.size().y * 0.5);
    painter.galley(text_pos, galley, fg);

    if active {
        let bar = Rect::from_min_max(
            Pos2::new(rect.left() + 12.0, rect.bottom() - 2.5),
            Pos2::new(rect.right() - 12.0, rect.bottom() - 0.5),
        );
        painter.rect_filled(bar, CornerRadius::same(2), p.accent);
    }

    resp
}

/// Compact segmented `Simple | Advanced` switch for the top header.
/// Returns `true` if the user toggled modes.
pub fn mode_toggle(ui: &mut Ui, p: &Palette, advanced: &mut bool) -> bool {
    let mut changed = false;
    Frame::new()
        .fill(p.bg_canvas)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (label, target, tip) in [
                    (
                        "Simple",
                        false,
                        "Guided 4-step workflow: setup, install, run, and view your latest result",
                    ),
                    (
                        "Advanced",
                        true,
                        "Full workspace: multi-port profiles, batch queue, A/B compare, CSV matrix & verifier",
                    ),
                ] {
                    let active = *advanced == target;
                    let font = font_semibold(12.2);
                    let galley = ui
                        .painter()
                        .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
                    let desired = Vec2::new(galley.size().x + 22.0, 26.0);
                    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let (bg, fg) = if active {
                        (p.accent_fill, p.on_accent)
                    } else if resp.hovered() {
                        (p.bg_elevated, p.text_primary)
                    } else {
                        (Color32::TRANSPARENT, p.text_secondary)
                    };
                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
                    }
                    let text_pos = Pos2::new(
                        rect.center().x - galley.size().x * 0.5,
                        rect.center().y - galley.size().y * 0.5,
                    );
                    ui.painter().galley(text_pos, galley, fg);
                    if resp.on_hover_text(tip).clicked() && !active {
                        *advanced = target;
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// High-prominence filled CTA button with vector icon.
pub fn primary_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
    emerald: bool,
    height: f32,
) -> bool {
    let font = font_semibold(13.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let icon_w = if icon.is_some() { 22.0 } else { 0.0 };
    let min_w = if height >= 36.0 { 130.0 } else { 78.0 };
    let desired = Vec2::new((galley.size().x + icon_w + 26.0).max(min_w), height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (base, hover, ink) = if emerald {
        (p.emerald_fill, p.emerald_fill_hover, p.on_semantic)
    } else {
        (p.accent_fill, p.accent_fill_hover, p.on_accent)
    };
    let (bg, fg, border) = if !enabled {
        (p.bg_surface_alt, p.text_dim, p.border_subtle)
    } else if resp.is_pointer_button_down_on() {
        (base, ink, base)
    } else if resp.hovered() {
        (hover, ink, hover)
    } else {
        (base, ink, base)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let total_w = galley.size().x + icon_w;
    let mut x = rect.center().x - total_w * 0.5;
    if let Some(ic) = icon {
        let icon_rect =
            Rect::from_center_size(Pos2::new(x + 7.5, rect.center().y), Vec2::splat(14.0));
        paint_icon(painter, icon_rect, ic, fg);
        x += icon_w;
    }
    painter.galley(
        Pos2::new(x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );

    enabled && resp.clicked()
}

/// Crisp bordered secondary button with optional vector icon.
pub fn secondary_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
    height: f32,
) -> bool {
    let font = font_semibold(12.8);
    let fg_color = if enabled { p.text_primary } else { p.text_dim };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, fg_color);
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let desired = Vec2::new(galley.size().x + icon_w + 24.0, height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, border) = if !enabled {
        (p.bg_surface_alt, p.border_subtle)
    } else if resp.hovered() {
        (p.bg_elevated, p.border_strong)
    } else {
        (p.bg_surface_alt, p.border_subtle)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let total_w = galley.size().x + icon_w;
    let mut x = rect.center().x - total_w * 0.5;
    if let Some(ic) = icon {
        let icon_rect =
            Rect::from_center_size(Pos2::new(x + 7.0, rect.center().y), Vec2::splat(13.5));
        paint_icon(painter, icon_rect, ic, fg_color);
        x += icon_w;
    }
    painter.galley(
        Pos2::new(x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg_color,
    );

    enabled && resp.clicked()
}

/// Crimson-accented danger button (for Cancel / Uninstall / Abort actions).
pub fn danger_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
    filled: bool,
    height: f32,
) -> bool {
    let font = font_semibold(13.0);
    let fg = if !enabled {
        p.text_dim
    } else if filled {
        p.on_semantic
    } else {
        p.rose
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let desired = Vec2::new(galley.size().x + icon_w + 26.0, height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, border) = if !enabled {
        (p.bg_surface_alt, p.border_subtle)
    } else if filled {
        let b = if resp.hovered() {
            p.rose_fill_hover
        } else {
            p.rose_fill
        };
        (b, b)
    } else if resp.hovered() {
        (p.rose_soft, p.rose)
    } else {
        (p.rose_soft, p.rose_border)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let total_w = galley.size().x + icon_w;
    let mut x = rect.center().x - total_w * 0.5;
    if let Some(ic) = icon {
        let icon_rect =
            Rect::from_center_size(Pos2::new(x + 7.0, rect.center().y), Vec2::splat(13.5));
        paint_icon(painter, icon_rect, ic, fg);
        x += icon_w;
    }
    painter.galley(
        Pos2::new(x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );

    enabled && resp.clicked()
}

/// Interactive external link pill (never renders the raw URL text; displays a
/// clean label + icon + crisp external-link indicator + hover tooltip).
pub fn link_pill(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Icon,
    tone: Tone,
    tooltip: &str,
) -> bool {
    let (fg, bg, border) = tone.colors(p);
    let font = font_semibold(12.5);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let desired = Vec2::new(galley.size().x + 48.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let fill = if resp.hovered() {
        Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), if p.dark { 44 } else { 26 })
    } else {
        bg
    };
    let stroke_col = if resp.hovered() { fg } else { border };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(16), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(16),
        Stroke::new(1.0_f32, stroke_col),
        StrokeKind::Inside,
    );

    let left_icon = Rect::from_center_size(
        Pos2::new(rect.left() + 16.0, rect.center().y),
        Vec2::splat(14.0),
    );
    paint_icon(painter, left_icon, icon, fg);

    painter.galley(
        Pos2::new(rect.left() + 28.0, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );

    let right_icon = Rect::from_center_size(
        Pos2::new(rect.right() - 13.0, rect.center().y),
        Vec2::splat(10.5),
    );
    paint_icon(painter, right_icon, Icon::ExternalLink, fg);

    resp.on_hover_text(tooltip).clicked()
}

/// Compact square icon toggle button (used for Dark/Light theme switcher).
pub fn icon_button(ui: &mut Ui, p: &Palette, icon: Icon, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if resp.hovered() {
        p.bg_elevated
    } else {
        p.bg_surface_alt
    };
    let border = if resp.hovered() {
        p.border_strong
    } else {
        p.border_subtle
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    paint_icon(
        painter,
        Rect::from_center_size(rect.center(), Vec2::splat(15.0)),
        icon,
        p.text_primary,
    );
    resp.on_hover_text(tooltip).clicked()
}

/// Compact 24x24 icon action button for inline list controls (queue reorder/remove).
pub fn mini_icon_button(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    enabled: bool,
    danger: bool,
    tooltip: &str,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let fg = if !enabled {
        p.text_dim
    } else if danger && resp.hovered() {
        p.rose
    } else if resp.hovered() {
        p.text_primary
    } else {
        p.text_secondary
    };
    let bg = if enabled && resp.hovered() {
        if danger { p.rose_soft } else { p.bg_elevated }
    } else {
        Color32::TRANSPARENT
    };
    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, CornerRadius::same(6), bg);
    }
    paint_icon(
        painter,
        Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
        icon,
        fg,
    );
    enabled && resp.on_hover_text(tooltip).clicked()
}

/// Modern horizontal telemetry gauge bar with optional threshold tick mark.
pub fn meter_bar(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    value_text: &str,
    fraction: Option<f32>,
    threshold_frac: Option<f32>,
    bar_color: Color32,
) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(label)
                    .font(font_semibold(12.0))
                    .color(p.text_secondary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(value_text)
                        .font(font_mono(12.0))
                        .color(p.text_primary),
                );
            });
        });

        let avail_w = ui.available_width().max(80.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 8.0), Sense::hover());
        let painter = ui.painter();
        let cr = CornerRadius::same(4);
        painter.rect_filled(rect, cr, p.bg_console);
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new(1.0_f32, p.border_subtle),
            StrokeKind::Inside,
        );

        if let Some(f) = fraction {
            let clamped = f.clamp(0.0, 1.0);
            if clamped > 0.004 {
                let fill_w = (rect.width() * clamped).max(6.0).min(rect.width());
                let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
                painter.rect_filled(fill_rect, cr, bar_color);
            }
        }

        if let Some(tf) = threshold_frac {
            let tc = tf.clamp(0.02, 0.98);
            let tx = rect.left() + rect.width() * tc;
            painter.line_segment(
                [
                    Pos2::new(tx, rect.top() - 2.0),
                    Pos2::new(tx, rect.bottom() + 2.0),
                ],
                Stroke::new(1.6_f32, p.text_secondary),
            );
        }
    });
}

/// Clean KPI stat card with optional colored top accent stripe and delta badge.
pub fn kpi_tile(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    value: &str,
    sub: &str,
    accent: Color32,
    delta_badge: Option<(&str, Tone)>,
) {
    let frame_resp = Frame::new()
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    eyebrow_label(ui, p, label);
                    if let Some((delta_txt, tone)) = delta_badge {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            pill_badge(ui, p, delta_txt, tone, false);
                        });
                    }
                });
                ui.label(
                    RichText::new(value)
                        .font(font_bold(21.0))
                        .color(p.text_primary),
                );
                ui.label(
                    RichText::new(sub)
                        .font(font_regular(11.5))
                        .color(p.text_secondary),
                );
            });
        });

    // Subtle crisp top accent edge inside the card
    let r = frame_resp.response.rect;
    let strip = Rect::from_min_max(
        Pos2::new(r.left() + 12.0, r.top() + 1.0),
        Pos2::new(r.right() - 12.0, r.top() + 3.0),
    );
    ui.painter()
        .rect_filled(strip, CornerRadius::same(2), accent);
}

/// Paints a sleek linear progress bar for active multi-step benchmark series.
pub fn progress_bar(ui: &mut Ui, p: &Palette, fraction: f32, color: Color32) {
    let avail_w = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 9.0), Sense::hover());
    let painter = ui.painter();
    let cr = CornerRadius::same(5);
    painter.rect_filled(rect, cr, p.bg_console);
    painter.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0_f32, p.border_subtle),
        StrokeKind::Inside,
    );
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.005 {
        let w = (rect.width() * f).max(8.0).min(rect.width());
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(w, rect.height())),
            cr,
            color,
        );
    }
}

/// Paints a subtle horizontal divider hairline matching the palette.
pub fn hairline(ui: &mut Ui, p: &Palette) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(20.0), 1.0),
        Sense::hover(),
    );
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, p.border_subtle);
    ui.add_space(4.0);
}

/// Centered empty-state helper for tables without entries yet.
pub fn empty_state(ui: &mut Ui, p: &Palette, icon: Icon, title: &str, hint: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(28.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.bg_surface_alt);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(1.0_f32, p.border_subtle),
            StrokeKind::Inside,
        );
        paint_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(20.0)),
            icon,
            p.text_dim,
        );
        ui.add_space(10.0);
        ui.label(
            RichText::new(title)
                .font(font_semibold(14.5))
                .color(p.text_primary),
        );
        ui.add_space(3.0);
        ui.label(
            RichText::new(hint)
                .font(font_regular(12.5))
                .color(p.text_secondary),
        );
        ui.add_space(28.0);
    });
}

/// Quiet, low-contrast `?` indicator that shows a clean explanation on hover
/// without adding visual clutter when idle.
pub fn help_tip(ui: &mut Ui, p: &Palette, title: &str, body: &str) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Help);
    }
    let (bg, border, fg) = if resp.hovered() {
        (p.accent_soft, p.accent_border, p.accent)
    } else {
        (Color32::TRANSPARENT, p.border_subtle, p.text_dim)
    };
    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.circle_filled(rect.center(), 7.5, bg);
    }
    painter.circle_stroke(rect.center(), 7.5, Stroke::new(1.0_f32, border));
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        "?",
        font_semibold(10.0),
        fg,
    );

    let title_owned = title.to_owned();
    let body_owned = body.to_owned();
    let palette = *p;
    resp.on_hover_ui(move |ui| {
        ui.set_max_width(300.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(
                RichText::new(&title_owned)
                    .font(font_semibold(12.5))
                    .color(palette.text_primary),
            );
            ui.label(
                RichText::new(&body_owned)
                    .font(font_regular(11.8))
                    .color(palette.text_secondary),
            );
        });
    });
}

/// Paints a crisp numbered circular step pill (used in Launch Plan Preview).
pub fn step_badge(ui: &mut Ui, p: &Palette, step: usize, active: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    let bg = if active { p.accent_fill } else { p.accent_soft };
    let fg = if active { p.on_accent } else { p.accent };
    ui.painter().circle_filled(rect.center(), 10.5, bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        step.to_string(),
        font_semibold(11.0),
        fg,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb_channel_to_linear(c: u8) -> f64 {
        let v = f64::from(c) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(c: Color32) -> f64 {
        0.2126 * srgb_channel_to_linear(c.r())
            + 0.7152 * srgb_channel_to_linear(c.g())
            + 0.0722 * srgb_channel_to_linear(c.b())
    }

    /// True premultiplied-alpha Porter-Duff `source over destination` compositing
    /// matching `egui::Color32` storage (where `from_rgba_unmultiplied` premultiplies RGB).
    fn composite_over(fg: Color32, bg: Color32) -> Color32 {
        let a = f64::from(fg.a()) / 255.0;
        let mix = |f: u8, b: u8| -> u8 {
            (f64::from(f) + f64::from(b) * (1.0 - a))
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Color32::from_rgb(
            mix(fg.r(), bg.r()),
            mix(fg.g(), bg.g()),
            mix(fg.b(), bg.b()),
        )
    }

    fn contrast_ratio(fg: Color32, bg: Color32) -> f64 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn dark_and_light_palettes_meet_wcag_aa_contrast() {
        for (name, p) in [("dark", Palette::dark()), ("light", Palette::light())] {
            let faint_stripe = if p.dark {
                Color32::from_rgb(34, 34, 50)
            } else {
                Color32::from_rgb(232, 232, 223)
            };
            for (surf_name, surf) in [
                ("bg_canvas", p.bg_canvas),
                ("bg_header", p.bg_header),
                ("bg_surface", p.bg_surface),
                ("bg_surface_alt", p.bg_surface_alt),
                ("bg_elevated", p.bg_elevated),
                ("bg_console", p.bg_console),
                ("faint_stripe", faint_stripe),
            ] {
                for (txt_name, fg) in [
                    ("text_primary", p.text_primary),
                    ("text_secondary", p.text_secondary),
                    ("text_dim", p.text_dim),
                ] {
                    let cr = contrast_ratio(fg, surf);
                    assert!(
                        cr >= 4.5,
                        "{name}: {txt_name} on {surf_name} contrast {cr:.2} < 4.5"
                    );
                }
            }

            // Every Tone pill/callout foreground over its true premultiplied soft bg
            // AND link_pill hover fill across surface, surface_alt, and elevated containers.
            for (tone_name, tone) in [
                ("Neutral", Tone::Neutral),
                ("Accent", Tone::Accent),
                ("Success", Tone::Success),
                ("Warning", Tone::Warning),
                ("Danger", Tone::Danger),
                ("Purple", Tone::Purple),
            ] {
                let (fg, bg, _) = tone.colors(&p);
                let hover_bg = Color32::from_rgba_unmultiplied(
                    fg.r(),
                    fg.g(),
                    fg.b(),
                    if p.dark { 44 } else { 26 },
                );
                for (base_name, base) in [
                    ("bg_surface", p.bg_surface),
                    ("bg_surface_alt", p.bg_surface_alt),
                    ("bg_elevated", p.bg_elevated),
                ] {
                    let eff_bg = composite_over(bg, base);
                    let cr = contrast_ratio(fg, eff_bg);
                    assert!(
                        cr >= 4.5,
                        "{name}: Tone::{tone_name} on {base_name} contrast {cr:.2} < 4.5"
                    );
                    let eff_hover = composite_over(hover_bg, base);
                    let cr_h = contrast_ratio(fg, eff_hover);
                    assert!(
                        cr_h >= 4.5,
                        "{name}: link_pill hover Tone::{tone_name} on {base_name} contrast {cr_h:.2} < 4.5"
                    );
                }
            }

            // Selection text over accent_soft selection background
            let sel_bg = composite_over(p.accent_soft, p.bg_console);
            let sel_cr = contrast_ratio(p.text_primary, sel_bg);
            assert!(
                sel_cr >= 4.5,
                "{name}: selection contrast {sel_cr:.2} < 4.5"
            );

            // Primary volt-lime CTA buttons must maintain >= 4.5:1 contrast with dark obsidian ink
            for (btn_name, fill) in [
                ("accent_fill", p.accent_fill),
                ("accent_fill_hover", p.accent_fill_hover),
            ] {
                let cr = contrast_ratio(p.on_accent, fill);
                assert!(
                    cr >= 4.5,
                    "{name}: on_accent on {btn_name} contrast {cr:.2} < 4.5"
                );
            }
            // Semantic filled buttons (emerald / crimson) must maintain >= 4.5:1 contrast with white ink
            for (btn_name, fill) in [
                ("emerald_fill", p.emerald_fill),
                ("emerald_fill_hover", p.emerald_fill_hover),
                ("rose_fill", p.rose_fill),
                ("rose_fill_hover", p.rose_fill_hover),
            ] {
                let cr = contrast_ratio(p.on_semantic, fill);
                assert!(
                    cr >= 4.5,
                    "{name}: on_semantic on {btn_name} contrast {cr:.2} < 4.5"
                );
            }
        }
    }
}

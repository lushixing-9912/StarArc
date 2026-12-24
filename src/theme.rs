use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke,
    TextStyle, Vec2,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(245, 244, 240);
pub const SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
pub const SURFACE_SOFT: Color32 = Color32::from_rgb(249, 248, 245);
pub const TEXT: Color32 = Color32::from_rgb(31, 36, 33);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(108, 116, 111);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(154, 160, 155);
pub const LINE: Color32 = Color32::from_rgb(227, 225, 218);
pub const LINE_STRONG: Color32 = Color32::from_rgb(205, 203, 195);
pub const ACCENT: Color32 = Color32::from_rgb(47, 107, 102);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(37, 87, 82);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(231, 240, 238);
pub const ACCENT_BORDER: Color32 = Color32::from_rgb(166, 200, 195);
pub const DANGER: Color32 = Color32::from_rgb(181, 83, 60);
pub const DANGER_SOFT: Color32 = Color32::from_rgb(250, 238, 234);
pub const WARN: Color32 = Color32::from_rgb(138, 100, 32);

// 极简界面调色板：中性灰白 + 深灰，无高饱和色块
pub const MIN_BG: Color32 = Color32::from_rgb(248, 248, 246);
pub const MIN_SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
pub const MIN_TEXT: Color32 = Color32::from_rgb(32, 34, 36);
pub const MIN_MUTED: Color32 = Color32::from_rgb(110, 114, 118);
pub const MIN_FAINT: Color32 = Color32::from_rgb(156, 160, 164);
pub const MIN_LINE: Color32 = Color32::from_rgb(219, 222, 224);
pub const MIN_LINE_SOFT: Color32 = Color32::from_rgb(235, 236, 238);
pub const MIN_ACCENT: Color32 = Color32::from_rgb(45, 50, 55);
pub const MIN_ACCENT_HOVER: Color32 = Color32::from_rgb(31, 35, 39);
pub const MIN_SOFT: Color32 = Color32::from_rgb(240, 241, 242);

pub const R_CARD: u8 = 14;
pub const R_CTRL: u8 = 10;
pub const R_SMALL: u8 = 8;

fn first_font(cands: &[(&str, u32)]) -> Option<FontData> {
    for (path, index) in cands {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(FontData::from_blob(Arc::new(bytes), *index));
        }
    }
    None
}

pub fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn font(size: f32, bold: bool) -> FontId {
    FontId::new(
        size,
        if bold {
            bold_family()
        } else {
            FontFamily::Proportional
        },
    )
}

pub fn install_fonts(ctx: &egui::Context) {
    let win = "C:\\Windows\\Fonts\\";
    let noto = "/usr/share/fonts/opentype/noto/";
    let reg = first_font(&[
        (&format!("{win}msyh.ttc"), 0),
        (&format!("{win}msyh.ttf"), 0),
        (&format!("{win}simhei.ttf"), 0),
        (&format!("{noto}NotoSansCJK-Regular.ttc"), 2),
        ("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf", 0),
    ]);
    let bold = first_font(&[
        (&format!("{win}msyhbd.ttc"), 0),
        (&format!("{win}msyh.ttc"), 0),
        (&format!("{noto}NotoSansCJK-Bold.ttc"), 2),
    ]);
    let mono = first_font(&[
        (&format!("{win}consola.ttf"), 0),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
    ]);

    let mut fonts = FontDefinitions::default();
    let has_reg = reg.is_some();
    let has_bold = bold.is_some();
    let has_mono = mono.is_some();
    if let Some(fd) = reg {
        fonts.font_data.insert("cjk".into(), Arc::new(fd));
    }
    if let Some(fd) = bold {
        fonts.font_data.insert("cjk_bold".into(), Arc::new(fd));
    }
    if let Some(fd) = mono {
        fonts.font_data.insert("mono_custom".into(), Arc::new(fd));
    }

    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if has_reg {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "cjk".into());
    }
    let mon = fonts.families.entry(FontFamily::Monospace).or_default();
    if has_mono {
        mon.insert(0, "mono_custom".into());
    }
    if has_reg {
        mon.insert(1, "cjk".into());
    }

    let mut bold_family = Vec::new();
    if has_bold {
        bold_family.push("cjk_bold".into());
    }
    if has_reg {
        bold_family.push("cjk".into());
    }
    bold_family.extend(default_prop.clone());
    fonts
        .families
        .insert(FontFamily::Name("bold".into()), bold_family);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = SURFACE;
    visuals.faint_bg_color = SURFACE_SOFT;
    visuals.override_text_color = Some(TEXT);
    visuals.window_stroke = Stroke::new(1.0, LINE);
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = ACCENT;
    visuals.window_corner_radius = CornerRadius::same(R_CARD);

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = SURFACE_SOFT;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_MUTED);
    widgets.noninteractive.corner_radius = CornerRadius::same(R_CTRL);

    widgets.inactive.bg_fill = SURFACE;
    widgets.inactive.weak_bg_fill = SURFACE;
    widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    widgets.inactive.corner_radius = CornerRadius::same(R_CTRL);

    widgets.hovered.bg_fill = ACCENT_SOFT;
    widgets.hovered.weak_bg_fill = ACCENT_SOFT;
    widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_BORDER);
    widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    widgets.hovered.corner_radius = CornerRadius::same(R_CTRL);

    widgets.active.bg_fill = ACCENT_SOFT;
    widgets.active.weak_bg_fill = ACCENT_SOFT;
    widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    widgets.active.fg_stroke = Stroke::new(1.0, TEXT);
    widgets.active.corner_radius = CornerRadius::same(R_CTRL);

    widgets.open.bg_fill = SURFACE;
    widgets.open.weak_bg_fill = SURFACE;
    widgets.open.bg_stroke = Stroke::new(1.0, LINE_STRONG);
    widgets.open.fg_stroke = Stroke::new(1.0, TEXT);
    widgets.open.corner_radius = CornerRadius::same(R_CTRL);

    ctx.set_theme(egui::ThemePreference::Light);
    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = Vec2::new(10.0, 10.0);
        style.spacing.button_padding = Vec2::new(14.0, 8.0);
        style.spacing.interact_size.y = 34.0;
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(14.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(22.0, bold_family()),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
    });
}

/// 程序内绘制图标：深灰圆角方块 + 三条由长到短的浅色横线（与 assets/icon.ico 一致）。
pub fn generate_icon() -> egui::IconData {
    let size = 128usize;
    let s = size as f32;
    let mut rgba = vec![0u8; size * size * 4];
    let half = s / 2.0;
    let pad = s * 0.055;
    let box_half = half - pad;
    let radius = s * 0.20;
    let bar_radius = s * 0.075 / 2.0;
    let bars = [(0.46f32, 0.33f32), (0.34, 0.50), (0.22, 0.67)];
    let bg = [47.0f32, 52.0, 55.0];
    let fg = [245.0f32, 244.0, 240.0];
    for y in 0..size {
        for x in 0..size {
            let mut bg_cov = 0.0f32;
            let mut bar_cov = 0.0f32;
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = x as f32 + (sx as f32 + 0.5) / 3.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 3.0;
                    let dx = px - half;
                    let dy = py - half;
                    let qx = (dx.abs() - (box_half - radius)).max(0.0);
                    let qy = (dy.abs() - (box_half - radius)).max(0.0);
                    if (qx * qx + qy * qy).sqrt() - radius <= 0.0 {
                        bg_cov += 1.0;
                    }
                    for (wf, yf) in bars {
                        let bw = s * wf / 2.0;
                        let bdx = ((px - half).abs() - bw).max(0.0);
                        let bdy = py - s * yf;
                        if (bdx * bdx + bdy * bdy).sqrt() <= bar_radius {
                            bar_cov += 1.0;
                            break;
                        }
                    }
                }
            }
            bg_cov /= 9.0;
            let bar_cov = (bar_cov / 9.0 * bg_cov).min(1.0);
            let mut rgb = bg;
            for c in 0..3 {
                rgb[c] = rgb[c] * (1.0 - bar_cov) + fg[c] * bar_cov;
            }
            let i = (y * size + x) * 4;
            rgba[i] = rgb[0] as u8;
            rgba[i + 1] = rgb[1] as u8;
            rgba[i + 2] = rgb[2] as u8;
            rgba[i + 3] = (bg_cov * 255.0) as u8;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}
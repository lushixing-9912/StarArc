#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use stararc::app::{load_ui_style, StarArcApp, UiStyle};
use stararc::theme;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let _ = stararc::assoc::ensure_star_association(None);
    let icon = theme::generate_icon();
    let (mut width, mut height) = match load_ui_style() {
        UiStyle::Minimal => (520.0, 320.0),
        UiStyle::Detailed => (780.0, 640.0),
    };
    if let Ok(size) = std::env::var("STARARC_TEST_SIZE") {
        let parts: Vec<&str> = size.split(['x', 'X', ',']).collect();
        if parts.len() == 2 {
            if let (Ok(w), Ok(h)) = (parts[0].trim().parse::<f32>(), parts[1].trim().parse::<f32>()) {
                if w >= 500.0 && h >= 280.0 {
                    width = w;
                    height = h;
                }
            }
        }
    }
    let start_maximized = std::env::var_os("STARARC_TEST_MAXIMIZED").is_some();
    let viewport = egui::ViewportBuilder::default()
        .with_title("简压")
        .with_decorations(false)
        .with_resizable(true)
        .with_maximized(start_maximized)
        .with_inner_size([width, height])
        .with_min_inner_size([510.0, 280.0])
        .with_app_id("jianya")
        .with_icon(Arc::new(icon));
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "简压",
        options,
        Box::new(|cc| Ok(Box::new(StarArcApp::new(cc)))),
    )
}
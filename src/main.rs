#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use stararc::app::{load_ui_style, StarArcApp, UiStyle};
use stararc::theme;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let _ = stararc::assoc::ensure_star_association(None);
    let icon = theme::generate_icon();
    let (width, height) = match load_ui_style() {
        UiStyle::Minimal => (520.0, 380.0),
        UiStyle::Detailed => (780.0, 640.0),
    };
    let viewport = egui::ViewportBuilder::default()
        .with_title("简压")
        .with_inner_size([width, height])
        .with_min_inner_size([460.0, 320.0])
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
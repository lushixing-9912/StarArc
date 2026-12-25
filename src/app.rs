use crate::container::{create_archive_opts, star_summary, ArchiveFormat, CreateOptions, Profile};
use crate::formats::{
    describe_archive, extract_any_with_password, inspect_archive_with_password, is_archive_path,
    ArchiveInfo,
};
use crate::ops::{
    edit_archive, list_entries, merge_archive_with_ctx, repair_archive, verify_archive,
    EditOptions, EntryInfo,
};
use crate::theme::{
    self, ACCENT, ACCENT_BORDER, ACCENT_HOVER, ACCENT_SOFT, BG, DANGER, DANGER_SOFT, LINE,
    LINE_STRONG, MIN_ACCENT, MIN_ACCENT_HOVER, MIN_BG, MIN_FAINT, MIN_LINE, MIN_LINE_SOFT,
    MIN_MUTED, MIN_SOFT, MIN_SURFACE, MIN_TEXT, R_CARD, R_CTRL, R_SMALL, SURFACE, SURFACE_SOFT,
    TEXT, TEXT_FAINT, TEXT_MUTED,
};
use crate::util::{
    archive_stem, default_extract_dir, format_bytes, parent_dir, sanitize_file_stem,
    split_part_base_name, unique_path, unix_now, ProgressCtx, CANCEL_MSG,
};
use serde::{Deserialize, Serialize};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Label, Layout, Margin, Response, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, Vec2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiStyle {
    Minimal,
    Detailed,
}

struct SizeAnim {
    from: Vec2,
    to: Vec2,
    start: f64,
    duration: f32,
    /// 模式切换用轻微回弹的高度曲线；窗口自适应高度时用平稳缓出。
    spring: bool,
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn ease_out_back(t: f32, strength: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    1.0 + (strength + 1.0) * t * t * t + strength * t * t
}

impl SizeAnim {
    fn sample(&self, now: f64) -> (Vec2, f32) {
        let t = (((now - self.start) as f32) / self.duration.max(0.001)).clamp(0.0, 1.0);
        let wx = ease_in_out_cubic(t);
        let wy = if self.spring {
            ease_out_back(t, 0.45)
        } else {
            ease_out_cubic(t)
        };
        let x = self.from.x + (self.to.x - self.from.x) * wx;
        let y = (self.from.y + (self.to.y - self.from.y) * wy).max(MIN_MINIMAL_H);
        (Vec2::new(x, y), t)
    }
}

struct ModeAnim {
    start: f64,
}

impl ModeAnim {
    const DURATION: f32 = 0.34;

    fn raw(&self, now: f64) -> f32 {
        (((now - self.start) as f32) / Self::DURATION).clamp(0.0, 1.0)
    }
}

const TITLEBAR_H: f32 = 44.0;
const DETAILED_MAX_W: f32 = 920.0;
const MINIMAL_MAX_CENTER_W: f32 = 520.0;
const DETAILED_DROP_MIN_H: f32 = 128.0;
const DETAILED_BAR_BG: Color32 = Color32::from_rgb(241, 240, 235);
const MIN_MINIMAL_W: f32 = 520.0;
const MIN_MINIMAL_H: f32 = 260.0;
const MAX_MINIMAL_H: f32 = 760.0;
const MIN_MARGIN_Y: f32 = 8.0;
const DEFAULT_MINIMAL_H: f32 = 282.0;
const DEFAULT_MINIMAL_ADV_H: f32 = 412.0;

fn app_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("JianYa")
}

fn ui_style_path() -> PathBuf {
    app_data_dir().join("ui_style.txt")
}

fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

fn history_path() -> PathBuf {
    app_data_dir().join("history.json")
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedSettings {
    format: String,
    profile: String,
    repair_data: bool,
}

impl Default for SavedSettings {
    fn default() -> Self {
        Self {
            format: ArchiveFormat::Star.cli_key().into(),
            profile: Profile::Standard.cli_key().into(),
            repair_data: true,
        }
    }
}

fn parse_format_key(key: &str) -> Option<ArchiveFormat> {
    ArchiveFormat::ALL
        .iter()
        .copied()
        .find(|f| f.cli_key().eq_ignore_ascii_case(key.trim()))
}

fn load_settings() -> Result<SavedSettings, String> {
    let raw = std::fs::read_to_string(settings_path())
        .map_err(|e| format!("读取 settings.json 失败：{e}"))?;
    let parsed: SavedSettings =
        serde_json::from_str(&raw).map_err(|e| format!("解析 settings.json 失败：{e}"))?;
    Ok(parsed)
}

fn save_settings(format: ArchiveFormat, profile: Profile, repair_data: bool) {
    let saved = SavedSettings {
        format: format.cli_key().to_string(),
        profile: profile.cli_key().to_string(),
        repair_data,
    };
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&saved) {
        let _ = std::fs::write(path, text);
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
struct HistoryEntry {
    kind: String,
    message: String,
    output: String,
    unix_time: u64,
}

fn load_history() -> Vec<HistoryEntry> {
    let Ok(raw) = std::fs::read_to_string(history_path()) else {
        return Vec::new();
    };
    let mut list: Vec<HistoryEntry> = serde_json::from_str(&raw).unwrap_or_default();
    if list.len() > 8 {
        list.truncate(8);
    }
    list
}

fn save_history(list: &[HistoryEntry]) {
    let path = history_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(path, text);
    }
}

/// 新任务置顶；同一输出路径只保留最新一条，最多 8 条。
fn push_history(list: &mut Vec<HistoryEntry>, entry: HistoryEntry) {
    list.retain(|e| e.output != entry.output);
    list.insert(0, entry);
    if list.len() > 8 {
        list.truncate(8);
    }
}

fn format_history_time(unix_time: u64) -> String {
    let secs = unix_time + 8 * 3600;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60
    )
}

pub fn load_ui_style() -> UiStyle {
    match std::fs::read_to_string(ui_style_path()) {
        Ok(s) if s.trim().eq_ignore_ascii_case("detailed") => UiStyle::Detailed,
        _ => UiStyle::Minimal,
    }
}

fn save_ui_style(style: UiStyle) {
    let path = ui_style_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let value = match style {
        UiStyle::Minimal => "minimal",
        UiStyle::Detailed => "detailed",
    };
    let _ = std::fs::write(path, value);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Compress,
    Extract,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Compress,
    Extract,
    BatchExtract,
    Repair,
    Merge,
    Verify,
}

struct RunningJob {
    rx: Receiver<WorkerMsg>,
    cancel: Arc<AtomicBool>,
    kind: JobKind,
    started: Instant,
}

enum WorkerMsg {
    Progress(f32, String),
    Done(Result<JobDone, String>),
}

struct JobDone {
    message: String,
    output: PathBuf,
}

enum Tone {
    Success,
    Error,
    Info,
}

struct Status {
    tone: Tone,
    text: String,
}

pub struct StarArcApp {
    tab: Tab,
    ui_style: UiStyle,
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    output_custom: bool,
    format: ArchiveFormat,
    profile: Profile,
    archive: Option<PathBuf>,
    archive_info: Option<ArchiveInfo>,
    extract_dest: Option<PathBuf>,
    dest_custom: bool,
    job: Option<RunningJob>,
    progress: f32,
    stage: String,
    status: Option<Status>,
    last_output: Option<PathBuf>,
    screenshot_path: Option<PathBuf>,
    screenshot_frames: u32,
    screenshot_settle: u32,
    screenshot_requested: bool,
    test_cancel_at: Option<Instant>,
    test_cancel_sent: bool,
    test_switch: Option<UiStyle>,
    test_switch_done: bool,
    test_switch_at: Option<f64>,
    compress_password: String,
    extract_password: String,
    split_text: String,
    threads_text: String,
    memory_text: String,
    repair_data: bool,
    show_advanced: bool,
    edit_open: bool,
    edit_entries: Vec<EntryInfo>,
    edit_selected: Option<String>,
    edit_new_name: String,
    edit_filter: String,
    edit_message: Option<String>,
    size_anim: Option<SizeAnim>,
    mode_anim: Option<ModeAnim>,
    minimal_fit_target: Option<f32>,
    last_minimal_total_h: Option<f32>,
    last_minimal_body_h: f32,
    first_fit_done: bool,
    was_maximized: bool,
    confirm_close: bool,
    exit_after_job: bool,
    exit_requested_at: Option<Instant>,
    confirm_overwrite: Option<PathBuf>,
    help_open: bool,
    history: Vec<HistoryEntry>,
    history_open: bool,
    preview_open: bool,
    preview_entries: Vec<EntryInfo>,
    preview_filter: String,
    preview_sort_size: bool,
    preview_message: Option<String>,
}

fn is_archive_candidate(path: &Path) -> bool {
    if is_archive_path(path) {
        return true;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if split_part_base_name(name).is_none() {
        return false;
    }
    if let Some(parent) = path.parent() {
        let base = split_part_base_name(name).unwrap_or_default();
        parent.join(format!("{base}.part001")).is_file()
    } else {
        false
    }
}

fn parse_size_text(text: &str) -> Result<Option<u64>, String> {
    let s = text.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    let (num, mult) = if let Some(v) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (v, 1024u64 * 1024 * 1024)
    } else if let Some(v) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (v, 1024u64 * 1024)
    } else if let Some(v) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (v, 1024u64)
    } else if let Some(v) = s.strip_suffix('b') {
        (v, 1u64)
    } else {
        (s.as_str(), 1u64)
    };
    let value: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("无法识别分卷大小：{text}（示例：10M、512K、1G）"))?;
    if !(value.is_finite() && value > 0.0) {
        return Err("分卷大小必须大于 0".into());
    }
    let bytes = (value * mult as f64).round();
    if bytes < 1.0 || bytes > u64::MAX as f64 {
        return Err("分卷大小超出范围".into());
    }
    Ok(Some(bytes as u64))
}

impl StarArcApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let saved_settings = load_settings().unwrap_or_default();
        let saved_format = parse_format_key(&saved_settings.format).unwrap_or(ArchiveFormat::Star);
        let saved_profile =
            Profile::from_cli(&saved_settings.profile).unwrap_or(Profile::Standard);
        let mut app = Self {
            tab: Tab::Compress,
            ui_style: load_ui_style(),
            inputs: Vec::new(),
            output: None,
            output_custom: false,
            format: saved_format,
            profile: saved_profile,
            archive: None,
            archive_info: None,
            extract_dest: None,
            dest_custom: false,
            job: None,
            progress: 0.0,
            stage: String::new(),
            status: None,
            last_output: None,
            screenshot_path: std::env::var_os("STARARC_SHOT").map(PathBuf::from),
            screenshot_frames: 0,
            screenshot_settle: 0,
            screenshot_requested: false,
            test_cancel_at: None,
            test_cancel_sent: false,
            test_switch: std::env::var("STARARC_TEST_SWITCH").ok().and_then(|v| {
                if v.eq_ignore_ascii_case("detailed") {
                    Some(UiStyle::Detailed)
                } else if v.eq_ignore_ascii_case("minimal") {
                    Some(UiStyle::Minimal)
                } else {
                    None
                }
            }),
            test_switch_done: false,
            test_switch_at: None,
            compress_password: String::new(),
            extract_password: String::new(),
            split_text: String::new(),
            threads_text: String::new(),
            memory_text: String::new(),
            repair_data: saved_settings.repair_data,
            show_advanced: std::env::var("STARARC_TEST_ADV").is_ok(),
            edit_open: false,
            edit_entries: Vec::new(),
            edit_selected: None,
            edit_new_name: String::new(),
            edit_filter: String::new(),
            edit_message: None,
            size_anim: None,
            mode_anim: None,
            minimal_fit_target: None,
            last_minimal_total_h: None,
            last_minimal_body_h: 221.0,
            first_fit_done: false,
            was_maximized: false,
            confirm_close: false,
            exit_after_job: false,
            exit_requested_at: None,
            confirm_overwrite: None,
            help_open: std::env::var_os("STARARC_TEST_HELP").is_some(),
            history: load_history(),
            history_open: std::env::var_os("STARARC_TEST_HISTORY").is_some(),
            preview_open: false,
            preview_entries: Vec::new(),
            preview_filter: String::new(),
            preview_sort_size: false,
            preview_message: None,
        };
        if let Some(out) = std::env::var_os("STARARC_TEST_OUTPUT") {
            if !out.is_empty() {
                app.output = Some(PathBuf::from(out));
                app.output_custom = true;
            }
        }
        let raw_args: Vec<String> = std::env::args().skip(1).collect();
        let mut mode_extract = false;
        let mut mode_compress = false;
        let mut initial: Vec<PathBuf> = Vec::new();
        for arg in raw_args {
            match arg.as_str() {
                "--extract" => mode_extract = true,
                "--compress" => mode_compress = true,
                _ => {
                    let p = PathBuf::from(&arg);
                    if p.exists() {
                        initial.push(p);
                    }
                }
            }
        }
        if mode_extract {
            app.tab = Tab::Extract;
            if let Some(p) = initial.first().cloned() {
                app.set_archive(p);
                app.start_extract(&cc.egui_ctx);
            }
        } else if mode_compress {
            app.tab = Tab::Compress;
            app.add_inputs(initial);
            app.start_compress(&cc.egui_ctx);
        } else if !initial.is_empty() {
            app.handle_drop(initial);
        }
        if let Some(path) = std::env::var_os("STARARC_TEST_ARCHIVE") {
            let path = PathBuf::from(path);
            if path.is_file() {
                app.tab = Tab::Extract;
                app.set_archive(path);
            }
        }
        if std::env::var("STARARC_TEST_TAB").map(|v| v.eq_ignore_ascii_case("extract")).unwrap_or(false) {
            app.tab = Tab::Extract;
        }
        if std::env::var("STARARC_TEST_EDIT").is_ok() && app.archive.is_some() {
            app.open_edit_window();
            if let Ok(q) = std::env::var("STARARC_TEST_EDIT_FILTER") {
                app.edit_filter = q;
            }
        }
        if std::env::var("STARARC_TEST_PREVIEW").is_ok() && app.archive.is_some() {
            app.open_preview_window();
            if let Ok(q) = std::env::var("STARARC_TEST_PREVIEW_FILTER") {
                app.preview_filter = q;
            }
        }
        if app.show_advanced {
            let size = match app.ui_style {
                UiStyle::Minimal => egui::vec2(520.0, 480.0),
                UiStyle::Detailed => egui::vec2(780.0, 640.0),
            };
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        if std::env::var("STARARC_TEST_VERIFY").is_ok() && app.archive.is_some() {
            app.start_verify(&cc.egui_ctx);
        }
        app
    }

    fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    fn add_inputs(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            if p.exists() && !self.inputs.contains(&p) {
                self.inputs.push(p);
            }
        }
        if !self.output_custom || self.output.is_none() {
            self.refresh_default_output();
        }
    }

    fn refresh_default_output(&mut self) {
        self.output = self.default_output();
    }

    fn default_output(&self) -> Option<PathBuf> {
        let first = self.inputs.first()?;
        let dir = parent_dir(first);
        let stem = if self.inputs.len() == 1 {
            let is_dir = first.is_dir();
            let raw = first
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("归档");
            if is_dir {
                sanitize_file_stem(raw)
            } else {
                archive_stem(first)
            }
        } else {
            let folder = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(sanitize_file_stem)
                .unwrap_or_else(|| "归档".to_string());
            format!("{folder} 打包")
        };
        let target = if self.format.is_single_stream() {
            let raw = first
                .file_name()
                .and_then(|n| n.to_str())
                .map(sanitize_file_stem)
                .unwrap_or_else(|| "文件".to_string());
            dir.join(format!("{raw}.{}", self.format.extension()))
        } else {
            dir.join(format!("{stem}.{}", self.format.extension()))
        };
        Some(unique_path(&target))
    }

    fn ensure_format_extension(&self, path: PathBuf) -> PathBuf {
        self.format.ensure_extension(path)
    }

    fn single_stream_ready(&self) -> bool {
        self.inputs.len() == 1 && self.inputs[0].is_file()
    }

    fn target_size(&self, style: UiStyle, advanced: bool) -> Vec2 {
        match style {
            UiStyle::Minimal => egui::vec2(
                MIN_MINIMAL_W,
                self.minimal_fit_target.or(self.last_minimal_total_h).unwrap_or(if advanced {
                    DEFAULT_MINIMAL_ADV_H
                } else {
                    DEFAULT_MINIMAL_H
                }),
            ),
            UiStyle::Detailed => egui::vec2(780.0, 640.0),
        }
    }

    fn animate_window_size(&mut self, to: Vec2, ctx: &egui::Context, spring: bool) {
        if window_maximized(ctx) {
            self.size_anim = None;
            return;
        }
        let now = ctx.input(|i| i.time);
        let current = if let Some(anim) = &self.size_anim {
            anim.sample(now).0
        } else {
            let rect = ctx.content_rect();
            if rect.width() > 1.0 && rect.height() > 1.0 {
                rect.size()
            } else {
                to
            }
        };
        if (current - to).length() < 0.75 {
            self.size_anim = None;
            return;
        }
        self.size_anim = Some(SizeAnim {
            from: current,
            to,
            start: now,
            duration: if spring { 0.44 } else { 0.26 },
            spring,
        });
        ctx.request_repaint();
    }

    fn tick_window_animation(&mut self, ctx: &egui::Context) {
        if window_maximized(ctx) {
            self.size_anim = None;
            return;
        }
        let Some(anim) = &self.size_anim else {
            return;
        };
        let now = ctx.input(|i| i.time);
        let (size, t) = anim.sample(now);
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        if t < 1.0 {
            ctx.request_repaint_after(Duration::from_millis(8));
        } else {
            self.size_anim = None;
            ctx.request_repaint();
        }
    }

    fn modal_min_height(&self) -> Option<f32> {
        if self.edit_open {
            Some(410.0)
        } else if self.preview_open {
            Some(480.0)
        } else if self.help_open || self.history_open {
            Some(440.0)
        } else if self.confirm_overwrite.is_some() || self.confirm_close {
            Some(310.0)
        } else {
            None
        }
    }

    fn fit_minimal_window(&mut self, ctx: &egui::Context, body_height: f32) {
        if self.ui_style != UiStyle::Minimal || window_maximized(ctx) {
            return;
        }
        if self.modal_min_height().is_some() {
            self.minimal_fit_target = None;
            return;
        }
        let target_h = (body_height + TITLEBAR_H + MIN_MARGIN_Y * 2.0 + 1.0)
            .round()
            .clamp(MIN_MINIMAL_H, MAX_MINIMAL_H);
        if let Some(last) = self.minimal_fit_target {
            if (last - target_h).abs() <= 1.0 {
                self.last_minimal_total_h = Some(last);
                return;
            }
        }
        self.minimal_fit_target = Some(target_h);
        self.last_minimal_total_h = Some(target_h);
        let target = egui::vec2(MIN_MINIMAL_W, target_h);
        if !self.first_fit_done {
            self.first_fit_done = true;
            self.size_anim = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
            return;
        }
        if let Some(anim) = &self.size_anim {
            if anim.spring {
                if let Some(anim) = &mut self.size_anim {
                    anim.to = target;
                }
                ctx.request_repaint();
            } else {
                let now = ctx.input(|i| i.time);
                let current = anim.sample(now).0;
                self.size_anim = Some(SizeAnim {
                    from: current,
                    to: target,
                    start: now,
                    duration: 0.24,
                    spring: false,
                });
                ctx.request_repaint();
            }
        } else {
            self.animate_window_size(target, ctx, false);
        }
    }

    fn set_ui_style(&mut self, style: UiStyle, ctx: &egui::Context) {
        if self.ui_style == style {
            return;
        }
        if self.ui_style == UiStyle::Minimal && !window_maximized(ctx) {
            let rect = ctx.content_rect();
            if rect.height() > 1.0 {
                self.last_minimal_total_h = Some(rect.height());
            }
        }
        let now = ctx.input(|i| i.time);
        self.ui_style = style;
        self.mode_anim = Some(ModeAnim { start: now });
        self.minimal_fit_target = None;
        save_ui_style(style);
        if window_maximized(ctx) {
            self.size_anim = None;
            ctx.request_repaint();
            return;
        }
        match style {
            UiStyle::Minimal => {
                let estimated = self
                    .last_minimal_total_h
                    .unwrap_or(if self.show_advanced {
                        DEFAULT_MINIMAL_ADV_H
                    } else {
                        DEFAULT_MINIMAL_H
                    });
                self.animate_window_size(egui::vec2(MIN_MINIMAL_W, estimated), ctx, true);
            }
            UiStyle::Detailed => {
                let size = self.target_size(style, self.show_advanced);
                self.animate_window_size(size, ctx, true);
            }
        }
        ctx.request_repaint();
    }

    fn set_show_advanced(&mut self, value: bool, ctx: &egui::Context) {
        if self.show_advanced == value {
            return;
        }
        self.show_advanced = value;
        if self.ui_style == UiStyle::Minimal {
            self.minimal_fit_target = None;
            ctx.request_repaint();
        } else if !window_maximized(ctx) {
            let size = self.target_size(self.ui_style, value);
            self.animate_window_size(size, ctx, false);
        }
    }

    fn pick_input_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            self.add_inputs(files);
            self.status = None;
        }
    }

    fn pick_input_folder(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.add_inputs(vec![dir]);
            self.status = None;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.help_open {
                self.help_open = false;
                return;
            }
            if self.history_open {
                self.history_open = false;
                return;
            }
            if self.edit_open {
                self.edit_open = false;
                return;
            }
            if self.preview_open {
                self.preview_open = false;
                return;
            }
            if self.confirm_overwrite.is_some() {
                self.confirm_overwrite = None;
                return;
            }
            if self.confirm_close {
                self.confirm_close = false;
                return;
            }
            if self.is_busy() {
                if let Some(job) = &self.job {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F1)) {
            if !self.edit_open
                && !self.preview_open
                && !self.confirm_close
                && self.confirm_overwrite.is_none()
            {
                self.help_open = !self.help_open;
                return;
            }
        }
        if ctx.egui_wants_keyboard_input()
            || self.edit_open
            || self.preview_open
            || self.confirm_close
            || self.help_open
            || self.history_open
            || self.confirm_overwrite.is_some()
        {
            return;
        }
        if !self.is_busy()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Tab))
        {
            self.tab = match self.tab {
                Tab::Compress => Tab::Extract,
                Tab::Extract => Tab::Compress,
            };
        }
        if !self.is_busy()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::M))
        {
            let target = match self.ui_style {
                UiStyle::Minimal => UiStyle::Detailed,
                UiStyle::Detailed => UiStyle::Minimal,
            };
            self.set_ui_style(target, ctx);
        }
        if !self.is_busy()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O))
        {
            match self.tab {
                Tab::Compress => self.pick_input_files(),
                Tab::Extract => self.pick_archive_dialog(),
            }
        }
        if !self.is_busy()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
        {
            match self.tab {
                Tab::Compress => self.start_compress(ctx),
                Tab::Extract => self.start_extract(ctx),
            }
        }
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        if !self.help_open {
            return;
        }
        let compact = self.ui_style == UiStyle::Minimal;
        let (main, muted) = if compact {
            (MIN_TEXT, MIN_MUTED)
        } else {
            (TEXT, TEXT_MUTED)
        };
        let mut open = self.help_open;
        let mut close = false;
        egui::Window::new("快捷键与关于")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.set_min_width(330.0);
                ui.label(
                    RichText::new(format!("简压（StarArc）v{}", env!("CARGO_PKG_VERSION")))
                        .font(theme::font(15.0, true))
                        .color(main),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new("简洁、可靠的本地压缩工具。所有压缩与解压都在本机完成，不联网。")
                        .font(theme::font(12.0, false))
                        .color(muted),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("快捷键")
                        .font(theme::font(12.5, true))
                        .color(main),
                );
                ui.add_space(2.0);
                egui::Grid::new("stararc_help_shortcuts")
                    .num_columns(2)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        for (key, desc) in [
                            ("Ctrl+Enter", "开始压缩 / 解压"),
                            ("Ctrl+Tab", "切换压缩 / 解压页"),
                            ("Ctrl+O", "添加文件 / 选择压缩包"),
                            ("Ctrl+M", "切换极简 / 详细界面"),
                            ("Esc", "取消任务 / 关闭弹窗"),
                            ("F1", "打开或关闭本窗口"),
                            ("拖放文件", "拖到窗口任意位置即可添加"),
                        ] {
                            ui.label(
                                RichText::new(key)
                                    .font(theme::font(12.0, true))
                                    .color(main),
                            );
                            ui.label(
                                RichText::new(desc)
                                    .font(theme::font(12.0, false))
                                    .color(muted),
                            );
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
                if soft_button(ui, "知道了", false).clicked() {
                    close = true;
                }
            });
        self.help_open = open && !close;
    }

    fn history_window(&mut self, ctx: &egui::Context) {
        if !self.history_open {
            return;
        }
        let compact = self.ui_style == UiStyle::Minimal;
        if compact {
            ctx.all_styles_mut(apply_minimal_style_to);
        }
        let (main, muted, faint, surface, line) = if compact {
            (MIN_TEXT, MIN_MUTED, MIN_FAINT, MIN_SOFT, MIN_LINE)
        } else {
            (TEXT, TEXT_MUTED, TEXT_FAINT, SURFACE_SOFT, LINE)
        };
        let mut open = self.history_open;
        let mut close = false;
        let mut clear = false;
        let items = self.history.clone();
        egui::Window::new("最近任务")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(if compact { 430.0 } else { 470.0 })
            .show(ctx, |ui| {
                ui.set_min_width(if compact { 390.0 } else { 430.0 });
                if items.is_empty() {
                    ui.label(
                        RichText::new("还没有完成的任务记录。")
                            .font(theme::font(13.0, true))
                            .color(main),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("成功压缩、解压、修复或合并后，会自动记在这里，最多保留 8 条。")
                            .font(theme::font(12.0, false))
                            .color(muted),
                    );
                } else {
                    ui.label(
                        RichText::new(format!(
                            "最近完成的 {} 项任务 · 自动保存在本机",
                            items.len()
                        ))
                        .font(theme::font(11.0, false))
                        .color(faint),
                    );
                    ui.add_space(4.0);
                    ScrollArea::vertical()
                        .id_salt("stararc_history_scroll")
                        .max_height(190.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for item in &items {
                                Frame::new()
                                    .fill(surface)
                                    .stroke(Stroke::new(1.0, line))
                                    .corner_radius(CornerRadius::same(R_SMALL))
                                    .inner_margin(Margin::symmetric(9, 7))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&item.kind)
                                                    .font(theme::font(11.5, true))
                                                    .color(if compact { MIN_ACCENT } else { ACCENT }),
                                            );
                                            ui.label(
                                                RichText::new(format_history_time(item.unix_time))
                                                    .font(theme::font(11.0, false))
                                                    .color(faint),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let exists = Path::new(&item.output).exists();
                                                    if soft_button_styled(
                                                        ui,
                                                        "打开位置",
                                                        false,
                                                        !exists,
                                                    )
                                                    .clicked()
                                                    {
                                                        open_in_explorer(Path::new(&item.output));
                                                    }
                                                },
                                            );
                                        });
                                        ui.add(
                                            Label::new(
                                                RichText::new(&item.message)
                                                    .font(theme::font(12.0, false))
                                                    .color(main),
                                            )
                                            .wrap(),
                                        );
                                        ui.add(
                                            Label::new(
                                                RichText::new(&item.output)
                                                    .font(theme::font(10.8, false))
                                                    .color(muted),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&item.output);
                                    });
                                ui.add_space(4.0);
                            }
                        });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if !items.is_empty() && soft_button(ui, "清空记录", false).clicked() {
                        clear = true;
                    }
                    if soft_button(ui, "关闭", false).clicked() {
                        close = true;
                    }
                });
            });
        if clear {
            self.history.clear();
            save_history(&[]);
        }
        self.history_open = open && !close;
    }

    fn overwrite_modal(&mut self, ctx: &egui::Context) {
        let Some(path) = self.confirm_overwrite.clone() else {
            return;
        };
        let compact = self.ui_style == UiStyle::Minimal;
        let (main, muted) = if compact {
            (MIN_TEXT, MIN_MUTED)
        } else {
            (TEXT, TEXT_MUTED)
        };
        let mut cancel = false;
        let mut confirm = false;
        egui::Window::new("确认覆盖")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(318.0);
                ui.add_space(2.0);
                ui.label(
                    RichText::new("目标文件已存在")
                        .font(theme::font(14.0, true))
                        .color(main),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("目标文件"),
                    )
                    .font(theme::font(12.5, true))
                    .color(main),
                );
                ui.add(
                    Label::new(
                        RichText::new(path.display().to_string())
                            .font(theme::font(11.0, false))
                            .color(muted),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("继续会替换原文件内容，且无法撤销。")
                        .font(theme::font(12.0, false))
                        .color(muted),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("取消")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        cancel = true;
                    }
                    if ui
                        .button(RichText::new("覆盖并压缩").color(DANGER))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        confirm = true;
                    }
                });
            });
        if cancel {
            self.confirm_overwrite = None;
        }
        if confirm {
            self.confirm_overwrite = None;
            self.start_compress_inner(ctx, true);
        }
    }

    fn close_confirm_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm_close {
            return;
        }
        let job_name = match self.job.as_ref().map(|j| j.kind) {
            Some(JobKind::Compress) => "压缩",
            Some(JobKind::Extract) => "解压",
            Some(JobKind::BatchExtract) => "批量解压",
            Some(JobKind::Repair) => "修复",
            Some(JobKind::Merge) => "合并分卷",
            Some(JobKind::Verify) => "校验",
            None => "后台",
        };
        let mut keep_running = false;
        let mut confirm_exit = false;
        egui::Window::new("确认退出")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(306.0);
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("{job_name}任务仍在进行"))
                        .font(theme::font(14.0, true))
                        .color(if self.ui_style == UiStyle::Minimal {
                            MIN_TEXT
                        } else {
                            TEXT
                        }),
                );
                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new("直接退出会中断任务。可以继续等待，或取消任务并在安全清理后退出。")
                            .font(theme::font(12.0, false))
                            .color(if self.ui_style == UiStyle::Minimal {
                                MIN_MUTED
                            } else {
                                TEXT_MUTED
                            }),
                    )
                    .wrap(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("继续任务")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        keep_running = true;
                    }
                    if ui
                        .button(RichText::new("取消任务并退出").color(DANGER))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        confirm_exit = true;
                    }
                });
            });
        if keep_running {
            self.confirm_close = false;
        }
        if confirm_exit {
            self.confirm_close = false;
            self.exit_after_job = true;
            self.exit_requested_at = Some(Instant::now());
            if let Some(job) = &self.job {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    fn pick_output_path(&mut self) {
        let mut dlg = rfd::FileDialog::new()
            .add_filter(
                &format!("{} 文件", self.format.label()),
                &[self.format.extension()],
            )
            .set_directory(
                self.output
                    .as_ref()
                    .map(|p| parent_dir(p))
                    .unwrap_or_else(|| PathBuf::from(".")),
            );
        if let Some(p) = &self.output {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                dlg = dlg.set_file_name(name);
            }
        }
        if let Some(p) = dlg.save_file() {
            self.output = Some(self.ensure_format_extension(p));
            self.output_custom = true;
        }
    }

    fn pick_archive_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new()
            .add_filter(
                "支持的压缩包",
                &[
                    "star", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "zstd",
                ],
            )
            .pick_file()
        {
            self.set_archive(p);
        }
    }

    fn pick_extract_dest(&mut self) {
        let mut dlg = rfd::FileDialog::new();
        if let Some(d) = &self.extract_dest {
            dlg = dlg.set_directory(d);
        }
        if let Some(dir) = dlg.pick_folder() {
            self.extract_dest = Some(dir);
            self.dest_custom = true;
        }
    }

    fn set_archive(&mut self, path: PathBuf) {
        self.archive_info = inspect_archive_with_password(&path, None).ok();
        self.extract_dest = Some(unique_path(&default_extract_dir(&path)));
        self.dest_custom = false;
        self.archive = Some(path);
        self.status = None;
    }

    fn handle_drop(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.is_busy() {
            return;
        }
        if paths.len() == 1 && is_archive_candidate(&paths[0]) {
            self.tab = Tab::Extract;
            self.set_archive(paths[0].clone());
            return;
        }
        match self.tab {
            Tab::Compress => {
                self.add_inputs(paths);
                self.status = None;
            }
            Tab::Extract => {
                if let Some(p) = paths.into_iter().find(|p| is_archive_candidate(p)) {
                    self.set_archive(p);
                }
            }
        }
    }

    fn start_compress(&mut self, ctx: &egui::Context) {
        self.start_compress_inner(ctx, false);
    }

    fn start_compress_inner(&mut self, ctx: &egui::Context, overwrite_ok: bool) {
        if self.is_busy() {
            return;
        }
        let Some(output) = self.output.clone() else {
            self.status = Some(Status {
                tone: Tone::Error,
                text: "请先添加要压缩的文件或文件夹".into(),
            });
            return;
        };
        if self.format.is_single_stream() && !self.single_stream_ready() {
            self.status = Some(Status {
                tone: Tone::Error,
                text: format!(
                    "{} 只能压缩单个普通文件，请只保留一个文件",
                    self.format.label()
                ),
            });
            return;
        }
        let format = self.format;
        let output = self.ensure_format_extension(output);
        self.output = Some(output.clone());
        let mut opts = CreateOptions::default();
        if !self.compress_password.is_empty() {
            if !matches!(
                format,
                ArchiveFormat::Star | ArchiveFormat::Zip | ArchiveFormat::SevenZ
            ) {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: "当前格式不支持密码加密：仅 .star、.zip、.7z 支持".into(),
                });
                return;
            }
            opts.password = Some(self.compress_password.clone());
        }
        match parse_size_text(&self.split_text) {
            Ok(v) => opts.split_bytes = v.unwrap_or(0),
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: e,
                });
                return;
            }
        }
        let threads_trim = self.threads_text.trim();
        if !threads_trim.is_empty() {
            match threads_trim.parse::<u32>() {
                Ok(n) if n <= 64 => opts.threads = n,
                _ => {
                    self.status = Some(Status {
                        tone: Tone::Error,
                        text: "线程数请填 0–64（0 或留空表示自动）".into(),
                    });
                    return;
                }
            }
        }
        let memory_trim = self.memory_text.trim();
        if !memory_trim.is_empty() {
            match memory_trim.parse::<u32>() {
                Ok(n) if n > 0 => opts.memory_limit_mb = Some(n),
                _ => {
                    self.status = Some(Status {
                        tone: Tone::Error,
                        text: "内存上限请填写大于 0 的整数（单位 MB）".into(),
                    });
                    return;
                }
            }
        }
        opts.repair_data = self.repair_data && format == ArchiveFormat::Star;
        if !overwrite_ok && output.exists() {
            self.confirm_overwrite = Some(output);
            return;
        }
        let inputs = self.inputs.clone();
        let profile = self.profile;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx2 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
            let _ = tx2.send(WorkerMsg::Progress(f, s));
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stararc-compress".into())
            .spawn(move || {
                let progress = ProgressCtx::new(Some(cb), Some(cancel2));
                let res = create_archive_opts(
                    &inputs,
                    &output_for_job(&output),
                    format,
                    profile,
                    &opts,
                    &progress,
                )
                .map(|r| {
                    let mut message = star_summary(&r);
                    if r.parts.len() > 1 {
                        message.push_str(&format!(" · 分卷 {} 个（.part001 起）", r.parts.len()));
                    }
                    JobDone {
                        message,
                        output: r.output,
                    }
                });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Compress,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "准备压缩".into();
                self.status = None;
                self.last_output = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动压缩任务：{e}"),
                });
            }
        }
    }

    fn start_extract(&mut self, ctx: &egui::Context) {
        if self.is_busy() {
            return;
        }
        let Some(archive) = self.archive.clone() else {
            self.status = Some(Status {
                tone: Tone::Error,
                text: "请先选择要解压的压缩包".into(),
            });
            return;
        };
        let Some(dest) = self.extract_dest.clone() else {
            self.status = Some(Status {
                tone: Tone::Error,
                text: "请先选择解压位置".into(),
            });
            return;
        };
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.clone())
        };
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx2 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
            let _ = tx2.send(WorkerMsg::Progress(f, s));
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stararc-extract".into())
            .spawn(move || {
                let progress = ProgressCtx::new(Some(cb), Some(cancel2));
                let dest_for_job = dest.clone();
                let res = extract_any_with_password(
                    &archive,
                    &dest_for_job,
                    password.as_deref(),
                    &progress,
                )
                .map(|s| JobDone {
                    message: format!(
                        "已解压 {} 个文件（{} 个目录），共 {} 到 {}",
                        s.files,
                        s.dirs,
                        format_bytes(s.bytes),
                        dest_for_job
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("目标文件夹")
                    ),
                    output: dest_for_job,
                });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Extract,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "准备解压".into();
                self.status = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动解压任务：{e}"),
                });
            }
        }
    }

    fn start_verify(&mut self, ctx: &egui::Context) {
        if self.is_busy() {
            return;
        }
        let Some(archive) = self.archive.clone() else {
            self.status = Some(Status {
                tone: Tone::Error,
                text: "请先选择要校验的压缩包".into(),
            });
            return;
        };
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.clone())
        };
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx2 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
            let _ = tx2.send(WorkerMsg::Progress(f, format!("校验：{s}")));
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        let archive_name = archive
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("当前归档")
            .to_string();
        let spawned = std::thread::Builder::new()
            .name("stararc-verify".into())
            .spawn(move || {
                let progress = ProgressCtx::new(Some(cb), Some(cancel2));
                let res = verify_archive(&archive, password.as_deref(), &progress).map(|r| {
                    JobDone {
                        message: format!(
                            "校验通过：{} 个文件，{} 个目录，原始共 {}（{}）",
                            r.files,
                            r.dirs,
                            format_bytes(r.bytes),
                            archive_name
                        ),
                        output: archive.clone(),
                    }
                });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Verify,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "准备校验".into();
                self.status = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动校验任务：{e}"),
                });
            }
        }
    }

    fn start_batch_extract(&mut self, ctx: &egui::Context, archives: Vec<PathBuf>) {
        if self.is_busy() || archives.is_empty() {
            return;
        }
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.clone())
        };
        let first_parent = archives
            .first()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx3 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("stararc-batch".into())
            .spawn(move || {
                let total = archives.len();
                let mut ok = 0usize;
                let mut failed: Vec<String> = Vec::new();
                for (idx, archive) in archives.iter().enumerate() {
                    if cancel2.load(Ordering::Relaxed) {
                        break;
                    }
                    let dest = unique_path(&default_extract_dir(archive));
                    let base = idx as f32 / total as f32;
                    let span = 1.0 / total as f32;
                    let txp = tx2.clone();
                    let ctxp = ctx3.clone();
                    let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
                        let _ = txp.send(WorkerMsg::Progress(
                            base + span * f,
                            format!("[{}/{}] {s}", idx + 1, total),
                        ));
                        ctxp.request_repaint();
                    });
                    let progress = ProgressCtx::new(Some(cb), Some(cancel2.clone()));
                    let dest_for_job = dest.clone();
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        extract_any_with_password(
                            archive,
                            &dest_for_job,
                            password.as_deref(),
                            &progress,
                        )
                    }));
                    match res {
                        Ok(Ok(_)) => ok += 1,
                        Ok(Err(e)) => {
                            if e == CANCEL_MSG || cancel2.load(Ordering::Relaxed) {
                                break;
                            }
                            failed.push(format!("{}：{e}", archive.display()));
                        }
                        Err(_) => failed.push(format!("{}：解压线程异常", archive.display())),
                    }
                }
                let done = if cancel2.load(Ordering::Relaxed) {
                    Err(CANCEL_MSG.to_string())
                } else if failed.is_empty() {
                    Ok(JobDone {
                        message: format!("批量解压完成：{ok}/{total} 个归档"),
                        output: first_parent,
                    })
                } else {
                    Err(format!(
                        "批量解压：成功 {ok} 个，失败 {} 个：{}",
                        failed.len(),
                        failed.join("；")
                    ))
                };
                let _ = tx2.send(WorkerMsg::Done(done));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::BatchExtract,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "准备批量解压".into();
                self.status = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动批量解压任务：{e}"),
                });
            }
        }
    }

    fn start_repair_job(&mut self, ctx: &egui::Context, input: PathBuf, output: PathBuf) {
        if self.is_busy() {
            return;
        }
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.clone())
        };
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx2 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
            let _ = tx2.send(WorkerMsg::Progress(f, s));
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stararc-repair".into())
            .spawn(move || {
                let progress = ProgressCtx::new(Some(cb), Some(cancel2));
                let res = repair_archive(&input, &output, password.as_deref(), &progress)
                    .map(|message| JobDone { message, output });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Repair,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "准备修复".into();
                self.status = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动修复任务：{e}"),
                });
            }
        }
    }

    fn start_merge_job(&mut self, ctx: &egui::Context, input: PathBuf, output: PathBuf) {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx2 = ctx.clone();
        let cancel2 = cancel.clone();
        let tx2 = tx.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, s| {
            let _ = tx2.send(WorkerMsg::Progress(f, s));
            ctx2.request_repaint();
        });
        let ctx3 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("stararc-merge".into())
            .spawn(move || {
                let progress = ProgressCtx::new(Some(cb), Some(cancel2));
                let res = merge_archive_with_ctx(&input, &output, &progress).map(|size| JobDone {
                    message: format!(
                        "分卷合并完成：{}（{}）",
                        output.file_name().and_then(|n| n.to_str()).unwrap_or("归档"),
                        format_bytes(size)
                    ),
                    output,
                });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx3.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Merge,
                    started: Instant::now(),
                });
                self.progress = 0.0;
                self.stage = "合并分卷".into();
                self.status = None;
            }
            Err(e) => {
                self.status = Some(Status {
                    tone: Tone::Error,
                    text: format!("无法启动合并任务：{e}"),
                });
            }
        }
    }

    fn reload_edit_entries(&mut self) {
        let Some(archive) = self.archive.clone() else {
            return;
        };
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.as_str())
        };
        match list_entries(&archive, password, &ProgressCtx::silent()) {
            Ok((_, entries)) => {
                self.edit_entries = entries;
                if let Some(sel) = &self.edit_selected {
                    if !self.edit_entries.iter().any(|e| &e.name == sel) {
                        self.edit_selected = None;
                    }
                }
            }
            Err(e) => {
                self.edit_entries.clear();
                self.edit_selected = None;
                self.edit_message = Some(format!("读取条目失败：{e}"));
            }
        }
    }

    fn open_edit_window(&mut self) {
        if self.archive.is_none() {
            return;
        }
        self.edit_message = None;
        self.edit_selected = None;
        self.edit_new_name.clear();
        self.edit_filter.clear();
        self.reload_edit_entries();
        self.edit_open = true;
    }

    fn apply_edit(&mut self, opts: EditOptions) {
        let Some(archive) = self.archive.clone() else {
            return;
        };
        let mut opts = opts;
        if opts.password.is_none() && !self.extract_password.is_empty() {
            opts.password = Some(self.extract_password.clone());
        }
        match edit_archive(&archive, &opts, &ProgressCtx::silent()) {
            Ok(sum) => {
                self.edit_message = Some(format!(
                    "已保存：新增/更新 {}，删除 {}，重命名 {}",
                    sum.added, sum.deleted, sum.renamed
                ));
                let pw = if self.extract_password.is_empty() {
                    None
                } else {
                    Some(self.extract_password.as_str())
                };
                self.archive_info = inspect_archive_with_password(&archive, pw).ok();
                self.reload_edit_entries();
            }
            Err(e) => {
                self.edit_message = Some(format!("编辑失败：{e}"));
            }
        }
    }

    fn edit_window(&mut self, ctx: &egui::Context) {
        if !self.edit_open {
            return;
        }
        let busy = self.is_busy();
        if self.ui_style == UiStyle::Minimal {
            ctx.all_styles_mut(apply_minimal_style_to);
        } else {
            ctx.all_styles_mut(|style| {
                style.text_styles.insert(
                    egui::TextStyle::Heading,
                    egui::FontId::new(16.0, egui::FontFamily::Proportional),
                );
            });
        }
        let mut open = self.edit_open;
        let mut pending: Option<EditOptions> = None;
        let mut refresh = false;
        let entries = self.edit_entries.clone();
        let filtered: Vec<&EntryInfo> = entries
            .iter()
            .filter(|e| entry_matches_filter(&e.name, &self.edit_filter))
            .collect();
        let compact = self.ui_style == UiStyle::Minimal;
        egui::Window::new("编辑归档")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(if compact { 420.0 } else { 480.0 })
            .show(ctx, |ui| {
                ui.set_min_width(if compact { 380.0 } else { 440.0 });
                if let Some(msg) = &self.edit_message {
                    let color = if msg.starts_with("编辑失败")
                        || msg.starts_with("读取条目失败")
                        || msg.starts_with("请选择")
                    {
                        DANGER
                    } else {
                        ACCENT
                    };
                    ui.label(
                        RichText::new(msg)
                            .font(theme::font(12.0, false))
                            .color(color),
                    );
                }
                if !entries.is_empty() {
                    ui.horizontal(|ui| {
                        let clear_w = if self.edit_filter.is_empty() {
                            0.0
                        } else {
                            52.0
                        };
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_filter)
                                .hint_text("筛选条目名称…")
                                .desired_width((ui.available_width() - clear_w).max(160.0)),
                        );
                        if !self.edit_filter.is_empty()
                            && soft_button(ui, "清除", false).clicked()
                        {
                            self.edit_filter.clear();
                        }
                    });
                    ui.add_space(2.0);
                }
                if entries.is_empty() {
                    ui.label(
                        RichText::new("没有条目（加密归档请先在解压页填写密码）")
                            .font(theme::font(12.0, false))
                            .color(TEXT_MUTED),
                    );
                } else if filtered.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "没有匹配“{}”的条目",
                            self.edit_filter.trim()
                        ))
                        .font(theme::font(12.0, false))
                        .color(TEXT_MUTED),
                    );
                } else {
                    ui.label(
                        RichText::new(format!(
                            "显示 {} / {} 个条目",
                            filtered.len(),
                            entries.len()
                        ))
                        .font(theme::font(11.0, false))
                        .color(TEXT_FAINT),
                    );
                    ScrollArea::vertical()
                        .id_salt("edit_entries_scroll")
                        .max_height(160.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for e in &filtered {
                                let selected = self.edit_selected.as_deref() == Some(e.name.as_str());
                                let mark = if e.is_dir {
                                    format!("{}/", e.name)
                                } else {
                                    format!("{}  ({})", e.name, format_bytes(e.size))
                                };
                                if ui
                                    .selectable_label(selected, mark)
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    self.edit_selected = Some(e.name.clone());
                                    self.edit_new_name = e.name.clone();
                                }
                            }
                        });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("所选条目")
                            .font(theme::font(12.0, false))
                            .color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.edit_new_name)
                            .desired_width(180.0)
                            .hint_text("新名称"),
                    );
                    if soft_button_styled(
                        ui,
                        "重命名",
                        false,
                        busy || self.edit_selected.is_none() || self.edit_new_name.trim().is_empty(),
                    )
                    .clicked()
                    {
                        if let Some(old) = self.edit_selected.clone() {
                            let new = self.edit_new_name.trim().to_string();
                            pending = Some(EditOptions {
                                rename: vec![(old, new)],
                                ..Default::default()
                            });
                        }
                    }
                    if soft_button_styled(ui, "删除", false, busy || self.edit_selected.is_none())
                        .clicked()
                    {
                        if let Some(old) = self.edit_selected.clone() {
                            pending = Some(EditOptions {
                                delete: vec![old],
                                ..Default::default()
                            });
                        }
                    }
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if soft_button_styled(ui, "添加/更新文件…", false, busy).clicked() {
                        if let Some(f) = rfd::FileDialog::new().pick_file() {
                            pending = Some(EditOptions {
                                add: vec![f],
                                ..Default::default()
                            });
                        }
                    }
                    if soft_button_styled(ui, "添加/更新文件夹…", false, busy).clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            pending = Some(EditOptions {
                                add: vec![d],
                                ..Default::default()
                            });
                        }
                    }
                    if soft_button_styled(ui, "刷新", false, busy).clicked() {
                        refresh = true;
                    }
                    if soft_button(ui, "关闭", false).clicked() {
                        self.edit_open = false;
                    }
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new("修改会重新打包当前归档；分卷归档需先用“合并分卷”合并。")
                        .font(theme::font(11.0, false))
                        .color(TEXT_FAINT),
                );
            });
        self.edit_open = open && self.edit_open;
        if let Some(opts) = pending {
            self.apply_edit(opts);
        } else if refresh {
            self.reload_edit_entries();
        }
    }

    fn reload_preview_entries(&mut self) {
        let Some(archive) = self.archive.clone() else {
            return;
        };
        let password = if self.extract_password.is_empty() {
            None
        } else {
            Some(self.extract_password.as_str())
        };
        match list_entries(&archive, password, &ProgressCtx::silent()) {
            Ok((_, entries)) => {
                self.preview_entries = entries;
                self.preview_message = None;
            }
            Err(e) => {
                self.preview_entries.clear();
                self.preview_message = Some(format!("读取内容失败：{e}"));
            }
        }
    }

    fn open_preview_window(&mut self) {
        if self.archive.is_none() {
            return;
        }
        self.preview_filter.clear();
        self.preview_sort_size = false;
        self.preview_message = None;
        self.reload_preview_entries();
        self.preview_open = true;
    }

    fn preview_window(&mut self, ctx: &egui::Context) {
        if !self.preview_open {
            return;
        }
        let compact = self.ui_style == UiStyle::Minimal;
        if compact {
            ctx.all_styles_mut(apply_minimal_style_to);
        } else {
            ctx.all_styles_mut(|style| {
                style.text_styles.insert(
                    egui::TextStyle::Heading,
                    egui::FontId::new(16.0, egui::FontFamily::Proportional),
                );
            });
        }
        let (main, muted, faint, surface, accent) = if compact {
            (MIN_TEXT, MIN_MUTED, MIN_FAINT, MIN_SOFT, MIN_ACCENT)
        } else {
            (TEXT, TEXT_MUTED, TEXT_FAINT, SURFACE_SOFT, ACCENT)
        };
        let entries = self.preview_entries.clone();
        let (files, dirs, total_size, encrypted) = preview_stats(&entries);
        let mut filtered: Vec<&EntryInfo> = entries
            .iter()
            .filter(|e| entry_matches_filter(&e.name, &self.preview_filter))
            .collect();
        if self.preview_sort_size {
            filtered.sort_by(|a, b| {
                b.size
                    .cmp(&a.size)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        } else {
            filtered.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        }
        let busy = self.is_busy();
        let can_start = self.archive.is_some() && self.extract_dest.is_some() && !busy;
        let mut open = self.preview_open;
        let mut close = false;
        let mut start = false;
        let archive_name = self
            .archive
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("当前归档")
            .to_string();
        egui::Window::new("内容预览")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(if compact { 430.0 } else { 500.0 })
            .show(ctx, |ui| {
                ui.set_width(if compact { 398.0 } else { 468.0 });
                ui.add(
                    Label::new(
                        RichText::new(&archive_name)
                            .font(theme::font(13.0, true))
                            .color(main),
                    )
                    .truncate(),
                )
                .on_hover_text(&archive_name);
                if let Some(msg) = &self.preview_message {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(msg)
                            .font(theme::font(12.0, false))
                            .color(DANGER),
                    );
                }
                if entries.is_empty() && self.preview_message.is_none() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("归档里没有条目。")
                            .font(theme::font(12.5, false))
                            .color(muted),
                    );
                } else if !entries.is_empty() {
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} 个文件 · {} 个文件夹 · 原始共 {}",
                                files,
                                dirs,
                                format_bytes(total_size)
                            ))
                            .font(theme::font(11.0, false))
                            .color(muted),
                        );
                        if encrypted > 0 {
                            ui.label(
                                RichText::new(format!("· {encrypted} 项加密"))
                                    .font(theme::font(11.0, true))
                                    .color(accent),
                            );
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let clear_w = if self.preview_filter.is_empty() {
                            0.0
                        } else {
                            48.0
                        };
                        let sort_w = 62.0;
                        ui.add(
                            egui::TextEdit::singleline(&mut self.preview_filter)
                                .hint_text("筛选文件名…")
                                .desired_width(
                                    (ui.available_width() - clear_w - sort_w - 10.0).max(150.0),
                                ),
                        );
                        if !self.preview_filter.is_empty()
                            && soft_button(ui, "清除", false).clicked()
                        {
                            self.preview_filter.clear();
                        }
                        let sort_label = if self.preview_sort_size {
                            "按大小 ↓"
                        } else {
                            "按名称 ↓"
                        };
                        if soft_button(ui, sort_label, self.preview_sort_size)
                            .on_hover_text("切换按名称 / 按大小排序")
                            .clicked()
                        {
                            self.preview_sort_size = !self.preview_sort_size;
                        }
                    });
                    ui.add_space(2.0);
                    if filtered.is_empty() {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 220.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "没有匹配“{}”的条目",
                                        self.preview_filter.trim()
                                    ))
                                    .font(theme::font(12.0, false))
                                    .color(muted),
                                );
                            },
                        );
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "显示 {} / {} 个条目",
                                filtered.len(),
                                entries.len()
                            ))
                            .font(theme::font(10.8, false))
                            .color(faint),
                        );
                        ScrollArea::vertical()
                            .id_salt("stararc_preview_scroll")
                            .max_height(220.0)
                            .min_scrolled_height(220.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for (idx, e) in filtered.iter().enumerate() {
                                    Frame::new()
                                        .fill(if idx % 2 == 0 {
                                            surface
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .corner_radius(CornerRadius::same(3))
                                        .inner_margin(Margin::symmetric(5, 4))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(if e.is_dir {
                                                        "文件夹"
                                                    } else {
                                                        "文件"
                                                    })
                                                    .font(theme::font(10.5, false))
                                                    .color(faint),
                                                );
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        let size_text = if e.is_dir {
                                                            "—".to_string()
                                                        } else {
                                                            format_bytes(e.size)
                                                        };
                                                        ui.label(
                                                            RichText::new(size_text)
                                                                .font(theme::font(11.0, false))
                                                                .color(muted),
                                                        );
                                                        if e.encrypted {
                                                            ui.label(
                                                                RichText::new("加密")
                                                                    .font(theme::font(10.5, true))
                                                                    .color(accent),
                                                            );
                                                        }
                                                        ui.with_layout(
                                                            Layout::left_to_right(Align::Center),
                                                            |ui| {
                                                                ui.add(
                                                                    Label::new(
                                                                        RichText::new(&e.name)
                                                                            .font(theme::font(
                                                                                12.0, false,
                                                                            ))
                                                                            .color(main),
                                                                    )
                                                                    .truncate(),
                                                                )
                                                                .on_hover_text(&e.name);
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                        });
                                }
                            });
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if soft_button(ui, "关闭", false).clicked() {
                        close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if soft_button_styled(ui, "开始解压", true, !can_start)
                            .on_hover_text(if busy {
                                "任务进行中，完成后再试"
                            } else {
                                "关闭预览并开始解压"
                            })
                            .clicked()
                        {
                            start = true;
                        }
                    });
                });
            });
        self.preview_open = open && !close && !start;
        if start && !busy {
            self.start_extract(ctx);
        }
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else {
            return;
        };
        let mut finished: Option<Result<JobDone, String>> = None;
        let mut progress_update: Option<(f32, String)> = None;
        loop {
            match job.rx.try_recv() {
                Ok(WorkerMsg::Progress(f, s)) => {
                    progress_update = Some((f, s));
                }
                Ok(WorkerMsg::Done(res)) => {
                    finished = Some(res);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished = Some(Err("后台任务意外结束".into()));
                    break;
                }
            }
        }
        if let Some((f, s)) = progress_update {
            self.progress = f;
            self.stage = s;
        }
        if let Some(res) = finished {
            let kind = if let Some(j) = &self.job {
                j.kind
            } else {
                JobKind::Compress
            };
            self.job = None;
            self.progress = 0.0;
            self.stage.clear();
            match res {
                Ok(done) => {
                    let kind_label = match kind {
                        JobKind::Compress => "压缩",
                        JobKind::Extract => "解压",
                        JobKind::BatchExtract => "批量解压",
                        JobKind::Repair => "修复",
                        JobKind::Merge => "合并分卷",
                        JobKind::Verify => "验证",
                    };
                    let entry = HistoryEntry {
                        kind: kind_label.to_string(),
                        message: done.message.clone(),
                        output: done.output.to_string_lossy().replace('\\', "/"),
                        unix_time: unix_now(),
                    };
                    push_history(&mut self.history, entry);
                    save_history(&self.history);
                    self.last_output = Some(done.output.clone());
                    self.status = Some(Status {
                        tone: Tone::Success,
                        text: done.message,
                    });
                }
                Err(e) => {
                    if e == CANCEL_MSG {
                        self.status = Some(Status {
                            tone: Tone::Info,
                            text: "已取消".into(),
                        });
                    } else {
                        let prefix = match kind {
                            JobKind::Compress => "压缩失败",
                            JobKind::Extract => "解压失败",
                            JobKind::BatchExtract => "批量解压失败",
                            JobKind::Repair => "修复失败",
                            JobKind::Merge => "合并失败",
                            JobKind::Verify => "校验失败",
                        };
                        self.status = Some(Status {
                            tone: Tone::Error,
                            text: format!("{prefix}：{e}"),
                        });
                    }
                }
            }
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }

    fn compress_advanced_ui(&mut self, ui: &mut Ui, busy: bool, id_salt: &str) {
        let _ = busy;
        let format = self.format;
        let mut repair_changed = false;
        egui::Grid::new(format!("{id_salt}_adv_grid"))
            .num_columns(2)
            .spacing([8.0, 3.0])
            .show(ui, |ui| {
                ui.label("密码");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.compress_password)
                            .password(true)
                            .desired_width(150.0)
                            .hint_text("留空不加密"),
                    );
                    let hint = if matches!(
                        format,
                        ArchiveFormat::Star | ArchiveFormat::Zip | ArchiveFormat::SevenZ
                    ) {
                        "仅 STAR / ZIP / 7Z 支持加密"
                    } else {
                        "当前格式不支持加密"
                    };
                    ui.label(RichText::new(hint).small());
                });
                ui.end_row();

                ui.label("分卷大小");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.split_text)
                            .desired_width(90.0)
                            .hint_text("不分卷"),
                    );
                    ui.label(RichText::new("如 10M / 1G，留空则不分卷").small());
                });
                ui.end_row();

                ui.label("线程 / 内存");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.threads_text)
                            .desired_width(64.0)
                            .hint_text("自动"),
                    );
                    ui.label(RichText::new("线程（空=自动）  内存上限").small());
                    ui.add(
                        egui::TextEdit::singleline(&mut self.memory_text)
                            .desired_width(72.0)
                            .hint_text("不限"),
                    );
                    ui.label(RichText::new("MB").small());
                });
                ui.end_row();

                ui.label("修复数据");
                if ui
                    .checkbox(
                        &mut self.repair_data,
                        "为 .star 生成修复数据（约 3% 体积，可修复单块损坏）",
                    )
                    .changed()
                {
                    repair_changed = true;
                }
                ui.end_row();
            });
        if repair_changed {
            save_settings(self.format, self.profile, self.repair_data);
        }
    }

    fn pick_batch_extract(&mut self, ctx: &egui::Context) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "支持的压缩包",
                &[
                    "star", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz",
                    "zst", "tzst", "part001",
                ],
            )
            .pick_files()
        {
            if !files.is_empty() {
                self.start_batch_extract(ctx, files);
            }
        }
    }

    fn pick_repair_start(&mut self, ctx: &egui::Context) {
        let Some(input) = rfd::FileDialog::new()
            .add_filter(
                "可修复归档（STAR / ZIP）",
                &["star", "zip"],
            )
            .pick_file()
        else {
            return;
        };
        let parent = input.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let stem = input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("archive");
        let ext = input.extension().and_then(|s| s.to_str()).unwrap_or("");
        let default_name = if ext.is_empty() {
            format!("{stem}.repaired")
        } else {
            format!("{stem}.repaired.{ext}")
        };
        if let Some(output) = rfd::FileDialog::new()
            .set_directory(parent)
            .set_file_name(default_name)
            .save_file()
        {
            self.start_repair_job(ctx, input, output);
        }
    }

    fn pick_merge_start(&mut self, ctx: &egui::Context) {
        let Some(input) = rfd::FileDialog::new()
            .add_filter("分卷文件", &["part001", "001"])
            .pick_file()
        else {
            return;
        };
        let name = input.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
        let base = split_part_base_name(name).unwrap_or_else(|| name.to_string());
        let parent = input.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        if let Some(output) = rfd::FileDialog::new()
            .set_directory(parent)
            .set_file_name(base)
            .save_file()
        {
            self.start_merge_job(ctx, input, output);
        }
    }

fn top_bar(&mut self, ui: &mut Ui, detailed_mix: f32, is_maximized: bool, busy: bool) {
        let ctx = ui.ctx().clone();
        let mut switch_style: Option<UiStyle> = None;
        let mut new_tab: Option<Tab> = None;
        let mut open_help = false;
        let mut open_history = false;
        let mut close_window = false;
        let mut minimize_window = false;
        let mut toggle_maximize = false;

        let divider_color = mix_color(MIN_LINE, LINE, detailed_mix);
        let brand_color = mix_color(MIN_TEXT, TEXT, detailed_mix);
        let full_top = ctx.content_rect().top();
        let mut drag_left = 0.0_f32;
        let mut right_left = f32::INFINITY;

        ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let (logo_rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
            draw_logo(ui.painter(), logo_rect);
            ui.add_space(6.0);
            ui.label(
                RichText::new("简压")
                    .font(theme::font(14.0, true))
                    .color(brand_color),
            );
            ui.add_space(11.0);
            let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 16.0), Sense::hover());
            ui.painter()
                .rect_filled(sep_rect, CornerRadius::same(0), divider_color);
            ui.add_space(11.0);
            if let Some(tab) = top_tab_control(ui, self.tab, busy, detailed_mix) {
                new_tab = Some(tab);
            }

            drag_left = ui.cursor().left();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);

                let r_close = window_control_button(
                    ui,
                    WindowControl::Close,
                    false,
                    detailed_mix,
                )
                .on_hover_text("关闭");
                right_left = right_left.min(r_close.rect.left());
                let r_max = window_control_button(
                    ui,
                    WindowControl::Maximize,
                    is_maximized,
                    detailed_mix,
                )
                .on_hover_text(if is_maximized { "还原" } else { "最大化" });
                right_left = right_left.min(r_max.rect.left());
                let r_min = window_control_button(
                    ui,
                    WindowControl::Minimize,
                    false,
                    detailed_mix,
                )
                .on_hover_text("最小化");
                right_left = right_left.min(r_min.rect.left());

                ui.add_space(8.0);
                let r_help = topbar_help_button(ui, detailed_mix)
                    .on_hover_text("快捷键与关于（F1）");
                right_left = right_left.min(r_help.rect.left());
                let r_hist = topbar_history_button(ui, detailed_mix)
                    .on_hover_text("最近任务");
                right_left = right_left.min(r_hist.rect.left());

                ui.add_space(2.0);
                let to_detailed = self.ui_style == UiStyle::Minimal;
                let (id_salt, label) = if to_detailed {
                    ("to_detailed", "详细模式")
                } else {
                    ("to_minimal", "极简模式")
                };
                let r_mode = mode_switch_button(ui, id_salt, label, to_detailed, !busy);
                right_left = right_left.min(r_mode.rect.left());
                if r_mode.clicked() {
                    switch_style = Some(if to_detailed {
                        UiStyle::Detailed
                    } else {
                        UiStyle::Minimal
                    });
                }

                if r_help.clicked() {
                    open_help = true;
                }
                if r_hist.clicked() {
                    open_history = true;
                }
                if r_close.clicked() {
                    close_window = true;
                }
                if r_max.clicked() {
                    toggle_maximize = true;
                }
                if r_min.clicked() {
                    minimize_window = true;
                }
            });
        });

        if right_left.is_finite() && right_left - drag_left > 12.0 {
            let drag_rect = egui::Rect::from_min_max(
                egui::pos2(drag_left + 4.0, full_top + 5.0),
                egui::pos2(
                    (right_left - 4.0).max(drag_left + 5.0),
                    full_top + TITLEBAR_H - 5.0,
                ),
            );
            let drag_resp = ui.interact(
                drag_rect,
                egui::Id::unique("stararc_titlebar_drag"),
                Sense::click_and_drag(),
            );
            if drag_resp.double_clicked() {
                toggle_maximize = true;
            } else if drag_resp.drag_started() && !is_maximized {
                let pointer_on_edge = ctx
                    .input(|i| i.pointer.hover_pos())
                    .and_then(|p| resize_direction_at(ctx.content_rect(), p))
                    .is_some();
                if !pointer_on_edge {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
            }
        }

        if let Some(tab) = new_tab {
            self.tab = tab;
        }
        if open_help {
            self.help_open = true;
        }
        if open_history {
            self.history_open = true;
        }
        if let Some(style) = switch_style {
            self.set_ui_style(style, &ctx);
        }
        if close_window {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if minimize_window {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if toggle_maximize {
            self.size_anim = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
            ctx.request_repaint();
        }
    }

    fn compress_drop_row(&mut self, ui: &mut Ui, busy: bool) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("添加文件或文件夹")
                        .font(theme::font(14.0, true))
                        .color(TEXT),
                );
                ui.label(
                    RichText::new("拖入或点击右侧按钮选择")
                        .font(theme::font(12.0, false))
                        .color(TEXT_MUTED),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if soft_button(ui, "添加文件夹", false).clicked() && !busy {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.add_inputs(vec![dir]);
                            self.status = None;
                        }
                    }
                    if soft_button(ui, "添加文件", false).clicked() && !busy {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.add_inputs(files);
                            self.status = None;
                        }
                    }
                });
            });
        });
    }

    fn compress_drop_tall(
        &mut self,
        ui: &mut Ui,
        busy: bool,
        drag_hot: bool,
        total_selected: u64,
        total_h: f32,
    ) {
        let title = if self.inputs.is_empty() {
            "把文件或文件夹拖到这里"
        } else {
            "继续拖入文件或文件夹"
        };
        let subtitle = if self.inputs.is_empty() {
            "支持文件或文件夹，可在下方选择输出格式".to_string()
        } else {
            format!(
                "已添加 {} 项{}",
                self.inputs.len(),
                if total_selected > 0 {
                    format!(" · 文件共 {}", format_bytes(total_selected))
                } else {
                    String::new()
                }
            )
        };
        drop_card_tall(ui, drag_hot, total_h, 136.0, |ui| {
            ui.label(
                RichText::new(title)
                    .font(theme::font(15.0, true))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(subtitle)
                    .font(theme::font(12.5, false))
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(
                Vec2::new(244.0, 34.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if soft_button(ui, "添加文件", false).clicked() && !busy {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.add_inputs(files);
                            self.status = None;
                        }
                    }
                    if soft_button(ui, "添加文件夹", false).clicked() && !busy {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.add_inputs(vec![dir]);
                            self.status = None;
                        }
                    }
                    if !self.inputs.is_empty()
                        && soft_button(ui, "清空", false).clicked()
                        && !busy
                    {
                        self.inputs.clear();
                        self.output_custom = false;
                        self.output = None;
                        self.last_output = None;
                        self.status = None;
                    }
                },
            );
        });
    }

    fn compress_files_card(&mut self, ui: &mut Ui, busy: bool) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut remove_idx: Option<usize> = None;
            ScrollArea::vertical()
                .max_height(106.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for (i, path) in self.inputs.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let is_dir = path.is_dir();
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
                            draw_item_icon(ui.painter(), rect, is_dir);
                            let name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("未命名");
                            let size = std::fs::metadata(path)
                                .ok()
                                .map(|m| {
                                    if m.is_dir() {
                                        "文件夹".to_string()
                                    } else {
                                        format_bytes(m.len())
                                    }
                                })
                                .unwrap_or_else(|| "—".to_string());
                            ui.add(
                                Label::new(
                                    RichText::new(name)
                                        .font(theme::font(13.5, false))
                                        .color(TEXT),
                                )
                                .truncate(),
                            )
                            .on_hover_text(path.display().to_string());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(
                                            RichText::new("移除")
                                                .font(theme::font(12.0, false))
                                                .color(TEXT_MUTED),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_cursor(if busy {
                                        egui::CursorIcon::Default
                                    } else {
                                        egui::CursorIcon::PointingHand
                                    })
                                    .clicked()
                                {
                                    remove_idx = Some(i);
                                }
                                ui.label(
                                    RichText::new(size)
                                        .font(theme::font(12.0, false))
                                        .color(TEXT_FAINT),
                                );
                            });
                        });
                    }
                });
            if let Some(i) = remove_idx {
                self.inputs.remove(i);
                if !self.output_custom {
                    self.refresh_default_output();
                }
                self.status = None;
            }
        });
    }

    fn compress_options_block(&mut self, ui: &mut Ui, busy: bool) {
        // 输出格式与压缩档位
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("输出格式")
                        .font(theme::font(13.0, true))
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                let mut new_format = self.format;
                egui::ComboBox::from_id_salt("stararc_output_format")
                    .width(250.0)
                    .selected_text(
                        RichText::new(self.format.label())
                            .font(theme::font(12.5, false))
                            .color(TEXT),
                    )
                    .show_ui(ui, |ui| {
                        for fmt in ArchiveFormat::ALL {
                            ui.selectable_value(&mut new_format, fmt, fmt.label());
                        }
                    });
                if new_format != self.format && !busy {
                    self.format = new_format;
                    self.output_custom = false;
                    self.refresh_default_output();
                    self.status = None;
                    save_settings(self.format, self.profile, self.repair_data);
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("压缩档位")
                        .font(theme::font(13.0, true))
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                for p in [Profile::Standard, Profile::Extreme, Profile::Store] {
                    if segmented_button(ui, p.label(), self.profile == p, busy).clicked() && !busy {
                        self.profile = p;
                        self.status = None;
                        save_settings(self.format, self.profile, self.repair_data);
                    }
                }
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(self.format.profile_hint(self.profile))
                    .font(theme::font(12.0, false))
                    .color(TEXT_MUTED),
            );
            if self.format.is_single_stream()
                && !self.inputs.is_empty()
                && !self.single_stream_ready()
            {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("单文件压缩格式只支持一个普通文件：请移除其他项目或文件夹")
                        .font(theme::font(12.0, false))
                        .color(DANGER),
                );
            }
        });

        ui.add_space(2.0);

        ui.horizontal(|ui| {
            let label = if self.show_advanced {
                "收起高级选项"
            } else {
                "高级选项：加密 / 分卷 / 线程 / 修复数据"
            };
            if soft_button(ui, label, self.show_advanced).clicked() && !busy {
                let ctx = ui.ctx().clone();
                self.set_show_advanced(!self.show_advanced, &ctx);
            }
        });
        if self.show_advanced {
            ui.add_space(2.0);
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(CornerRadius::same(R_CARD))
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.compress_advanced_ui(ui, busy, "detail");
                });
        }
    }

    fn compress_save_row(&mut self, ui: &mut Ui, busy: bool) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("保存到")
                    .font(theme::font(12.5, false))
                    .color(TEXT_MUTED),
            );
            let out_text = match &self.output {
                Some(p) => {
                    let parent = parent_dir(p);
                    format!(
                        "{}\\{}",
                        elide_left(&parent.display().to_string(), 28),
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("归档")
                    )
                }
                None => "添加文件后自动选择保存位置".to_string(),
            };
            let hint = self
                .output
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            ui.add(
                Label::new(
                    RichText::new(out_text)
                        .font(theme::font(12.5, false))
                        .color(if self.output.is_some() { TEXT } else { TEXT_FAINT }),
                )
                .truncate(),
            )
            .on_hover_text(hint);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if soft_button(ui, "另存为…", false).clicked() && !busy {
                    self.pick_output_path();
                }
            });
        });
    }

    fn compress_action_block(&mut self, ui: &mut Ui, busy: bool) {
        if busy {
            progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
            if let Some(job) = &self.job {
                let cancelling = job.cancel.load(Ordering::Relaxed);
                let label = if cancelling { "正在取消…" } else { "取消" };
                if soft_button_styled(ui, label, false, cancelling)
                    .on_hover_text("取消任务（Esc）")
                    .clicked()
                    && !cancelling
                {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
        } else {
            let can_start = !self.inputs.is_empty()
                && (!self.format.is_single_stream() || self.single_stream_ready());
            if primary_button(ui, "开始压缩", can_start)
                .on_hover_text("开始压缩（Ctrl+Enter）")
                .clicked()
            {
                self.start_compress(ui.ctx());
            }
        }
        status_ui(ui, &self.status, self.last_output.as_deref());
    }

    fn detailed_drop_ui(&mut self, ui: &mut Ui, busy: bool, view_h: f32) {
        let drag_hot = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        match self.tab {
            Tab::Compress => {
                let total_selected: u64 = self
                    .inputs
                    .iter()
                    .filter_map(|p| std::fs::metadata(p).ok())
                    .map(|m| if m.is_dir() { 0 } else { m.len() })
                    .sum();
                let compact_drop = self.show_advanced && self.inputs.is_empty() && !drag_hot;
                if compact_drop {
                    self.compress_drop_row(ui, busy);
                } else {
                    let card_h = view_h.max(DETAILED_DROP_MIN_H);
                    self.compress_drop_tall(ui, busy, drag_hot, total_selected, card_h);
                }
            }
            Tab::Extract => {
                let card_h = view_h.max(DETAILED_DROP_MIN_H);
                self.extract_drop_tall(ui, busy, drag_hot, card_h);
            }
        }
    }

    fn detailed_compress_footer(&mut self, ui: &mut Ui, busy: bool) {
        if !self.inputs.is_empty() {
            self.compress_files_card(ui, busy);
            ui.add_space(2.0);
        }
        self.compress_options_block(ui, busy);
        ui.add_space(2.0);
        self.compress_save_row(ui, busy);
        ui.add_space(4.0);
        self.compress_action_block(ui, busy);
    }
    fn extract_drop_tall(&mut self, ui: &mut Ui, busy: bool, drag_hot: bool, total_h: f32) {
        let has_archive = self.archive.is_some();
        let title = if has_archive {
            "更换压缩包"
        } else {
            "把压缩包拖到这里"
        };
        let subtitle = if has_archive {
            "拖入新压缩包，或点击下方按钮选择".to_string()
        } else {
            "支持 .star 以及 ZIP / 7Z / RAR / TAR / GZ / BZ2 / XZ / ZST".to_string()
        };
        drop_card_tall(ui, drag_hot, total_h, 136.0, |ui| {
            ui.label(
                RichText::new(title)
                    .font(theme::font(15.0, true))
                    .color(TEXT),
            );
            ui.add_space(1.0);
            ui.label(
                RichText::new(subtitle)
                    .font(theme::font(12.5, false))
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            let row_w = if has_archive { 188.0 } else { 140.0 };
            ui.allocate_ui_with_layout(
                Vec2::new(row_w, 34.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if soft_button(ui, "选择压缩包", false).clicked() && !busy {
                        self.pick_archive_dialog();
                    }
                    if has_archive
                        && soft_button_styled(ui, "预览内容", false, busy).clicked()
                    {
                        self.open_preview_window();
                    }
                },
            );
        });
    }

    fn extract_archive_card(&self, ui: &mut Ui, archive: &Path) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::hover());
                draw_archive_icon(ui.painter(), rect);
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.add_space(-2.0);
                    ui.add(
                        Label::new(
                            RichText::new(
                                archive
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("压缩包"),
                            )
                            .font(theme::font(14.0, true))
                            .color(TEXT),
                        )
                        .truncate(),
                    )
                    .on_hover_text(archive.display().to_string());
                    ui.add_space(-4.0);
                    ui.label(
                        RichText::new(describe_archive(archive, self.archive_info.as_ref()))
                            .font(theme::font(12.0, false))
                            .color(TEXT_MUTED),
                    );
                });
            });
        });
    }

    fn extract_dest_card(&mut self, ui: &mut Ui, busy: bool) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("解压到")
                    .font(theme::font(13.0, true))
                    .color(TEXT_MUTED),
            );
            ui.add_space(1.0);
            ui.horizontal(|ui| {
                let dest = self
                    .extract_dest
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "选择压缩包后自动设置".into());
                ui.add(
                    Label::new(
                        RichText::new(elide_left(&dest, 52))
                            .font(theme::font(13.0, false))
                            .color(if self.extract_dest.is_some() { TEXT } else { TEXT_FAINT }),
                    )
                    .truncate(),
                )
                .on_hover_text(dest);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if soft_button(ui, "更改…", false).clicked() && !busy {
                        self.pick_extract_dest();
                    }
                });
            });
            let _ = self.dest_custom;
            ui.add_space(2.0);
            ui.label(
                RichText::new("默认解压到压缩包同目录下的同名文件夹，已存在时自动新建 (2)、(3)…")
                    .font(theme::font(11.8, false))
                    .color(TEXT_FAINT),
            );
        });
    }

    fn extract_tools_card(&mut self, ui: &mut Ui, busy: bool) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("密码")
                        .font(theme::font(13.0, true))
                        .color(TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.extract_password)
                        .password(true)
                        .desired_width(180.0)
                        .hint_text("输入密码（可选）"),
                );
                ui.label(
                    RichText::new("支持 STAR / ZIP / 7Z 密码解压")
                        .font(theme::font(11.5, false))
                        .color(TEXT_FAINT),
                );
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if soft_button_styled(ui, "批量解压…", false, busy).clicked() {
                    self.pick_batch_extract(ui.ctx());
                }
                if soft_button_styled(ui, "编辑归档…", false, busy || self.archive.is_none())
                    .clicked()
                {
                    self.open_edit_window();
                }
                if soft_button_styled(ui, "验证归档…", false, busy || self.archive.is_none())
                    .on_hover_text("解出到临时目录校验完整性，不改动归档")
                    .clicked()
                {
                    let ctx = ui.ctx().clone();
                    self.start_verify(&ctx);
                }
                if soft_button_styled(ui, "修复归档…", false, busy).clicked() {
                    self.pick_repair_start(ui.ctx());
                }
                if soft_button_styled(ui, "合并分卷…", false, busy).clicked() {
                    self.pick_merge_start(ui.ctx());
                }
            });
        });
    }

    fn extract_action_block(&mut self, ui: &mut Ui, busy: bool) {
        if busy {
            progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
            if let Some(job) = &self.job {
                let cancelling = job.cancel.load(Ordering::Relaxed);
                let label = if cancelling { "正在取消…" } else { "取消" };
                if soft_button_styled(ui, label, false, cancelling)
                    .on_hover_text("取消任务（Esc）")
                    .clicked()
                    && !cancelling
                {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
        } else if primary_button(
            ui,
            "开始解压",
            self.archive.is_some() && self.extract_dest.is_some(),
        )
        .on_hover_text("开始解压（Ctrl+Enter）")
        .clicked()
        {
            self.start_extract(ui.ctx());
        }
        status_ui(ui, &self.status, self.last_output.as_deref());
    }

    fn detailed_extract_footer(&mut self, ui: &mut Ui, busy: bool) {
        let archive = self.archive.clone();
        if let Some(archive) = &archive {
            self.extract_archive_card(ui, archive);
            ui.add_space(2.0);
        }
        self.extract_dest_card(ui, busy);
        ui.add_space(2.0);
        self.extract_tools_card(ui, busy);
        ui.add_space(4.0);
        self.extract_action_block(ui, busy);
    }
    fn minimal_ui(&mut self, ui: &mut Ui) {
        apply_minimal_style(ui);
        let busy = self.is_busy();
        let drag_hot = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        match self.tab {
            Tab::Compress => self.minimal_compress_ui(ui, busy, drag_hot),
            Tab::Extract => self.minimal_extract_ui(ui, busy, drag_hot),
        }
    }

    fn minimal_compress_ui(&mut self, ui: &mut Ui, busy: bool, drag_hot: bool) {
        let total_selected: u64 = self
            .inputs
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| if m.is_dir() { 0 } else { m.len() })
            .sum();

        let input_fill = if drag_hot { MIN_SOFT } else { MIN_SURFACE };
        let input_border = if drag_hot { MIN_ACCENT } else { MIN_LINE };
        Frame::new()
            .fill(input_fill)
            .stroke(Stroke::new(if drag_hot { 1.5 } else { 1.0 }, input_border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.inputs.is_empty() {
                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("拖入文件或文件夹")
                                .font(theme::font(12.5, false))
                                .color(MIN_MUTED),
                        );
                        ui.add_space(4.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(162.0, 26.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                if minimal_small_button(ui, "添加文件", !busy).clicked() {
                                    self.pick_input_files();
                                }
                                if minimal_small_button(ui, "添加文件夹", !busy).clicked() {
                                    self.pick_input_folder();
                                }
                            },
                        );
                    });
                    ui.add_space(10.0);
                } else {
                    let mut remove_idx: Option<usize> = None;
                    ScrollArea::vertical()
                        .max_height(80.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (i, path) in self.inputs.iter().enumerate() {
                                let name = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("未命名");
                                let size = std::fs::metadata(path)
                                    .ok()
                                    .map(|m| {
                                        if m.is_dir() {
                                            "文件夹".to_string()
                                        } else {
                                            format_bytes(m.len())
                                        }
                                    })
                                    .unwrap_or_else(|| "—".to_string());
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if minimal_link_button(ui, "×", !busy)
                                            .on_hover_text("移除")
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                        ui.label(
                                            RichText::new(size)
                                                .font(theme::font(11.0, false))
                                                .color(MIN_FAINT),
                                        );
                                        ui.with_layout(
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(name)
                                                            .font(theme::font(12.0, false))
                                                            .color(MIN_TEXT),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(path.display().to_string());
                                            },
                                        );
                                    });
                                });
                            }
                        });
                    if let Some(i) = remove_idx {
                        self.inputs.remove(i);
                        if !self.output_custom {
                            self.refresh_default_output();
                        }
                        self.status = None;
                    }
                    ui.add_space(1.0);
                    ui.horizontal(|ui| {
                        if minimal_link_button(ui, "＋ 文件", !busy).clicked() {
                            self.pick_input_files();
                        }
                        if minimal_link_button(ui, "＋ 文件夹", !busy).clicked() {
                            self.pick_input_folder();
                        }
                        if minimal_link_button(ui, "清空", !busy).clicked() {
                            self.inputs.clear();
                            self.output_custom = false;
                            self.output = None;
                            self.last_output = None;
                            self.status = None;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} 项 · {}",
                                    self.inputs.len(),
                                    format_bytes(total_selected)
                                ))
                                .font(theme::font(11.0, false))
                                .color(MIN_FAINT),
                            );
                        });
                    });
                }
            });

        ui.add_space(2.0);

        // 格式与档位：两个小下拉框并排
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("格式")
                    .font(theme::font(11.5, false))
                    .color(MIN_MUTED),
            );
            let mut new_format = self.format;
            egui::ComboBox::from_id_salt("min_format")
                .width(138.0)
                .selected_text(
                    RichText::new(self.format.short_label())
                        .font(theme::font(12.0, false))
                        .color(MIN_TEXT),
                )
                .show_ui(ui, |ui| {
                    for fmt in ArchiveFormat::ALL {
                        ui.selectable_value(&mut new_format, fmt, fmt.short_label());
                    }
                });
            if new_format != self.format && !busy {
                self.format = new_format;
                self.output_custom = false;
                self.refresh_default_output();
                self.status = None;
                save_settings(self.format, self.profile, self.repair_data);
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("档位")
                    .font(theme::font(11.5, false))
                    .color(MIN_MUTED),
            );
            let mut new_profile = self.profile;
            egui::ComboBox::from_id_salt("min_profile")
                .width(70.0)
                .selected_text(
                    RichText::new(self.profile.label())
                        .font(theme::font(12.0, false))
                        .color(MIN_TEXT),
                )
                .show_ui(ui, |ui| {
                    for p in [Profile::Standard, Profile::Extreme, Profile::Store] {
                        ui.selectable_value(&mut new_profile, p, p.label());
                    }
                });
            if new_profile != self.profile && !busy {
                self.profile = new_profile;
                self.status = None;
                save_settings(self.format, self.profile, self.repair_data);
            }
        });

        if self.format.is_single_stream()
            && !self.inputs.is_empty()
            && !self.single_stream_ready()
        {
            ui.label(
                RichText::new("单文件格式只能压一个文件")
                    .font(theme::font(11.0, false))
                    .color(DANGER),
            );
        }

        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if self.show_advanced {
                    "收起选项"
                } else {
                    "更多选项"
                };
                if minimal_expand_button(ui, label, self.show_advanced, !busy).clicked() {
                    let ctx = ui.ctx().clone();
                    self.set_show_advanced(!self.show_advanced, &ctx);
                }
            });
        });
        if self.show_advanced {
            Frame::new()
                .fill(MIN_SURFACE)
                .stroke(Stroke::new(1.0, MIN_LINE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.compress_advanced_ui(ui, busy, "min");
                });
            ui.add_space(2.0);
        }

        // 保存位置
        let (path_text, path_hint, path_color) = match &self.output {
            Some(p) => {
                let parent = parent_dir(p);
                (
                    format!(
                        "{}\\{}",
                        elide_left(&parent.display().to_string(), 24),
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("归档")
                    ),
                    p.display().to_string(),
                    MIN_TEXT,
                )
            }
            None => (
                "添加文件后自动选择".to_string(),
                String::new(),
                MIN_FAINT,
            ),
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("保存")
                    .font(theme::font(11.5, false))
                    .color(MIN_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if minimal_link_button(ui, "更改", !busy)
                    .on_hover_text("另存为…")
                    .clicked()
                {
                    self.pick_output_path();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        Label::new(
                            RichText::new(path_text)
                                .font(theme::font(11.5, false))
                                .color(path_color),
                        )
                        .truncate(),
                    )
                    .on_hover_text(path_hint);
                });
            });
        });

        ui.add_space(2.0);

        if busy {
            minimal_progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
        } else {
            if let Some(st) = &self.status {
                minimal_status_ui(ui, st, self.last_output.as_deref());
                ui.add_space(2.0);
            }
            let can_start = !self.inputs.is_empty()
                && (!self.format.is_single_stream() || self.single_stream_ready());
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if minimal_primary_button(ui, "压缩", can_start)
                        .on_hover_text("开始压缩（Ctrl+Enter）")
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.start_compress(&ctx);
                    }
                });
            });
        }
    }

    fn minimal_extract_ui(&mut self, ui: &mut Ui, busy: bool, drag_hot: bool) {
        let border = if drag_hot { MIN_ACCENT } else { MIN_LINE };
        let archive_view = self.archive.as_ref().map(|archive| {
            (
                archive
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("压缩包")
                    .to_string(),
                archive.display().to_string(),
                describe_archive(archive, self.archive_info.as_ref()),
            )
        });
        Frame::new()
            .fill(if drag_hot { MIN_SOFT } else { MIN_SURFACE })
            .stroke(Stroke::new(if drag_hot { 1.5 } else { 1.0 }, border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some((name, path_hint, desc)) = &archive_view {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if minimal_link_button(ui, "更换", !busy).clicked() {
                                self.pick_archive_dialog();
                            }
                            if minimal_link_button(ui, "预览", !busy)
                                .on_hover_text("查看归档内容清单")
                                .clicked()
                            {
                                self.open_preview_window();
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.vertical(|ui| {
                                    ui.add(
                                        Label::new(
                                            RichText::new(name.clone())
                                                .font(theme::font(12.5, true))
                                                .color(MIN_TEXT),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(path_hint.clone());
                                    ui.label(
                                        RichText::new(desc.clone())
                                            .font(theme::font(11.0, false))
                                            .color(MIN_MUTED),
                                    );
                                });
                            });
                        });
                    });
                } else {
                    ui.add_space(14.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("拖入压缩包")
                                .font(theme::font(12.5, false))
                                .color(MIN_MUTED),
                        );
                        ui.add_space(4.0);
                        if minimal_small_button(ui, "选择压缩包", !busy).clicked() {
                            self.pick_archive_dialog();
                        }
                    });
                    ui.add_space(14.0);
                }
            });

        ui.add_space(2.0);

        let (dest_text, dest_hint, dest_color) = match &self.extract_dest {
            Some(p) => (
                elide_left(&p.display().to_string(), 46),
                p.display().to_string(),
                MIN_TEXT,
            ),
            None => (
                "选择压缩包后自动设置".to_string(),
                String::new(),
                MIN_FAINT,
            ),
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("解压到")
                    .font(theme::font(11.5, false))
                    .color(MIN_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if minimal_link_button(ui, "更改", !busy)
                    .on_hover_text("更改解压位置")
                    .clicked()
                {
                    self.pick_extract_dest();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        Label::new(
                            RichText::new(dest_text)
                                .font(theme::font(11.5, false))
                                .color(dest_color),
                        )
                        .truncate(),
                    )
                    .on_hover_text(dest_hint);
                });
            });
        });

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("密码")
                    .font(theme::font(11.5, false))
                    .color(MIN_MUTED),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.extract_password)
                    .password(true)
                    .desired_width(150.0)
                    .hint_text("加密归档密码（可选）"),
            );
        });
        ui.horizontal(|ui| {
            if minimal_link_button(ui, "批量解压…", !busy).clicked() {
                let ctx = ui.ctx().clone();
                self.pick_batch_extract(&ctx);
            }
            if minimal_link_button(ui, "编辑…", !busy && self.archive.is_some()).clicked() {
                self.open_edit_window();
            }
            if minimal_link_button(ui, "验证…", !busy && self.archive.is_some())
                .on_hover_text("校验归档完整性，不改动原文件")
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.start_verify(&ctx);
            }
            if minimal_link_button(ui, "修复…", !busy).clicked() {
                let ctx = ui.ctx().clone();
                self.pick_repair_start(&ctx);
            }
            if minimal_link_button(ui, "合并分卷…", !busy).clicked() {
                let ctx = ui.ctx().clone();
                self.pick_merge_start(&ctx);
            }
        });

        ui.add_space(2.0);

        if busy {
            minimal_progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
        } else {
            if let Some(st) = &self.status {
                minimal_status_ui(ui, st, self.last_output.as_deref());
                ui.add_space(2.0);
            }
            let can_start = self.archive.is_some() && self.extract_dest.is_some();
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if minimal_primary_button(ui, "解压", can_start)
                        .on_hover_text("开始解压（Ctrl+Enter）")
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.start_extract(&ctx);
                    }
                });
            });
        }
    }
}

fn output_for_job(path: &Path) -> PathBuf {
    path.to_path_buf()
}

impl eframe::App for StarArcApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let fill = match self.ui_style {
            UiStyle::Detailed => BG,
            UiStyle::Minimal => MIN_BG,
        };
        fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        match self.ui_style {
            UiStyle::Minimal => ctx.all_styles_mut(apply_minimal_style_to),
            UiStyle::Detailed => ctx.all_styles_mut(theme::apply_detailed_style_to),
        }
        if std::env::var_os("STARARC_TEST_HOVER").is_some() {
            ctx.input_mut(|i| {
                if i.raw.hovered_files.is_empty() {
                    i.raw.hovered_files.push(egui::HoveredFile {
                        path: Some(PathBuf::from("demo.txt")),
                        mime: "text/plain".to_string(),
                    });
                }
            });
        }
        let is_maximized = window_maximized(&ctx);
        if is_maximized {
            self.size_anim = None;
        }
        if is_maximized && !self.was_maximized {
            self.was_maximized = true;
            self.minimal_fit_target = None;
        } else if !is_maximized && self.was_maximized {
            self.was_maximized = false;
            if self.ui_style == UiStyle::Detailed {
                let rect = ctx.content_rect();
                if rect.width() < 640.0 || rect.height() < 460.0 {
                    let target = self.target_size(UiStyle::Detailed, self.show_advanced);
                    self.animate_window_size(target, &ctx, true);
                }
            } else {
                self.minimal_fit_target = None;
            }
        }
        self.tick_window_animation(&ctx);
        if self.ui_style == UiStyle::Minimal && !is_maximized {
            if let Some(need_h) = self.modal_min_height() {
                let cur_h = ctx.content_rect().height();
                if cur_h + 2.0 < need_h && self.size_anim.is_none() {
                    self.animate_window_size(egui::vec2(MIN_MINIMAL_W, need_h), &ctx, false);
                }
            }
        }
        if self.job.is_some() && !self.test_cancel_sent {
            if let Ok(ms_text) = std::env::var("STARARC_TEST_CANCEL_MS") {
                let ms = ms_text.parse::<u64>().unwrap_or(0);
                let started = *self.test_cancel_at.get_or_insert_with(Instant::now);
                if started.elapsed() >= Duration::from_millis(ms) {
                    if let Some(job) = &self.job {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    self.test_cancel_sent = true;
                    if std::env::var("STARARC_TEST_EXIT_AFTER_CANCEL").is_ok() {
                        self.exit_after_job = true;
                        self.exit_requested_at = Some(Instant::now());
                    }
                } else {
                    ctx.request_repaint_after(Duration::from_millis(20));
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested())
            && self.is_busy()
            && !self.exit_after_job
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close = true;
        }
        if self.exit_after_job && !self.is_busy() {
            self.exit_after_job = false;
            self.exit_requested_at = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.exit_after_job && self.is_busy() {
            // 取消请求已发出，但底层第三方解码器可能仍需收尾：给 1.5 秒体面退出窗口，
            // 超时后直接关闭窗口，绝不让“取消任务并退出”卡死。
            let waited = self
                .exit_requested_at
                .map(|t| t.elapsed())
                .unwrap_or_default();
            if waited >= Duration::from_millis(1500) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.handle_drop(dropped);
        }
        self.poll_job(&ctx);
        self.handle_shortcuts(&ctx);
        if let Some(target) = self.test_switch {
            if self.screenshot_frames >= 6 && !self.test_switch_done {
                self.test_switch_done = true;
                self.test_switch_at = Some(ctx.input(|i| i.time));
                self.set_ui_style(target, &ctx);
            }
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        if let Some(shot_path) = self.screenshot_path.clone() {
            ctx.request_repaint_after(Duration::from_millis(20));
            self.screenshot_frames += 1;
            let now = ctx.input(|i| i.time);
            if self.size_anim.is_some() || self.mode_anim.is_some() || self.test_switch.is_some() && !self.test_switch_done {
                self.screenshot_settle = 0;
            } else {
                self.screenshot_settle += 1;
            }
            let wait_idle = std::env::var("STARARC_TEST_WAIT_IDLE").is_ok();
            let shot_ready = if self.test_switch.is_some() {
                let mid_ms = std::env::var("STARARC_TEST_SWITCH_MID")
                    .ok()
                    .and_then(|v| v.parse::<f64>().ok());
                match mid_ms {
                    Some(ms) => {
                        self.test_switch_done
                            && self
                                .test_switch_at
                                .map(|t| now - t >= ms / 1000.0)
                                .unwrap_or(false)
                    }
                    None => {
                        self.test_switch_done
                            && self.mode_anim.is_none()
                            && self
                                .test_switch_at
                                .map(|t| now - t >= 0.72)
                                .unwrap_or(false)
                    }
                }
            } else {
                self.screenshot_frames >= 10
                    && self.size_anim.is_none()
                    && self.mode_anim.is_none()
                    && self.screenshot_settle >= 6
                    && (!wait_idle || !self.is_busy())
            };
            if shot_ready && !self.screenshot_requested {
                self.screenshot_requested = true;
                ctx.request_screenshot(move |img| {
                    let _ = save_color_image_bmp(&shot_path, &img);
                    std::process::exit(0);
                });
            }
        }

        let now = ctx.input(|i| i.time);
        let (mode_eased, mode_active) = if let Some(anim) = &self.mode_anim {
            let raw = anim.raw(now);
            if raw >= 1.0 {
                self.mode_anim = None;
                (1.0, false)
            } else {
                ctx.request_repaint();
                (ease_out_cubic(raw), true)
            }
        } else {
            (1.0, false)
        };
        let detailed_mix = match self.ui_style {
            UiStyle::Detailed => {
                if mode_active {
                    mode_eased
                } else {
                    1.0
                }
            }
            UiStyle::Minimal => {
                if mode_active {
                    1.0 - mode_eased
                } else {
                    0.0
                }
            }
        };
        let body_alpha = if mode_active {
            0.16 + 0.84 * mode_eased
        } else {
            1.0
        };
        let body_slide = if mode_active {
            (1.0 - mode_eased) * 10.0
        } else {
            0.0
        };
        let is_minimal = self.ui_style == UiStyle::Minimal;
        let busy = self.is_busy();
        let bar_fill = mix_color(MIN_BG, DETAILED_BAR_BG, detailed_mix);
        let panel_fill = mix_color(MIN_BG, BG, detailed_mix);
        let bar_line = mix_color(MIN_LINE, LINE, detailed_mix);

        egui::Panel::top("stararc_titlebar")
            .exact_size(TITLEBAR_H)
            .show_separator_line(false)
            .frame(Frame::new().fill(bar_fill).inner_margin(Margin::symmetric(10, 0)))
            .show(ui, |ui| {
                self.top_bar(ui, detailed_mix, is_maximized, busy);
                let full = ui.ctx().content_rect();
                let y = full.top() + TITLEBAR_H - 0.5;
                ui.painter().line_segment(
                    [egui::pos2(full.left(), y), egui::pos2(full.right(), y)],
                    Stroke::new(1.0, bar_line),
                );
            });

        if !is_minimal {
            egui::Panel::bottom("stararc_detailed_footer")
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    Frame::new()
                        .fill(panel_fill)
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 0,
                            bottom: 16,
                        }),
                )
                .show(ui, |ui| {
                    let view_w = ui.available_width();
                    let col_w = view_w.min(DETAILED_MAX_W);
                    let pad_x = ((view_w - col_w) * 0.5).max(0.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(view_w, 0.0),
                        Layout::left_to_right(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);
                            ui.add_space(pad_x);
                            ui.scope(|ui| {
                                if body_alpha < 0.999 {
                                    ui.multiply_opacity(body_alpha);
                                }
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col_w, 0.0),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        ui.set_width(col_w);
                                        ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
                                        match self.tab {
                                            Tab::Compress => {
                                                self.detailed_compress_footer(ui, busy)
                                            }
                                            Tab::Extract => {
                                                self.detailed_extract_footer(ui, busy)
                                            }
                                        }
                                    },
                                );
                            });
                        },
                    );
                });
        }

        let margin = if is_minimal {
            Margin::symmetric(12, 8)
        } else {
            Margin::symmetric(22, 16)
        };
        let mut measured_body_h = self.last_minimal_body_h;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(panel_fill).inner_margin(margin))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let view_w = ui.available_width();
                let view_h = ui.available_height();
                if is_minimal {
                    if is_maximized {
                        ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(view_w);
                                let col_w = view_w.min(MINIMAL_MAX_CENTER_W);
                                let pad_x = ((view_w - col_w) * 0.5).max(0.0);
                                let body_h = self.last_minimal_body_h.max(120.0);
                                let usable_h = (view_h - body_slide).max(0.0);
                                let pad_top = ((usable_h - body_h) * 0.5).max(0.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.add_space(pad_x);
                                    ui.vertical(|ui| {
                                        ui.set_width(col_w);
                                        ui.add_space(pad_top + body_slide);
                                        let resp = ui.scope(|ui| {
                                            if body_alpha < 0.999 {
                                                ui.multiply_opacity(body_alpha);
                                            }
                                            self.minimal_ui(ui);
                                        });
                                        measured_body_h =
                                            (resp.response.rect.height() - body_slide).max(120.0);
                                        self.last_minimal_body_h = measured_body_h;
                                    });
                                });
                            });
                    } else {
                        ScrollArea::vertical()
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if body_slide > 0.01 {
                                    ui.add_space(body_slide);
                                }
                                let resp = ui.scope(|ui| {
                                    if body_alpha < 0.999 {
                                        ui.multiply_opacity(body_alpha);
                                    }
                                    self.minimal_ui(ui);
                                });
                                measured_body_h = resp.response.rect.height().max(1.0);
                                self.last_minimal_body_h = measured_body_h;
                            });
                    }
                } else {
                    let effective_h = (view_h - body_slide).max(1.0);
                    ScrollArea::vertical()
                        .id_salt("stararc_detailed_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if body_slide > 0.01 {
                                ui.add_space(body_slide);
                            }
                            let inner_w = ui.available_width();
                            let col_w = inner_w.min(DETAILED_MAX_W);
                            let pad_x = ((inner_w - col_w) * 0.5).max(0.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(inner_w, effective_h),
                                Layout::left_to_right(Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);
                                    ui.add_space(pad_x);
                                    ui.scope(|ui| {
                                        if body_alpha < 0.999 {
                                            ui.multiply_opacity(body_alpha);
                                        }
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(col_w, effective_h),
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.set_width(col_w);
                                                ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
                                                self.detailed_drop_ui(ui, busy, effective_h);
                                            },
                                        );
                                    });
                                },
                            );
                        });
                }
            });
        if is_minimal && !is_maximized {
            self.fit_minimal_window(&ctx, measured_body_h);
        }
        self.first_fit_done = true;
        if !is_maximized {
            let border_color = mix_color(MIN_LINE, LINE_STRONG, detailed_mix);
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("stararc_window_border"),
            ));
            painter.rect_stroke(
                screen.shrink(0.5),
                CornerRadius::same(0),
                Stroke::new(1.0, border_color),
                StrokeKind::Inside,
            );
        }
        handle_window_resize(&ctx);
        if !self.confirm_close
            && !self.help_open
            && !self.history_open
            && !self.preview_open
            && self.confirm_overwrite.is_none()
        {
            drop_overlay(&ctx, self.ui_style, self.tab, busy);
        }
        self.edit_window(&ctx);
        self.preview_window(&ctx);
        self.help_window(&ctx);
        self.history_window(&ctx);
        self.overwrite_modal(&ctx);
        self.close_confirm_modal(&ctx);
    }
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

#[allow(dead_code)]
fn drop_card(ui: &mut Ui, drag_hot: bool, add: impl FnOnce(&mut Ui)) {
    let fill = if drag_hot { ACCENT_SOFT } else { SURFACE };
    let stroke = if drag_hot {
        Stroke::new(1.5, ACCENT)
    } else {
        Stroke::new(1.0, LINE_STRONG)
    };
    Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::symmetric(16, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(30.0, 24.0), Sense::hover());
                draw_drop_icon(ui.painter(), rect, if drag_hot { ACCENT } else { TEXT_MUTED });
                ui.add_space(1.0);
                add(ui);
            });
        });
}

fn drop_card_tall(
    ui: &mut Ui,
    drag_hot: bool,
    total_h: f32,
    content_h: f32,
    add: impl FnOnce(&mut Ui),
) {
    let fill = if drag_hot { ACCENT_SOFT } else { SURFACE };
    let stroke = if drag_hot {
        Stroke::new(1.5, ACCENT)
    } else {
        Stroke::new(1.0, LINE_STRONG)
    };
    Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let inner_h = (total_h - 20.0).max(84.0);
            ui.set_min_height(inner_h);
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
            let top_pad = ((inner_h - content_h) * 0.5).max(0.0);
            ui.add_space(top_pad);
            ui.vertical_centered(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(30.0, 24.0), Sense::hover());
                draw_drop_icon(ui.painter(), rect, if drag_hot { ACCENT } else { TEXT_MUTED });
                ui.add_space(1.0);
                add(ui);
            });
        });
}

fn window_maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

fn resize_direction_at(rect: egui::Rect, pos: egui::Pos2) -> Option<egui::ResizeDirection> {
    if !rect.contains(pos) {
        return None;
    }
    let edge = 7.0_f32;
    let left = pos.x - rect.left() <= edge;
    let right = rect.right() - pos.x <= edge;
    let top = pos.y - rect.top() <= edge;
    let bottom = rect.bottom() - pos.y <= edge;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(egui::ResizeDirection::NorthWest),
        (_, true, true, _) => Some(egui::ResizeDirection::NorthEast),
        (true, _, _, true) => Some(egui::ResizeDirection::SouthWest),
        (_, true, _, true) => Some(egui::ResizeDirection::SouthEast),
        (true, _, _, _) => Some(egui::ResizeDirection::West),
        (_, true, _, _) => Some(egui::ResizeDirection::East),
        (_, _, true, _) => Some(egui::ResizeDirection::North),
        (_, _, _, true) => Some(egui::ResizeDirection::South),
        _ => None,
    }
}

fn handle_window_resize(ctx: &egui::Context) {
    if window_maximized(ctx) {
        return;
    }
    let rect = ctx.content_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let Some(dir) = resize_direction_at(rect, pos) else {
        return;
    };
    ctx.set_cursor_icon(match dir {
        egui::ResizeDirection::NorthWest | egui::ResizeDirection::SouthEast => {
            egui::CursorIcon::ResizeNwSe
        }
        egui::ResizeDirection::NorthEast | egui::ResizeDirection::SouthWest => {
            egui::CursorIcon::ResizeNeSw
        }
        egui::ResizeDirection::North | egui::ResizeDirection::South => {
            egui::CursorIcon::ResizeVertical
        }
        egui::ResizeDirection::East | egui::ResizeDirection::West => {
            egui::CursorIcon::ResizeHorizontal
        }
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowControl {
    Minimize,
    Maximize,
    Close,
}

fn window_control_button(
    ui: &mut Ui,
    control: WindowControl,
    maximized: bool,
    detailed_mix: f32,
) -> Response {
    let width = if control == WindowControl::Close {
        36.0
    } else {
        32.0
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let ctx = ui.ctx().clone();
    let hover_t = ctx.animate_bool_with_time(
        response.id.with("hover"),
        response.hovered(),
        0.12,
    );
    let press_t = ctx.animate_bool_with_time(
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        0.06,
    );
    let neutral_hover = mix_color(
        Color32::from_rgb(230, 230, 226),
        Color32::from_rgb(225, 223, 217),
        detailed_mix,
    );
    let close_hover = Color32::from_rgb(196, 43, 28);
    let fill = if control == WindowControl::Close {
        mix_color(Color32::TRANSPARENT, close_hover, hover_t)
    } else {
        mix_color(Color32::TRANSPARENT, neutral_hover, hover_t)
    };
    let icon_base = mix_color(MIN_MUTED, TEXT_MUTED, detailed_mix);
    let icon_hover = if control == WindowControl::Close {
        Color32::WHITE
    } else {
        mix_color(MIN_TEXT, TEXT, detailed_mix)
    };
    let icon_color = mix_color(icon_base, icon_hover, hover_t);
    let r = rect.shrink(0.7 * press_t);
    let painter = ui.painter();
    if press_t > 0.01 {
        painter.rect_filled(
            rect.translate(Vec2::new(0.0, 1.0)),
            CornerRadius::same(7),
            Color32::from_rgba_unmultiplied(0, 0, 0, (10.0 * press_t) as u8),
        );
    }
    painter.rect_filled(r, CornerRadius::same(7), fill);
    let c = r.center();
    let stroke = Stroke::new(1.35, icon_color);
    match control {
        WindowControl::Minimize => {
            painter.line_segment(
                [
                    egui::pos2(c.x - 4.5, c.y + 0.5),
                    egui::pos2(c.x + 4.5, c.y + 0.5),
                ],
                stroke,
            );
        }
        WindowControl::Maximize => {
            if maximized {
                let front = egui::Rect::from_min_max(
                    egui::pos2(c.x - 4.5, c.y - 4.5),
                    egui::pos2(c.x + 2.0, c.y + 2.0),
                );
                let back = egui::Rect::from_min_max(
                    egui::pos2(c.x - 2.0, c.y - 2.0),
                    egui::pos2(c.x + 4.5, c.y + 4.5),
                );
                painter.rect_stroke(
                    front,
                    CornerRadius::same(1),
                    stroke,
                    StrokeKind::Inside,
                );
                painter.line_segment(
                    [
                        egui::pos2(front.left(), back.top()),
                        egui::pos2(back.left(), back.top()),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(back.left(), back.top()),
                        egui::pos2(back.left(), back.bottom()),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(back.left(), back.bottom()),
                        egui::pos2(back.right(), back.bottom()),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(back.right(), back.bottom()),
                        egui::pos2(back.right(), front.bottom()),
                    ],
                    stroke,
                );
            } else {
                let box_rect = egui::Rect::from_center_size(c, Vec2::new(8.4, 7.8));
                painter.rect_stroke(
                    box_rect,
                    CornerRadius::same(1),
                    stroke,
                    StrokeKind::Inside,
                );
            }
        }
        WindowControl::Close => {
            painter.line_segment(
                [
                    egui::pos2(c.x - 4.0, c.y - 4.0),
                    egui::pos2(c.x + 4.0, c.y + 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + 4.0, c.y - 4.0),
                    egui::pos2(c.x - 4.0, c.y + 4.0),
                ],
                stroke,
            );
        }
    }
    response
}

fn top_tab_control(ui: &mut Ui, current: Tab, busy: bool, detailed_mix: f32) -> Option<Tab> {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(88.0, 28.0), Sense::hover());
    let ctx = ui.ctx().clone();
    let painter = ui.painter();
    let track_fill = mix_color(
        Color32::from_rgb(239, 240, 241),
        Color32::from_rgb(233, 232, 226),
        detailed_mix,
    );
    let track_stroke = mix_color(MIN_LINE_SOFT, Color32::from_rgb(222, 220, 213), detailed_mix);
    painter.rect(
        rect,
        CornerRadius::same(8),
        track_fill,
        Stroke::new(1.0, track_stroke),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(2.0);
    let tab_w = inner.width() * 0.5;
    let target = if current == Tab::Extract { 1.0 } else { 0.0 };
    let slide = ctx.animate_value_with_time(ui.scope_id().with("stararc_tabs_slide"), target, 0.22);
    if (slide - target).abs() > 0.002 {
        ctx.request_repaint();
    }
    let pill = egui::Rect::from_min_size(
        egui::pos2(inner.left() + tab_w * slide, inner.top()),
        Vec2::new(tab_w, inner.height()),
    );
    painter.rect_filled(
        pill.translate(Vec2::new(0.0, 1.0)),
        CornerRadius::same(7),
        Color32::from_rgba_unmultiplied(0, 0, 0, 16),
    );
    painter.rect(
        pill,
        CornerRadius::same(7),
        Color32::WHITE,
        Stroke::new(1.0, mix_color(MIN_LINE, LINE, detailed_mix)),
        StrokeKind::Inside,
    );

    let left_rect = egui::Rect::from_min_size(inner.min, Vec2::new(tab_w, inner.height()));
    let right_rect = egui::Rect::from_min_size(
        egui::pos2(inner.left() + tab_w, inner.top()),
        Vec2::new(tab_w, inner.height()),
    );
    let sense = if busy { Sense::hover() } else { Sense::click() };
    let rc = ui.interact(left_rect, ui.scope_id().with("stararc_tab_compress"), sense);
    let re = ui.interact(right_rect, ui.scope_id().with("stararc_tab_extract"), sense);
    let hc = ctx.animate_bool_with_time(rc.id.with("hover"), !busy && rc.hovered(), 0.12);
    let he = ctx.animate_bool_with_time(re.id.with("hover"), !busy && re.hovered(), 0.12);
    if !busy && (rc.hovered() || re.hovered()) {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let active_color = mix_color(MIN_TEXT, ACCENT, detailed_mix);
    let muted_color = mix_color(MIN_MUTED, TEXT_MUTED, detailed_mix);
    let bright_color = mix_color(MIN_TEXT, TEXT, detailed_mix);
    let color_compress = if current == Tab::Compress {
        active_color
    } else {
        mix_color(muted_color, bright_color, 0.55 * hc)
    };
    let color_extract = if current == Tab::Extract {
        active_color
    } else {
        mix_color(muted_color, bright_color, 0.55 * he)
    };
    painter.text(
        left_rect.center(),
        egui::Align2::CENTER_CENTER,
        "压缩",
        theme::font(12.0, current == Tab::Compress),
        color_compress,
    );
    painter.text(
        right_rect.center(),
        egui::Align2::CENTER_CENTER,
        "解压",
        theme::font(12.0, current == Tab::Extract),
        color_extract,
    );
    if !busy && rc.clicked() {
        Some(Tab::Compress)
    } else if !busy && re.clicked() {
        Some(Tab::Extract)
    } else {
        None
    }
}

fn topbar_help_button(ui: &mut Ui, detailed_mix: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let ctx = ui.ctx().clone();
    let hover_t = ctx.animate_bool_with_time(
        response.id.with("hover"),
        response.hovered(),
        0.14,
    );
    let fill = mix_color(MIN_SOFT, ACCENT_SOFT, detailed_mix);
    let fill = Color32::from_rgba_unmultiplied(
        fill.r(),
        fill.g(),
        fill.b(),
        (220.0 * hover_t) as u8,
    );
    let stroke_base = mix_color(MIN_LINE, LINE, detailed_mix);
    let stroke_hover = mix_color(MIN_ACCENT, ACCENT_BORDER, detailed_mix);
    let stroke_color = mix_color(stroke_base, stroke_hover, hover_t);
    let fg = mix_color(
        mix_color(MIN_MUTED, TEXT_MUTED, detailed_mix),
        mix_color(MIN_TEXT, TEXT, detailed_mix),
        hover_t,
    );
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(13),
        fill,
        Stroke::new(1.0, stroke_color),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "?",
        theme::font(12.0, true),
        fg,
    );
    response
}

fn topbar_history_button(ui: &mut Ui, detailed_mix: f32) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(42.0, 26.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let ctx = ui.ctx().clone();
    let hover_t = ctx.animate_bool_with_time(
        response.id.with("hover"),
        response.hovered(),
        0.14,
    );
    let soft = mix_color(MIN_SOFT, ACCENT_SOFT, detailed_mix);
    let fill = Color32::from_rgba_unmultiplied(
        soft.r(),
        soft.g(),
        soft.b(),
        (220.0 * hover_t) as u8,
    );
    let stroke_base = mix_color(MIN_LINE, LINE, detailed_mix);
    let stroke_hover = mix_color(MIN_ACCENT, ACCENT_BORDER, detailed_mix);
    let stroke_color = mix_color(stroke_base, stroke_hover, hover_t);
    let fg = mix_color(
        mix_color(MIN_MUTED, TEXT_MUTED, detailed_mix),
        mix_color(MIN_TEXT, TEXT, detailed_mix),
        hover_t,
    );
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(13),
        fill,
        Stroke::new(1.0, stroke_color),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "最近",
        theme::font(11.0, false),
        fg,
    );
    response
}

fn drop_overlay(ctx: &egui::Context, style: UiStyle, tab: Tab, busy: bool) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let rect = ctx.content_rect();
    let (fill, border, text_main, text_sub) = match style {
        UiStyle::Minimal => (
            Color32::from_rgba_unmultiplied(248, 248, 246, 244),
            MIN_ACCENT,
            MIN_TEXT,
            MIN_MUTED,
        ),
        UiStyle::Detailed => (
            Color32::from_rgba_unmultiplied(245, 244, 240, 244),
            ACCENT,
            TEXT,
            TEXT_MUTED,
        ),
    };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("stararc_drop_overlay"),
    ));
    painter.rect_filled(rect, CornerRadius::same(0), fill);
    painter.rect_stroke(
        rect.shrink(6.0),
        CornerRadius::same(10),
        Stroke::new(2.0, border),
        StrokeKind::Inside,
    );
    let icon_rect = egui::Rect::from_center_size(
        rect.center() - Vec2::new(0.0, 42.0),
        Vec2::new(30.0, 24.0),
    );
    draw_drop_icon(&painter, icon_rect, border);
    let (title, subtitle) = if busy {
        ("任务进行中", "请等待当前任务完成后再拖入")
    } else {
        match tab {
            Tab::Compress => ("松开鼠标，添加到压缩列表", "支持文件与文件夹"),
            Tab::Extract => ("松开鼠标，选择这个压缩包", "支持 STAR / ZIP / 7Z / RAR / TAR 等"),
        }
    };
    painter.text(
        rect.center() - Vec2::new(0.0, 2.0),
        egui::Align2::CENTER_CENTER,
        title,
        theme::font(15.0, true),
        text_main,
    );
    painter.text(
        rect.center() + Vec2::new(0.0, 22.0),
        egui::Align2::CENTER_CENTER,
        subtitle,
        theme::font(12.0, false),
        text_sub,
    );
}

fn draw_drop_icon(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let c = rect.center();
    let stroke = Stroke::new(1.8, color);
    let top = c.y - 10.0;
    let bottom = c.y + 4.0;
    painter.line_segment([egui::pos2(c.x, top), egui::pos2(c.x, bottom)], stroke);
    painter.line_segment(
        [egui::pos2(c.x - 5.0, bottom - 5.0), egui::pos2(c.x, bottom)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(c.x + 5.0, bottom - 5.0), egui::pos2(c.x, bottom)],
        stroke,
    );
    painter.add(egui::Shape::line(
        vec![
            egui::pos2(c.x - 10.0, c.y + 5.0),
            egui::pos2(c.x - 10.0, c.y + 10.0),
            egui::pos2(c.x + 10.0, c.y + 10.0),
            egui::pos2(c.x + 10.0, c.y + 5.0),
        ],
        Stroke::new(1.6, color.gamma_multiply(0.65)),
    ));
}

fn draw_logo(painter: &egui::Painter, rect: egui::Rect) {
    let size = rect.width();
    painter.rect_filled(
        rect,
        CornerRadius::same((size * 0.20).round().max(2.0) as u8),
        Color32::from_rgb(47, 52, 55),
    );
    let c = rect.center();
    let stroke_w = (size * 0.075).max(1.2);
    let stroke = Stroke::new(stroke_w, Color32::from_rgb(245, 244, 240));
    for (wf, yf) in [(0.46f32, 0.33f32), (0.34, 0.50), (0.22, 0.67)] {
        let w = size * wf;
        let y = rect.top() + rect.height() * yf;
        painter.line_segment(
            [egui::pos2(c.x - w / 2.0, y), egui::pos2(c.x + w / 2.0, y)],
            stroke,
        );
    }
}

fn draw_item_icon(painter: &egui::Painter, rect: egui::Rect, is_dir: bool) {
    let p = rect.center();
    if is_dir {
        let r = egui::Rect::from_min_max(
            egui::pos2(p.x - 8.0, p.y - 6.0),
            egui::pos2(p.x + 8.0, p.y + 6.0),
        );
        painter.rect_filled(r, CornerRadius::same(3), ACCENT_SOFT);
        painter.rect_stroke(
            r,
            CornerRadius::same(3),
            Stroke::new(1.2, ACCENT),
            StrokeKind::Inside,
        );
    } else {
        let r = egui::Rect::from_min_max(
            egui::pos2(p.x - 6.0, p.y - 8.0),
            egui::pos2(p.x + 6.0, p.y + 8.0),
        );
        painter.rect_stroke(
            r,
            CornerRadius::same(2),
            Stroke::new(1.2, TEXT_MUTED),
            StrokeKind::Inside,
        );
        let stroke = Stroke::new(1.0, TEXT_FAINT);
        painter.line_segment(
            [egui::pos2(p.x - 3.0, p.y - 2.0), egui::pos2(p.x + 3.0, p.y - 2.0)],
            stroke,
        );
        painter.line_segment(
            [egui::pos2(p.x - 3.0, p.y + 2.0), egui::pos2(p.x + 3.0, p.y + 2.0)],
            stroke,
        );
    }
}

fn draw_archive_icon(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, CornerRadius::same(8), ACCENT_SOFT);
    let c = rect.center();
    painter.rect_stroke(
        egui::Rect::from_min_max(
            egui::pos2(c.x - 8.0, c.y - 7.0),
            egui::pos2(c.x + 8.0, c.y + 7.0),
        ),
        CornerRadius::same(3),
        Stroke::new(1.3, ACCENT),
        StrokeKind::Inside,
    );
    painter.line_segment(
        [egui::pos2(c.x, c.y - 7.0), egui::pos2(c.x, c.y + 7.0)],
        Stroke::new(1.2, ACCENT),
    );
    let s = Stroke::new(1.2, ACCENT);
    for y in [-3.5f32, 1.0, 4.5] {
        painter.line_segment(
            [egui::pos2(c.x - 2.5, c.y + y), egui::pos2(c.x + 2.5, c.y + y)],
            s,
        );
    }
}

fn elide_left(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let keep = max_chars.saturating_sub(1);
        let start = chars.len().saturating_sub(keep);
        format!("…{}", chars[start..].iter().collect::<String>())
    }
}

#[allow(dead_code)]
fn tab_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let text_color = if selected { ACCENT } else { TEXT_MUTED };
    let fill = if selected { ACCENT_SOFT } else { Color32::TRANSPARENT };
    let stroke = if selected {
        Stroke::new(1.0, ACCENT_BORDER)
    } else {
        Stroke::NONE
    };
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .font(theme::font(14.0, selected))
                .color(text_color),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(R_CTRL))
        .min_size(Vec2::new(82.0, 32.0)),
    )
}

fn segmented_button(ui: &mut Ui, label: &str, selected: bool, disabled: bool) -> Response {
    soft_button_styled(ui, label, selected, disabled)
}

fn soft_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    soft_button_styled(ui, label, selected, false)
}

fn soft_button_styled(ui: &mut Ui, label: &str, selected: bool, disabled: bool) -> Response {
    let (fill, fill_hover, border, text_color) = if selected {
        (ACCENT_SOFT, ACCENT_SOFT, ACCENT_BORDER, ACCENT)
    } else {
        (SURFACE_SOFT, ACCENT_SOFT, LINE, TEXT)
    };
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.bg_fill = fill;
        widgets.inactive.weak_bg_fill = fill;
        widgets.inactive.bg_stroke = Stroke::new(1.0, border);
        widgets.hovered.bg_fill = fill_hover;
        widgets.hovered.weak_bg_fill = fill_hover;
        widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_BORDER);
        widgets.active.bg_fill = fill_hover;
        widgets.active.weak_bg_fill = fill_hover;
        widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
        ui.add_enabled(
            !disabled,
            egui::Button::new(
                RichText::new(label)
                    .font(theme::font(13.0, selected))
                    .color(text_color),
            )
            .corner_radius(CornerRadius::same(R_SMALL))
            .min_size(Vec2::new(0.0, 30.0)),
        )
    })
    .inner
    .on_hover_cursor(if disabled {
        egui::CursorIcon::Default
    } else {
        egui::CursorIcon::PointingHand
    })
}

fn primary_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let width = ui.available_width();
    let text_color = if enabled {
        Color32::WHITE
    } else {
        Color32::from_rgb(148, 153, 149)
    };
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        if enabled {
            widgets.inactive.bg_fill = ACCENT;
            widgets.inactive.weak_bg_fill = ACCENT;
            widgets.inactive.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            widgets.hovered.bg_fill = ACCENT_HOVER;
            widgets.hovered.weak_bg_fill = ACCENT_HOVER;
            widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            widgets.active.bg_fill = ACCENT_HOVER;
            widgets.active.weak_bg_fill = ACCENT_HOVER;
            widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        } else {
            let muted = Color32::from_rgb(229, 232, 227);
            widgets.noninteractive.bg_fill = muted;
            widgets.noninteractive.weak_bg_fill = muted;
            widgets.noninteractive.fg_stroke = Stroke::new(1.0, text_color);
            widgets.inactive.bg_fill = muted;
            widgets.inactive.weak_bg_fill = muted;
            widgets.inactive.fg_stroke = Stroke::new(1.0, text_color);
        }
        widgets.noninteractive.bg_stroke = Stroke::NONE;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.hovered.bg_stroke = Stroke::NONE;
        widgets.active.bg_stroke = Stroke::NONE;
        ui.add_enabled(
            enabled,
            egui::Button::new(
                RichText::new(label)
                    .font(theme::font(15.0, true))
                    .color(text_color),
            )
            .corner_radius(CornerRadius::same(R_CTRL))
            .min_size(Vec2::new(width, 42.0)),
        )
    })
    .inner
    .on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn progress_ui(ui: &mut Ui, stage: &str, progress: f32, job: Option<&RunningJob>) {
    let cancelling = job
        .map(|j| j.cancel.load(Ordering::Relaxed))
        .unwrap_or(false);
    ui.horizontal(|ui| {
        let bar_w = (ui.available_width() - if cancelling { 166.0 } else { 108.0 }).max(120.0);
        ui.add(
            egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                .desired_width(bar_w)
                .desired_height(12.0)
                .fill(ACCENT)
                .corner_radius(CornerRadius::same(6)),
        );
        ui.label(
            RichText::new(format!("{:.0}%", progress * 100.0))
                .font(theme::font(12.5, true))
                .color(ACCENT),
        );
        if cancelling {
            ui.label(
                RichText::new("取消中…")
                    .font(theme::font(12.0, false))
                    .color(TEXT_MUTED),
            );
        }
    });
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if stage.is_empty() { "处理中" } else { stage })
                .font(theme::font(12.5, false))
                .color(TEXT_MUTED),
        );
        if let Some(job) = job {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let elapsed = format_elapsed(job.started.elapsed().as_secs_f32());
                let text = if cancelling {
                    format!("正在取消…  已用 {elapsed}")
                } else {
                    format!("已用 {elapsed}")
                };
                ui.label(
                    RichText::new(text)
                        .font(theme::font(12.0, false))
                        .color(TEXT_MUTED),
                );
            });
        }
    });
}

fn status_ui(ui: &mut Ui, status: &Option<Status>, last_output: Option<&Path>) {
    if let Some(st) = status {
        let (fill, color) = match st.tone {
            Tone::Success => (ACCENT_SOFT, ACCENT),
            Tone::Error => (DANGER_SOFT, DANGER),
            Tone::Info => (SURFACE_SOFT, TEXT_MUTED),
        };
        Frame::new()
            .fill(fill)
            .corner_radius(CornerRadius::same(R_SMALL))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(
                        Label::new(
                            RichText::new(&st.text)
                                .font(theme::font(12.5, false))
                                .color(color),
                        )
                        .wrap(),
                    );
                    if matches!(st.tone, Tone::Success) {
                        if let Some(out) = last_output {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if soft_button(ui, "打开位置", false).clicked() {
                                    open_in_explorer(out);
                                }
                                if soft_button(ui, "复制路径", false)
                                    .on_hover_text("复制输出路径到剪贴板")
                                    .clicked()
                                {
                                    ui.ctx().copy_text(out.display().to_string());
                                }
                            });
                        }
                    }
                });
            });
    }
}

fn apply_minimal_style_to(style: &mut egui::Style) {
    style.spacing.item_spacing = Vec2::new(6.0, 4.0);
    style.spacing.button_padding = Vec2::new(8.0, 2.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.combo_width = 100.0;
    style.spacing.window_margin = Margin::same(8);
    style.text_styles.insert(
        egui::TextStyle::Heading,
        theme::font(13.5, true),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        theme::font(12.5, false),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        theme::font(12.5, false),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        theme::font(11.5, false),
    );
    let visuals = &mut style.visuals;
    visuals.panel_fill = MIN_BG;
    visuals.window_fill = MIN_SURFACE;
    visuals.extreme_bg_color = MIN_SURFACE;
    visuals.faint_bg_color = MIN_SOFT;
    visuals.override_text_color = Some(MIN_TEXT);
    visuals.window_stroke = Stroke::new(1.0, MIN_LINE);
    visuals.selection.bg_fill = MIN_ACCENT;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.window_corner_radius = CornerRadius::same(6);

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = MIN_SOFT;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, MIN_LINE_SOFT);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, MIN_MUTED);
    widgets.noninteractive.corner_radius = CornerRadius::same(4);

    widgets.inactive.bg_fill = MIN_SURFACE;
    widgets.inactive.weak_bg_fill = MIN_SURFACE;
    widgets.inactive.bg_stroke = Stroke::new(1.0, MIN_LINE);
    widgets.inactive.fg_stroke = Stroke::new(1.0, MIN_TEXT);
    widgets.inactive.corner_radius = CornerRadius::same(4);

    widgets.hovered.bg_fill = MIN_SOFT;
    widgets.hovered.weak_bg_fill = MIN_SOFT;
    widgets.hovered.bg_stroke = Stroke::new(1.0, MIN_LINE);
    widgets.hovered.fg_stroke = Stroke::new(1.0, MIN_TEXT);
    widgets.hovered.corner_radius = CornerRadius::same(4);

    widgets.active.bg_fill = MIN_LINE_SOFT;
    widgets.active.weak_bg_fill = MIN_LINE_SOFT;
    widgets.active.bg_stroke = Stroke::new(1.0, MIN_ACCENT);
    widgets.active.fg_stroke = Stroke::new(1.0, MIN_TEXT);
    widgets.active.corner_radius = CornerRadius::same(4);

    widgets.open.bg_fill = MIN_SURFACE;
    widgets.open.weak_bg_fill = MIN_SURFACE;
    widgets.open.bg_stroke = Stroke::new(1.0, MIN_LINE);
    widgets.open.fg_stroke = Stroke::new(1.0, MIN_TEXT);
    widgets.open.corner_radius = CornerRadius::same(4);
}

fn apply_minimal_style(ui: &mut Ui) {
    apply_minimal_style_to(ui.style_mut());
}

fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

fn draw_mode_switch_icon(
    painter: &egui::Painter,
    center: egui::Pos2,
    color: Color32,
    to_detailed: bool,
    hover_t: f32,
) {
    let stroke = Stroke::new(1.4, color);
    if to_detailed {
        // 三个滑杆：悬停时滑块交错滑动，提示“进入更多设置”
        for (i, dy) in [-4.5f32, 0.0, 4.5].iter().enumerate() {
            let y = center.y + dy;
            painter.line_segment(
                [
                    egui::pos2(center.x - 5.5, y),
                    egui::pos2(center.x + 5.5, y),
                ],
                Stroke::new(1.2, color.gamma_multiply(0.82)),
            );
            let dir = if i == 1 { -1.0 } else { 1.0 };
            let kx = center.x + dir * (1.2 + 2.2 * hover_t);
            painter.circle_filled(egui::pos2(kx, y), 1.65, color);
        }
    } else {
        // 四角向中心收拢：悬停时收紧，提示“回到极简”
        let half = 5.6 - 1.2 * hover_t;
        let arm = 2.8;
        for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            let cx = center.x + sx * half;
            let cy = center.y + sy * half;
            painter.line_segment(
                [egui::pos2(cx, cy), egui::pos2(cx - sx * arm, cy)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(cx, cy), egui::pos2(cx, cy - sy * arm)],
                stroke,
            );
        }
        painter.rect_filled(
            egui::Rect::from_center_size(center, Vec2::splat(2.4 + 0.8 * hover_t)),
            CornerRadius::same(1),
            color.gamma_multiply(0.72),
        );
    }
}

fn mode_switch_button(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    to_detailed: bool,
    enabled: bool,
) -> Response {
    let size = Vec2::new(112.0, 28.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let response = if enabled {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if to_detailed {
                "切换到完整界面（Ctrl+M）"
            } else {
                "切换到极简界面（Ctrl+M）"
            })
    } else {
        response
    };
    let ctx = ui.ctx().clone();
    let hover_t = ctx.animate_bool_with_time(response.id.with("hover"), enabled && response.hovered(), 0.18);
    let press_t = ctx.animate_bool_with_time(
        response.id.with("press"),
        enabled && response.is_pointer_button_down_on(),
        0.07,
    );
    let (base_bg, hover_bg, ring_rgb): (Color32, Color32, (u8, u8, u8)) = if to_detailed {
        (MIN_ACCENT, Color32::from_rgb(66, 75, 82), (122, 134, 142))
    } else {
        (ACCENT, ACCENT_HOVER, (166, 200, 195))
    };
    let (mut bg, mut fg) = if enabled {
        (mix_color(base_bg, hover_bg, hover_t), Color32::WHITE)
    } else {
        (Color32::from_rgb(229, 232, 234), MIN_FAINT)
    };
    if press_t > 0.0 && enabled {
        bg = mix_color(bg, Color32::from_rgb(20, 24, 27), 0.18 * press_t);
    }
    fg = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), (fg.a() as f32 * (1.0 - 0.12 * press_t)) as u8);

    let painter = ui.painter();
    let r = rect.shrink(0.8 * press_t);
    if enabled && hover_t > 0.01 {
        let glow = Color32::from_rgba_unmultiplied(
            ring_rgb.0,
            ring_rgb.1,
            ring_rgb.2,
            (72.0 * hover_t) as u8,
        );
        painter.rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(15),
            Stroke::new(1.6, glow),
            StrokeKind::Outside,
        );
    }
    let shadow = Color32::from_rgba_unmultiplied(0, 0, 0, if enabled { 28 } else { 0 });
    painter.rect_filled(
        r.translate(Vec2::new(0.0, 1.0)),
        CornerRadius::same(14),
        shadow,
    );
    painter.rect_filled(r, CornerRadius::same(14), Color32::from_rgb(bg.r(), bg.g(), bg.b()));
    draw_mode_switch_icon(
        painter,
        egui::pos2(r.left() + 15.0, r.center().y),
        fg,
        to_detailed,
        hover_t,
    );
    painter.text(
        egui::pos2(r.left() + 27.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::font(12.0, true),
        fg,
    );
    // 尾部箭头：悬停向右滑动，提示可切换
    let ax = r.right() - 12.5 + 2.2 * hover_t + 0.8 * press_t;
    let ay = r.center().y;
    let arrow = Stroke::new(1.5, fg);
    painter.line_segment(
        [egui::pos2(ax - 2.0, ay - 3.2), egui::pos2(ax + 0.8, ay)],
        arrow,
    );
    painter.line_segment(
        [egui::pos2(ax + 0.8, ay), egui::pos2(ax - 2.0, ay + 3.2)],
        arrow,
    );
    let _ = id_salt;
    response
}

#[allow(dead_code)]
fn minimal_tab_button(ui: &mut Ui, label: &str, selected: bool, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(label)
                .font(theme::font(12.0, selected))
                .color(if selected { MIN_TEXT } else { MIN_MUTED }),
        )
        .fill(if selected { MIN_SOFT } else { Color32::TRANSPARENT })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(38.0, 22.0)),
    )
}

fn minimal_link_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(label)
                .font(theme::font(11.5, false))
                .color(MIN_MUTED),
        )
        .frame(false)
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 24.0)),
    )
    .on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn minimal_expand_button(ui: &mut Ui, label: &str, expanded: bool, enabled: bool) -> Response {
    let font = theme::font(11.5, false);
    let label_w = ui
        .fonts_mut(|f| {
            f.layout_no_wrap(label.to_string(), font.clone(), MIN_MUTED)
                .size()
                .x
        });
    let size = Vec2::new(label_w + 30.0, 26.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = enabled && response.hovered();
    let anim_id = ui.make_persistent_id("minimal_expand_chevron");
    let t = ui
        .ctx()
        .animate_value_with_time(anim_id, if expanded { 1.0 } else { 0.0 }, 0.16);
    if (t - if expanded { 1.0 } else { 0.0 }).abs() > 0.005 {
        ui.ctx().request_repaint();
    }
    let visuals = if !enabled {
        (Color32::TRANSPARENT, MIN_LINE, MIN_FAINT)
    } else if hovered {
        (MIN_SOFT, MIN_ACCENT, MIN_TEXT)
    } else {
        (Color32::TRANSPARENT, MIN_LINE, MIN_MUTED)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(5),
        visuals.0,
        Stroke::new(1.0, visuals.1),
        StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(rect.left() + 9.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        visuals.2,
    );
    let c = egui::pos2(rect.right() - 12.0, rect.center().y);
    let angle = t * std::f32::consts::PI;
    let (sin_a, cos_a) = angle.sin_cos();
    let mut pts = [egui::Pos2::ZERO; 3];
    for (i, (x, y)) in [(-3.6_f32, -1.8_f32), (0.0, 1.8), (3.6, -1.8)].iter().enumerate() {
        pts[i] = c + Vec2::new(x * cos_a - y * sin_a, x * sin_a + y * cos_a);
    }
    painter.add(egui::Shape::line(
        pts.to_vec(),
        Stroke::new(1.4, visuals.2),
    ));
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn minimal_small_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(label)
                .font(theme::font(12.0, false))
                .color(MIN_TEXT),
        )
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 24.0)),
    )
    .on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn minimal_primary_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        if enabled {
            widgets.inactive.bg_fill = MIN_ACCENT;
            widgets.inactive.weak_bg_fill = MIN_ACCENT;
            widgets.inactive.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            widgets.inactive.bg_stroke = Stroke::NONE;
            widgets.hovered.bg_fill = MIN_ACCENT_HOVER;
            widgets.hovered.weak_bg_fill = MIN_ACCENT_HOVER;
            widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            widgets.hovered.bg_stroke = Stroke::NONE;
            widgets.active.bg_fill = MIN_ACCENT_HOVER;
            widgets.active.weak_bg_fill = MIN_ACCENT_HOVER;
            widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            widgets.active.bg_stroke = Stroke::NONE;
        } else {
            widgets.inactive.bg_fill = MIN_LINE_SOFT;
            widgets.inactive.weak_bg_fill = MIN_LINE_SOFT;
            widgets.inactive.fg_stroke = Stroke::new(1.0, MIN_FAINT);
            widgets.inactive.bg_stroke = Stroke::new(1.0, MIN_LINE);
            widgets.hovered.bg_fill = MIN_LINE_SOFT;
            widgets.hovered.weak_bg_fill = MIN_LINE_SOFT;
            widgets.hovered.fg_stroke = Stroke::new(1.0, MIN_FAINT);
            widgets.hovered.bg_stroke = Stroke::new(1.0, MIN_LINE);
        }
        ui.add_enabled(
            enabled,
            egui::Button::new(
                RichText::new(label)
                    .font(theme::font(12.0, true))
                    .color(if enabled { Color32::WHITE } else { MIN_FAINT }),
            )
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(76.0, 28.0)),
        )
    })
    .inner
    .on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn minimal_progress_ui(ui: &mut Ui, stage: &str, progress: f32, job: Option<&RunningJob>) {
    let cancelling = job
        .map(|j| j.cancel.load(Ordering::Relaxed))
        .unwrap_or(false);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(job) = job {
                if cancelling {
                    ui.label(
                        RichText::new("取消中…")
                            .font(theme::font(11.0, false))
                            .color(MIN_MUTED),
                    );
                } else if minimal_link_button(ui, "取消", true)
                    .on_hover_text("取消任务（Esc）")
                    .clicked()
                {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
            ui.label(
                RichText::new(format!("{:.0}%", progress * 100.0))
                    .font(theme::font(11.0, false))
                    .color(MIN_MUTED),
            );
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let bar_w = ui.available_width().max(80.0);
                ui.add(
                    egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                        .desired_width(bar_w)
                        .desired_height(4.0)
                        .fill(MIN_ACCENT)
                        .corner_radius(CornerRadius::same(2)),
                );
            });
        });
    });
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if stage.is_empty() { "处理中" } else { stage })
                .font(theme::font(11.0, false))
                .color(MIN_FAINT),
        );
        if let Some(job) = job {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let elapsed = format_elapsed(job.started.elapsed().as_secs_f32());
                let text = if cancelling {
                    format!("正在取消… 已用 {elapsed}")
                } else {
                    format!("已用 {elapsed}")
                };
                ui.label(
                    RichText::new(text)
                        .font(theme::font(11.0, false))
                        .color(MIN_FAINT),
                );
            });
        }
    });
}

fn preview_stats(entries: &[EntryInfo]) -> (usize, usize, u64, usize) {
    let mut files = 0usize;
    let mut dirs = 0usize;
    let mut total_size = 0u64;
    let mut encrypted = 0usize;
    for e in entries {
        if e.is_dir {
            dirs += 1;
        } else {
            files += 1;
            total_size = total_size.saturating_add(e.size);
        }
        if e.encrypted {
            encrypted += 1;
        }
    }
    (files, dirs, total_size, encrypted)
}

fn entry_matches_filter(name: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    name.to_lowercase().contains(&q)
}

#[allow(dead_code)]
fn help_button(ui: &mut Ui, compact: bool) -> Response {
    let size = if compact { 24.0 } else { 26.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let hovered = response.hovered();
    let (fg, bg, stroke) = if compact {
        (
            if hovered { MIN_TEXT } else { MIN_MUTED },
            if hovered { MIN_SOFT } else { Color32::TRANSPARENT },
            if hovered { MIN_ACCENT } else { MIN_LINE },
        )
    } else {
        (
            if hovered { TEXT } else { TEXT_MUTED },
            if hovered { ACCENT_SOFT } else { Color32::TRANSPARENT },
            if hovered { ACCENT_BORDER } else { LINE },
        )
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same((size * 0.5) as u8),
        bg,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "?",
        theme::font(12.0, true),
        fg,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[allow(dead_code)]
fn history_button(ui: &mut Ui, compact: bool) -> Response {
    let size = if compact {
        Vec2::new(40.0, 24.0)
    } else {
        Vec2::new(50.0, 28.0)
    };
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let (fg, bg, stroke) = if compact {
        (
            if hovered { MIN_TEXT } else { MIN_MUTED },
            if hovered { MIN_SOFT } else { Color32::TRANSPARENT },
            if hovered { MIN_ACCENT } else { MIN_LINE },
        )
    } else {
        (
            if hovered { TEXT } else { TEXT_MUTED },
            if hovered { ACCENT_SOFT } else { Color32::TRANSPARENT },
            if hovered { ACCENT_BORDER } else { LINE },
        )
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same((size.y * 0.5) as u8),
        bg,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "最近",
        theme::font(if compact { 11.0 } else { 12.0 }, false),
        fg,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn format_elapsed(secs: f32) -> String {
    let total = secs.max(0.0).round() as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

fn minimal_status_ui(ui: &mut Ui, st: &Status, last_output: Option<&Path>) {
    let color = match st.tone {
        Tone::Success => MIN_TEXT,
        Tone::Error => DANGER,
        Tone::Info => MIN_MUTED,
    };
    ui.horizontal_wrapped(|ui| {
        ui.add(
            Label::new(
                RichText::new(&st.text)
                    .font(theme::font(11.5, false))
                    .color(color),
            )
            .wrap(),
        );
        if matches!(st.tone, Tone::Success) {
            if let Some(out) = last_output {
                if minimal_link_button(ui, "打开位置", true).clicked() {
                    open_in_explorer(out);
                }
                if minimal_link_button(ui, "复制路径", true)
                    .on_hover_text("复制输出路径到剪贴板")
                    .clicked()
                {
                    ui.ctx().copy_text(out.display().to_string());
                }
            }
        }
    });
}

fn save_color_image_bmp(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    let [w, h] = img.resolution();
    let pixels = img.pixels();
    let mut buf = Vec::with_capacity(54 + w * h * 4);
    let file_size = (54 + w * h * 4) as u32;
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&54u32.to_le_bytes());
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(w as i32).to_le_bytes());
    buf.extend_from_slice(&(h as i32).to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&32u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0i32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..h).rev() {
        for x in 0..w {
            let c = pixels[y * w + x];
            buf.push(c.b());
            buf.push(c.g());
            buf.push(c.r());
            buf.push(255);
        }
    }
    std::fs::write(path, buf).map_err(|e| format!("写入测试截图失败：{e}"))
}

fn open_in_explorer(path: &Path) {
    #[cfg(windows)]
    {
        let target = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.to_path_buf()
        };
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", target.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        entry_matches_filter, format_elapsed, format_history_time, parse_format_key, preview_stats,
        push_history, HistoryEntry, SavedSettings,
    };
    use crate::container::{ArchiveFormat, Profile};

    #[test]
    fn edit_filter_matches_case_and_chinese() {
        assert!(entry_matches_filter("src/docs/README.md", ""));
        assert!(entry_matches_filter("src/docs/README.md", "readme"));
        assert!(entry_matches_filter("src/docs/README.md", "  DOCS  "));
        assert!(entry_matches_filter("资料/日志 中文.txt", "日志"));
        assert!(!entry_matches_filter("src/docs/README.md", "missing"));
        assert!(!entry_matches_filter("src/docs/README.md", "图片"));
    }

    #[test]
    fn elapsed_time_formats_minutes_and_seconds() {
        assert_eq!(format_elapsed(-2.0), "00:00");
        assert_eq!(format_elapsed(0.0), "00:00");
        assert_eq!(format_elapsed(59.4), "00:59");
        assert_eq!(format_elapsed(61.0), "01:01");
        assert_eq!(format_elapsed(3599.0), "59:59");
        assert_eq!(format_elapsed(3600.0), "60:00");
    }

    #[test]
    fn history_deduplicates_by_output_and_keeps_latest_eight() {
        let entry = |i: usize, out: &str| HistoryEntry {
            kind: "压缩".into(),
            message: format!("任务 {i}"),
            output: out.into(),
            unix_time: i as u64,
        };
        let mut list = Vec::new();
        for i in 0..10 {
            push_history(&mut list, entry(i, &format!("out-{i}.star")));
        }
        assert_eq!(list.len(), 8);
        assert_eq!(list[0].output, "out-9.star");
        assert_eq!(list[7].output, "out-2.star");
        // 同一输出路径只保留最新一条并置顶
        push_history(&mut list, entry(99, "out-5.star"));
        assert_eq!(list.len(), 8);
        assert_eq!(list[0].message, "任务 99");
        assert_eq!(list.iter().filter(|e| e.output == "out-5.star").count(), 1);
    }

    #[test]
    fn history_time_uses_china_time() {
        assert_eq!(format_history_time(0), "1970-01-01 08:00");
        assert_eq!(format_history_time(1_798_160_145), "2026-12-25 08:55");
    }

    #[test]
    fn saved_settings_roundtrip_and_unknown_keys_fall_back() {
        let text = r#"{"format":"tar.gz","profile":"extreme","repair_data":false}"#;
        let saved: SavedSettings = serde_json::from_str(text).unwrap();
        assert_eq!(parse_format_key(&saved.format), Some(ArchiveFormat::TarGz));
        assert_eq!(
            Profile::from_cli(&saved.profile),
            Some(Profile::Extreme)
        );
        assert!(!saved.repair_data);
        assert_eq!(parse_format_key("unknown-format"), None);
        assert_eq!(Profile::from_cli("unknown"), None);
    }

    #[test]
    fn preview_stats_counts_files_dirs_size_and_encryption() {
        use crate::ops::EntryInfo;
        let mk = |name: &str, size: u64, is_dir: bool, encrypted: bool| EntryInfo {
            name: name.into(),
            size,
            is_dir,
            encrypted,
        };
        let entries = vec![
            mk("docs", 0, true, false),
            mk("docs/a.txt", 1024, false, false),
            mk("docs/b.bin", 2048, false, true),
        ];
        let (files, dirs, total, encrypted) = preview_stats(&entries);
        assert_eq!((files, dirs, total, encrypted), (2, 1, 3072, 1));
        assert_eq!(preview_stats(&[]), (0, 0, 0, 0));
    }
}
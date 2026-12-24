use crate::container::{create_archive_opts, star_summary, ArchiveFormat, CreateOptions, Profile};
use crate::formats::{
    describe_archive, extract_any_with_password, inspect_archive_with_password, is_archive_path,
    ArchiveInfo,
};
use crate::ops::{edit_archive, list_entries, merge_archive, repair_archive, EditOptions, EntryInfo};
use crate::theme::{
    self, ACCENT, ACCENT_BORDER, ACCENT_HOVER, ACCENT_SOFT, BG, DANGER, DANGER_SOFT, LINE,
    LINE_STRONG, MIN_ACCENT, MIN_ACCENT_HOVER, MIN_BG, MIN_FAINT, MIN_LINE, MIN_LINE_SOFT,
    MIN_MUTED, MIN_SOFT, MIN_SURFACE, MIN_TEXT, R_CARD, R_CTRL, R_SMALL, SURFACE, SURFACE_SOFT,
    TEXT, TEXT_FAINT, TEXT_MUTED,
};
use crate::util::{
    archive_stem, default_extract_dir, format_bytes, parent_dir, sanitize_file_stem,
    split_part_base_name, unique_path, ProgressCtx, CANCEL_MSG,
};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Label, Layout, Margin, Response, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, Vec2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiStyle {
    Minimal,
    Detailed,
}

fn ui_style_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("JianYa")
        .join("ui_style.txt")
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
}

struct RunningJob {
    rx: Receiver<WorkerMsg>,
    cancel: Arc<AtomicBool>,
    kind: JobKind,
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
    screenshot_requested: bool,
    test_switch: Option<UiStyle>,
    test_switch_done: bool,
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
    edit_message: Option<String>,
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
        let mut app = Self {
            tab: Tab::Compress,
            ui_style: load_ui_style(),
            inputs: Vec::new(),
            output: None,
            output_custom: false,
            format: ArchiveFormat::Star,
            profile: Profile::Standard,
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
            screenshot_requested: false,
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
            compress_password: String::new(),
            extract_password: String::new(),
            split_text: String::new(),
            threads_text: String::new(),
            memory_text: String::new(),
            repair_data: true,
            show_advanced: std::env::var("STARARC_TEST_ADV").is_ok(),
            edit_open: false,
            edit_entries: Vec::new(),
            edit_selected: None,
            edit_new_name: String::new(),
            edit_message: None,
        };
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
        if std::env::var("STARARC_TEST_EDIT").is_ok() && app.archive.is_some() {
            app.open_edit_window();
        }
        if app.show_advanced {
            let size = match app.ui_style {
                UiStyle::Minimal => egui::vec2(520.0, 480.0),
                UiStyle::Detailed => egui::vec2(780.0, 720.0),
            };
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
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

    fn set_ui_style(&mut self, style: UiStyle, ctx: &egui::Context) {
        if self.ui_style == style {
            return;
        }
        self.ui_style = style;
        save_ui_style(style);
        let size = match (style, self.show_advanced) {
            (UiStyle::Minimal, false) => egui::vec2(520.0, 380.0),
            (UiStyle::Minimal, true) => egui::vec2(520.0, 480.0),
            (UiStyle::Detailed, false) => egui::vec2(780.0, 640.0),
            (UiStyle::Detailed, true) => egui::vec2(780.0, 720.0),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
    }

    fn set_show_advanced(&mut self, value: bool, ctx: &egui::Context) {
        if self.show_advanced == value {
            return;
        }
        self.show_advanced = value;
        let size = match (self.ui_style, value) {
            (UiStyle::Minimal, false) => egui::vec2(520.0, 380.0),
            (UiStyle::Minimal, true) => egui::vec2(520.0, 480.0),
            (UiStyle::Detailed, false) => egui::vec2(780.0, 640.0),
            (UiStyle::Detailed, true) => egui::vec2(780.0, 720.0),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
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
        let spawned = std::thread::Builder::new()
            .name("stararc-merge".into())
            .spawn(move || {
                let res = merge_archive(&input, &output).map(|size| JobDone {
                    message: format!(
                        "分卷合并完成：{}（{}）",
                        output.file_name().and_then(|n| n.to_str()).unwrap_or("归档"),
                        format_bytes(size)
                    ),
                    output,
                });
                let _ = tx.send(WorkerMsg::Done(res));
                ctx2.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RunningJob {
                    rx,
                    cancel,
                    kind: JobKind::Merge,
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
                self.archive_info = inspect_archive_with_password(&archive, None).ok();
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
        let compact = self.ui_style == UiStyle::Minimal;
        egui::Window::new("编辑归档")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(if compact { 420.0 } else { 480.0 })
            .show(ctx, |ui| {
                ui.set_min_width(if compact { 380.0 } else { 440.0 });
                if let Some(msg) = &self.edit_message {
                    let color = if msg.starts_with("编辑失败") || msg.starts_with("读取条目失败") || msg.starts_with("请选择") {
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
                if entries.is_empty() {
                    ui.label(
                        RichText::new("没有条目（加密归档请先在解压页填写密码）")
                            .font(theme::font(12.0, false))
                            .color(TEXT_MUTED),
                    );
                } else {
                    ScrollArea::vertical()
                        .max_height(160.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for e in &entries {
                                let selected = self.edit_selected.as_deref() == Some(e.name.as_str());
                                let mark = if e.is_dir {
                                    format!("{}/", e.name)
                                } else {
                                    format!("{}  ({})", e.name, format_bytes(e.size))
                                };
                                if ui.selectable_label(selected, mark).clicked() {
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
                ui.checkbox(
                    &mut self.repair_data,
                    "为 .star 生成修复数据（约 3% 体积，可修复单块损坏）",
                );
                ui.end_row();
            });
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

    fn header(&mut self, ui: &mut Ui) {
        let mut switch_to_minimal = false;
        ui.horizontal(|ui| {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(30.0, 30.0), Sense::hover());
            draw_logo(ui.painter(), rect);
            ui.add_space(2.0);
            ui.vertical(|ui| {
                ui.add_space(-2.0);
                ui.label(
                    RichText::new("简压")
                        .font(theme::font(21.0, true))
                        .color(TEXT),
                );
                ui.add_space(-5.0);
                ui.label(
                    RichText::new("简洁 · 可靠的压缩工具")
                        .font(theme::font(12.0, false))
                        .color(TEXT_MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if soft_button(ui, "极简界面", false).clicked() {
                    switch_to_minimal = true;
                }
            });
        });
        if switch_to_minimal {
            self.set_ui_style(UiStyle::Minimal, ui.ctx());
        }
    }

    fn tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if tab_button(ui, "压缩", self.tab == Tab::Compress).clicked() && !self.is_busy() {
                self.tab = Tab::Compress;
            }
            if tab_button(ui, "解压", self.tab == Tab::Extract).clicked() && !self.is_busy() {
                self.tab = Tab::Extract;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let hint = match self.tab {
                    Tab::Compress => "支持 STAR / ZIP / 7Z / TAR / GZ 等多种输出格式",
                    Tab::Extract => "兼容 ZIP / 7Z / RAR / TAR / GZ / XZ / ZST 等",
                };
                ui.label(
                    RichText::new(hint)
                        .font(theme::font(12.0, false))
                        .color(TEXT_FAINT),
                );
            });
        });
    }

    fn compress_ui(&mut self, ui: &mut Ui) {
        let busy = self.is_busy();
        let drag_hot = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let total_selected: u64 = self
            .inputs
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| if m.is_dir() { 0 } else { m.len() })
            .sum();

        // 拖放卡片（展开高级选项且未选文件时收起为紧凑行，保证主按钮首屏可见）
        if self.show_advanced && self.inputs.is_empty() && !drag_hot {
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
        } else {
        drop_card(ui, drag_hot, |ui| {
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

        ui.add_space(2.0);

        // 已选文件列表
        if !self.inputs.is_empty() {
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
            ui.add_space(2.0);
        }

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

        ui.add_space(2.0);

        // 保存位置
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

        ui.add_space(4.0);

        if busy {
            progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
            if let Some(job) = &self.job {
                if soft_button(ui, "取消", false).clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
        } else {
            let can_start = !self.inputs.is_empty()
                && (!self.format.is_single_stream() || self.single_stream_ready());
            if primary_button(ui, "开始压缩", can_start).clicked() {
                self.start_compress(ui.ctx());
            }
        }

        status_ui(ui, &self.status, self.last_output.as_deref());
    }

    fn extract_ui(&mut self, ui: &mut Ui) {
        let busy = self.is_busy();
        let drag_hot = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());

        if self.archive.is_some() {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("更换压缩包")
                            .font(theme::font(14.0, true))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new("拖入新压缩包，或点击右侧按钮选择")
                            .font(theme::font(12.0, false))
                            .color(TEXT_MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if soft_button(ui, "选择压缩包", false).clicked() && !busy {
                            self.pick_archive_dialog();
                        }
                    });
                });
            });
        } else {
            drop_card(ui, drag_hot, |ui| {
                ui.label(
                    RichText::new("把压缩包拖到这里")
                        .font(theme::font(15.0, true))
                        .color(TEXT),
                );
                ui.add_space(1.0);
                ui.label(
                    RichText::new("支持 .star 以及 ZIP / 7Z / RAR / TAR / GZ / BZ2 / XZ / ZST")
                        .font(theme::font(12.5, false))
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(140.0, 34.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        if soft_button(ui, "选择压缩包", false).clicked() && !busy {
                            self.pick_archive_dialog();
                        }
                    },
                );
            });
        }

        ui.add_space(2.0);

        if let Some(archive) = &self.archive {
            card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::hover());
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
            ui.add_space(2.0);
        }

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

        ui.add_space(2.0);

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
                if soft_button_styled(ui, "修复归档…", false, busy).clicked() {
                    self.pick_repair_start(ui.ctx());
                }
                if soft_button_styled(ui, "合并分卷…", false, busy).clicked() {
                    self.pick_merge_start(ui.ctx());
                }
            });
        });

        ui.add_space(4.0);

        if busy {
            progress_ui(ui, &self.stage, self.progress, self.job.as_ref());
            if let Some(job) = &self.job {
                if soft_button(ui, "取消", false).clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
        } else if primary_button(
            ui,
            "开始解压",
            self.archive.is_some() && self.extract_dest.is_some(),
        )
        .clicked()
        {
            self.start_extract(ui.ctx());
        }

        status_ui(ui, &self.status, self.last_output.as_deref());
    }

    fn minimal_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        apply_minimal_style(ui);
        let busy = self.is_busy();
        let drag_hot = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
            draw_logo(ui.painter(), rect);
            ui.add_space(2.0);
            ui.label(
                RichText::new("简压")
                    .font(theme::font(13.5, true))
                    .color(MIN_TEXT),
            );
            ui.add_space(10.0);
            if minimal_tab_button(ui, "压缩", self.tab == Tab::Compress, !busy).clicked() {
                self.tab = Tab::Compress;
            }
            if minimal_tab_button(ui, "解压", self.tab == Tab::Extract, !busy).clicked() {
                self.tab = Tab::Extract;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if minimal_link_button(ui, "详细", !busy)
                    .on_hover_text("切换到完整界面")
                    .clicked()
                {
                    self.set_ui_style(UiStyle::Detailed, &ctx);
                }
            });
        });
        ui.add_space(4.0);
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
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("拖入文件或文件夹")
                                .font(theme::font(12.5, false))
                                .color(MIN_MUTED),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if minimal_small_button(ui, "添加文件", !busy).clicked() {
                                if let Some(files) = rfd::FileDialog::new().pick_files() {
                                    self.add_inputs(files);
                                    self.status = None;
                                }
                            }
                            if minimal_small_button(ui, "添加文件夹", !busy).clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    self.add_inputs(vec![dir]);
                                    self.status = None;
                                }
                            }
                        });
                    });
                    ui.add_space(16.0);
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
                            if let Some(files) = rfd::FileDialog::new().pick_files() {
                                self.add_inputs(files);
                                self.status = None;
                            }
                        }
                        if minimal_link_button(ui, "＋ 文件夹", !busy).clicked() {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                self.add_inputs(vec![dir]);
                                self.status = None;
                            }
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
                    "更多选项…"
                };
                if minimal_link_button(ui, label, !busy).clicked() {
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
                if minimal_link_button(ui, "…", !busy)
                    .on_hover_text("另存为")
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
                    if minimal_primary_button(ui, "压缩", can_start).clicked() {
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
                    ui.add_space(24.0);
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
                    ui.add_space(24.0);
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
                if minimal_link_button(ui, "…", !busy)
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
                    if minimal_primary_button(ui, "解压", can_start).clicked() {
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
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.ui_style == UiStyle::Minimal {
            ctx.all_styles_mut(apply_minimal_style_to);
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
        if let Some(target) = self.test_switch {
            if self.screenshot_frames >= 6 && !self.test_switch_done {
                self.test_switch_done = true;
                self.set_ui_style(target, &ctx);
            }
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        if let Some(shot_path) = self.screenshot_path.clone() {
            ctx.request_repaint_after(Duration::from_millis(20));
            self.screenshot_frames += 1;
            let shot_at = if self.test_switch.is_some() { 35 } else { 10 };
            if self.screenshot_frames >= shot_at && !self.screenshot_requested {
                self.screenshot_requested = true;
                ctx.request_screenshot(move |img| {
                    let _ = save_color_image_bmp(&shot_path, &img);
                    std::process::exit(0);
                });
            }
        }

        let (fill, margin) = match self.ui_style {
            UiStyle::Minimal => (MIN_BG, Margin::symmetric(12, 10)),
            UiStyle::Detailed => (BG, Margin::symmetric(22, 16)),
        };
        egui::CentralPanel::default()
            .frame(Frame::new().fill(fill).inner_margin(margin))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match self.ui_style {
                            UiStyle::Minimal => self.minimal_ui(ui),
                            UiStyle::Detailed => {
                                self.header(ui);
                                ui.add_space(4.0);
                                self.tabs(ui);
                                ui.add_space(4.0);
                                match self.tab {
                                    Tab::Compress => self.compress_ui(ui),
                                    Tab::Extract => self.extract_ui(ui),
                                }
                            }
                        }
                    });
            });
        self.edit_window(&ctx);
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
}

fn progress_ui(ui: &mut Ui, stage: &str, progress: f32, job: Option<&RunningJob>) {
    ui.horizontal(|ui| {
        let bar_w = (ui.available_width() - 112.0).max(120.0);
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
        if let Some(job) = job {
            if job.cancel.load(Ordering::Relaxed) {
                ui.label(
                    RichText::new("正在取消…")
                        .font(theme::font(12.0, false))
                        .color(TEXT_MUTED),
                );
            }
        }
    });
    ui.label(
        RichText::new(if stage.is_empty() { "处理中" } else { stage })
            .font(theme::font(12.5, false))
            .color(TEXT_MUTED),
    );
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
                            });
                        }
                    }
                });
            });
    }
}

fn apply_minimal_style_to(style: &mut egui::Style) {
    style.spacing.item_spacing = Vec2::new(6.0, 5.0);
    style.spacing.button_padding = Vec2::new(8.0, 3.0);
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
        .min_size(Vec2::new(0.0, 20.0)),
    )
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
            .min_size(Vec2::new(72.0, 26.0)),
        )
    })
    .inner
}

fn minimal_progress_ui(ui: &mut Ui, stage: &str, progress: f32, job: Option<&RunningJob>) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(job) = job {
                if minimal_link_button(ui, "取消", true).clicked() {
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
    ui.label(
        RichText::new(if stage.is_empty() { "处理中" } else { stage })
            .font(theme::font(11.0, false))
            .color(MIN_FAINT),
    );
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
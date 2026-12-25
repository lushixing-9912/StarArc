use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CANCEL_MSG: &str = "操作已取消";

#[derive(Clone, Default)]
pub struct ProgressCtx {
    cb: Option<Arc<dyn Fn(f32, String) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl ProgressCtx {
    pub fn new(
        cb: Option<Arc<dyn Fn(f32, String) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self { cb, cancel }
    }

    pub fn silent() -> Self {
        Self::default()
    }

    pub fn report(&self, fraction: f32, stage: impl Into<String>) {
        if let Some(cb) = &self.cb {
            cb(fraction.clamp(0.0, 1.0), stage.into());
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    pub fn cancel_ref(&self) -> Option<&AtomicBool> {
        self.cancel.as_deref()
    }

    pub fn check_cancel(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(CANCEL_MSG.to_string())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExtractSummary {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.2} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// 把归档里的相对路径规范成安全路径：拒绝绝对路径、盘符和 `..`。
pub fn safe_rel_path(raw: &str) -> Option<PathBuf> {
    let norm = raw.replace('\\', "/");
    // 绝对路径（Unix 根路径、Windows 盘符/UNC）直接拒绝。
    if norm.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in norm.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains('\0') {
            return None;
        }
        let bytes = part.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return None;
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn sanitize_file_stem(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.ends_with(' ') || s.ends_with('.') {
        s.pop();
    }
    let s = s.trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        "归档".to_string()
    } else {
        s
    }
}

pub fn archive_stem(path: &Path) -> String {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("归档")
        .to_ascii_lowercase();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("归档");
    for suffix in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".tbz", ".txz", ".tzst",
    ] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return sanitize_file_stem(&name[..name.len() - suffix.len()]);
        }
    }
    path.file_stem()
        .and_then(|n| n.to_str())
        .map(sanitize_file_stem)
        .unwrap_or_else(|| "归档".to_string())
}

pub fn single_stream_output_name(archive: &Path) -> String {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("解压文件");
    let Some(dot) = name.rfind('.') else {
        return sanitize_file_stem(name);
    };
    if dot == 0 {
        return sanitize_file_stem(name);
    }
    sanitize_file_stem(&name[..dot])
}

pub fn default_extract_dir(archive: &Path) -> PathBuf {
    parent_dir(archive).join(archive_stem(archive))
}

pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = parent_dir(path);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let lower = file_name.to_ascii_lowercase();
    let mut split_at: Option<usize> = None;
    for suffix in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".tbz", ".txz",
        ".tzst", ".star", ".zip", ".7z",
    ] {
        if lower.ends_with(suffix) && file_name.len() > suffix.len() {
            split_at = Some(file_name.len() - suffix.len());
            break;
        }
    }
    let (stem, ext) = match split_at {
        Some(i) => (&file_name[..i], &file_name[i..]),
        None => match file_name.rfind('.') {
            Some(i) if i > 0 => (&file_name[..i], &file_name[i..]),
            _ => (file_name, ""),
        },
    };
    for i in 2..10000 {
        let candidate = parent.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

pub fn temp_path_in(dir: &Path, prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(
        ".{prefix}-{}-{}.tmp",
        std::process::id(),
        nanos
    ))
}

pub fn remove_quiet(path: &Path) {
    let _ = fs::remove_file(path);
}

/// 从任意 Read 流复制到 Write 流，带取消检查与按 `total` 计算的进度回调。
pub fn copy_stream(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    total: u64,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<u64, String> {
    let mut buf = vec![0u8; 128 * 1024];
    let mut done = 0u64;
    loop {
        ctx.check_cancel()?;
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("{stage}失败：{e}"))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("{stage}写入失败：{e}"))?;
        done = done.saturating_add(n as u64);
        if total > 0 {
            let f = (done as f32 / total as f32).clamp(0.0, 1.0);
            ctx.report(start + (end - start) * f, stage);
        }
    }
    Ok(done)
}

pub fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// 把文件按固定大小切分为 `name.part001`、`name.part002`…
pub fn split_file_by_size(path: &Path, part_size: u64) -> Result<Vec<PathBuf>, String> {
    split_file_by_size_ctx(
        path,
        part_size,
        &ProgressCtx::silent(),
        0.0,
        1.0,
        "生成分卷",
    )
}

pub fn split_file_by_size_ctx(
    path: &Path,
    part_size: u64,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<Vec<PathBuf>, String> {
    if part_size == 0 {
        return Err("分卷大小必须大于 0".into());
    }
    let meta = fs::metadata(path).map_err(|e| format!("读取待分卷文件失败：{e}"))?;
    if !meta.is_file() {
        return Err("待分卷目标不是文件".into());
    }
    let total = meta.len();
    let parent = parent_dir(path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "无法获取输出文件名".to_string())?;
    let mut created: Vec<PathBuf> = Vec::new();
    let res = (|| -> Result<Vec<PathBuf>, String> {
        ctx.check_cancel()?;
        let mut input =
            BufReader::new(File::open(path).map_err(|e| format!("打开待分卷文件失败：{e}"))?);
        let mut parts = Vec::new();
        let mut idx = 1usize;
        let mut remaining = total;
        let mut buf = vec![0u8; 128 * 1024];
        if total == 0 {
            let p = parent.join(format!("{name}.part001"));
            File::create(&p).map_err(|e| format!("创建分卷失败：{e}"))?;
            created.push(p.clone());
            parts.push(p);
            ctx.report(end, stage);
            return Ok(parts);
        }
        while remaining > 0 {
            ctx.check_cancel()?;
            let part_path = parent.join(format!("{name}.part{idx:03}"));
            let mut out = BufWriter::new(
                File::create(&part_path)
                    .map_err(|e| format!("创建分卷 {} 失败：{e}", part_path.display()))?,
            );
            created.push(part_path.clone());
            let mut part_left = part_size.min(remaining);
            while part_left > 0 {
                ctx.check_cancel()?;
                let want = part_left.min(buf.len() as u64) as usize;
                let n = input
                    .read(&mut buf[..want])
                    .map_err(|e| format!("读取待分卷文件失败：{e}"))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| format!("写入分卷失败：{e}"))?;
                part_left -= n as u64;
                remaining -= n as u64;
                let f = ((total - remaining) as f32 / total as f32).clamp(0.0, 1.0);
                ctx.report(start + (end - start) * f, stage);
            }
            out.flush().map_err(|e| format!("刷新分卷失败：{e}"))?;
            parts.push(part_path);
            idx += 1;
        }
        ctx.report(end, stage);
        Ok(parts)
    })();
    if res.is_err() {
        for p in &created {
            remove_quiet(p);
        }
    }
    res
}

pub fn split_part_base_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let pos = lower.rfind(".part")?;
    let digits = &name[pos + 5..];
    if digits.len() >= 3 && digits.chars().all(|c| c.is_ascii_digit()) {
        Some(name[..pos].to_string())
    } else {
        None
    }
}

/// 按 `.part001` 起连续编号列出全部分卷；输入可以是第一分卷或原始归档名。
pub fn list_split_parts(path: &Path) -> Result<Vec<PathBuf>, String> {
    let parent = parent_dir(path);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "无法识别分卷文件名".to_string())?;
    let base = split_part_base_name(fname).unwrap_or_else(|| fname.to_string());
    let first = parent.join(format!("{base}.part001"));
    if !first.is_file() {
        return Err(format!("未找到分卷文件：{}", first.display()));
    }
    let mut parts = Vec::new();
    let mut i = 1usize;
    loop {
        let p = parent.join(format!("{base}.part{i:03}"));
        if p.is_file() {
            parts.push(p);
            i += 1;
        } else {
            break;
        }
    }
    Ok(parts)
}

pub fn join_split_parts(parts: &[PathBuf], output: &Path) -> Result<u64, String> {
    join_split_parts_ctx(
        parts,
        output,
        &ProgressCtx::silent(),
        0.0,
        1.0,
        "合并分卷",
    )
}

pub fn join_split_parts_ctx(
    parts: &[PathBuf],
    output: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<u64, String> {
    if parts.is_empty() {
        return Err("没有可合并的分卷".into());
    }
    let total_size: u64 = parts
        .iter()
        .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    let mut created = false;
    let res = (|| -> Result<u64, String> {
        ctx.check_cancel()?;
        let parent = parent_dir(output);
        fs::create_dir_all(&parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
        let file = File::create(output).map_err(|e| format!("创建合并文件失败：{e}"))?;
        created = true;
        let mut out = BufWriter::new(file);
        let mut total = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        for part in parts {
            ctx.check_cancel()?;
            let mut input = BufReader::new(
                File::open(part)
                    .map_err(|e| format!("打开分卷 {} 失败：{e}", part.display()))?,
            );
            loop {
                ctx.check_cancel()?;
                let n = input
                    .read(&mut buf)
                    .map_err(|e| format!("读取分卷 {} 失败：{e}", part.display()))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| format!("写入合并文件失败：{e}"))?;
                total += n as u64;
                if total_size > 0 {
                    let f = (total as f32 / total_size as f32).clamp(0.0, 1.0);
                    ctx.report(start + (end - start) * f, stage);
                }
            }
        }
        out.flush().map_err(|e| format!("刷新合并文件失败：{e}"))?;
        ctx.report(end, stage);
        Ok(total)
    })();
    if res.is_err() && created {
        remove_quiet(output);
    }
    res
}

pub fn merge_split_parts(input: &Path, output: &Path) -> Result<u64, String> {
    merge_split_parts_ctx(
        input,
        output,
        &ProgressCtx::silent(),
        0.0,
        1.0,
        "合并分卷",
    )
}

pub fn merge_split_parts_ctx(
    input: &Path,
    output: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<u64, String> {
    let parts = list_split_parts(input)?;
    join_split_parts_ctx(&parts, output, ctx, start, end, stage)
}

/// 若输入为分卷（或原始文件不存在但存在同名 `.part001`），合并到临时文件后返回临时路径；
/// 否则返回原路径。调用方需要在 `Some(temp)` 时清理临时文件。
pub fn resolve_split_input(path: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
    resolve_split_input_ctx(path, &ProgressCtx::silent(), 0.0, 1.0, "合并分卷")
}

pub fn resolve_split_input_ctx(
    path: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let is_part = split_part_base_name(fname).is_some();
    if path.is_file() && !is_part {
        return Ok((path.to_path_buf(), None));
    }
    if is_part || !path.exists() {
        let parent = parent_dir(path);
        let base = split_part_base_name(fname).unwrap_or_else(|| fname.to_string());
        let first = parent.join(format!("{base}.part001"));
        if first.is_file() {
            let parts = list_split_parts(path)?;
            let tmp = temp_path_in(&std::env::temp_dir(), "stararc-join");
            if let Err(e) = join_split_parts_ctx(&parts, &tmp, ctx, start, end, stage) {
                remove_quiet(&tmp);
                return Err(e);
            }
            return Ok((tmp.clone(), Some(tmp)));
        }
    }
    Ok((path.to_path_buf(), None))
}
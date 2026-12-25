use crate::container;
use crate::util::{
    copy_stream, default_extract_dir, extension_lower, format_bytes, resolve_split_input,
    resolve_split_input_ctx, safe_rel_path, single_stream_output_name, ExtractSummary,
    ProgressCtx, CANCEL_MSG,
};
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Star,
    Zip,
    Rar,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Gz,
    Bz2,
    Xz,
    Zstd,
}

impl ArchiveKind {
    pub fn label(self) -> &'static str {
        match self {
            ArchiveKind::Star => "StarArc 归档",
            ArchiveKind::Zip => "ZIP 归档",
            ArchiveKind::Rar => "RAR 归档",
            ArchiveKind::SevenZ => "7Z 归档",
            ArchiveKind::Tar => "TAR 归档",
            ArchiveKind::TarGz => "TAR.GZ 归档",
            ArchiveKind::TarBz2 => "TAR.BZ2 归档",
            ArchiveKind::TarXz => "TAR.XZ 归档",
            ArchiveKind::TarZst => "TAR.ZST 归档",
            ArchiveKind::Gz => "GZ 压缩流",
            ArchiveKind::Bz2 => "BZ2 压缩流",
            ArchiveKind::Xz => "XZ 压缩流",
            ArchiveKind::Zstd => "ZSTD 压缩流",
        }
    }

    pub fn is_single_stream(self) -> bool {
        matches!(
            self,
            ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz | ArchiveKind::Zstd
        )
    }
}

#[derive(Clone, Debug)]
pub struct ArchiveInfo {
    pub kind: ArchiveKind,
    pub files: usize,
    pub bytes: u64,
}

fn looks_like_tar_prefix(buf: &[u8]) -> bool {
    buf.len() >= 262 && &buf[257..262] == b"ustar"
}

fn probe_reader_tar<R: Read>(mut reader: R) -> bool {
    let mut buf = [0u8; 512];
    let mut n = 0usize;
    while n < buf.len() {
        match reader.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return false,
        }
    }
    looks_like_tar_prefix(&buf[..n])
}

fn file_name_lower(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn probe_gzip(path: &Path) -> bool {
    File::open(path)
        .map(|f| probe_reader_tar(flate2::read::GzDecoder::new(f)))
        .unwrap_or(false)
}

fn probe_bzip2(path: &Path) -> bool {
    File::open(path)
        .map(|f| probe_reader_tar(bzip2::read::BzDecoder::new(f)))
        .unwrap_or(false)
}

fn probe_xz(path: &Path) -> bool {
    File::open(path)
        .map(|f| probe_reader_tar(xz2::read::XzDecoder::new(f)))
        .unwrap_or(false)
}

fn probe_zstd(path: &Path) -> bool {
    File::open(path)
        .ok()
        .and_then(|f| zstd::stream::read::Decoder::new(f).ok())
        .map(probe_reader_tar)
        .unwrap_or(false)
}

pub fn detect_kind(path: &Path) -> Result<ArchiveKind, String> {
    let mut head = [0u8; 8];
    let mut f = File::open(path).map_err(|e| format!("无法打开文件：{e}"))?;
    let n = f.read(&mut head).unwrap_or(0);
    let lower = file_name_lower(path);
    let ext = extension_lower(path);

    if n >= 8 && &head == container::MAGIC {
        return Ok(ArchiveKind::Star);
    }
    if n >= 4
        && (&head[..4] == b"PK\x03\x04" || &head[..4] == b"PK\x05\x06" || &head[..4] == b"PK\x07\x08")
    {
        return Ok(ArchiveKind::Zip);
    }
    if n >= 6 && &head[..6] == b"Rar!\x1a\x07" {
        return Ok(ArchiveKind::Rar);
    }
    if n >= 6 && &head[..6] == b"7z\xbc\xaf\x27\x1c" {
        return Ok(ArchiveKind::SevenZ);
    }
    if n >= 2 && head[0] == 0x1f && head[1] == 0x8b {
        return Ok(
            if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || probe_gzip(path) {
                ArchiveKind::TarGz
            } else {
                ArchiveKind::Gz
            },
        );
    }
    if n >= 3 && &head[..3] == b"BZh" {
        return Ok(
            if lower.ends_with(".tar.bz2")
                || lower.ends_with(".tbz2")
                || lower.ends_with(".tbz")
                || probe_bzip2(path)
            {
                ArchiveKind::TarBz2
            } else {
                ArchiveKind::Bz2
            },
        );
    }
    if n >= 6 && head[..6] == [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00] {
        return Ok(
            if lower.ends_with(".tar.xz") || lower.ends_with(".txz") || probe_xz(path) {
                ArchiveKind::TarXz
            } else {
                ArchiveKind::Xz
            },
        );
    }
    if n >= 4 && head[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        return Ok(
            if lower.ends_with(".tar.zst")
                || lower.ends_with(".tzst")
                || probe_zstd(path)
            {
                ArchiveKind::TarZst
            } else {
                ArchiveKind::Zstd
            },
        );
    }

    match ext.as_str() {
        "star" => Ok(ArchiveKind::Star),
        "zip" => Ok(ArchiveKind::Zip),
        "rar" => Ok(ArchiveKind::Rar),
        "7z" => Ok(ArchiveKind::SevenZ),
        "tar" => Ok(ArchiveKind::Tar),
        "tgz" => Ok(ArchiveKind::TarGz),
        "tbz2" | "tbz" => Ok(ArchiveKind::TarBz2),
        "txz" => Ok(ArchiveKind::TarXz),
        "tzst" => Ok(ArchiveKind::TarZst),
        "gz" => Ok(ArchiveKind::Gz),
        "bz2" => Ok(ArchiveKind::Bz2),
        "xz" => Ok(ArchiveKind::Xz),
        "zst" | "zstd" => Ok(ArchiveKind::Zstd),
        _ => {
            if probe_reader_tar(
                File::open(path).map_err(|e| format!("无法打开文件：{e}"))?,
            ) {
                Ok(ArchiveKind::Tar)
            } else {
                Err("暂不支持该文件格式".into())
            }
        }
    }
}

pub fn is_archive_path(path: &Path) -> bool {
    detect_kind(path).is_ok()
}

pub fn unpack_tar_reader<R: Read>(
    reader: R,
    dest: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<ExtractSummary, String> {
    fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let mut ar = tar::Archive::new(reader);
    let entries = ar
        .entries()
        .map_err(|e| format!("读取 TAR 失败：{e}"))?;
    let mut summary = ExtractSummary::default();
    let mut seen = 0usize;
    for item in entries {
        ctx.check_cancel()?;
        let mut entry = item.map_err(|e| format!("读取 TAR 条目失败：{e}"))?;
        let et = entry.header().entry_type();
        let raw = entry
            .path()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let Some(rel) = safe_rel_path(&raw) else {
            continue;
        };
        if et.is_dir() {
            fs::create_dir_all(dest.join(&rel))
                .map_err(|e| format!("创建目录 {} 失败：{e}", rel.display()))?;
            summary.dirs += 1;
        } else if et.is_file() {
            let target = dest.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
            }
            let ok = entry
                .unpack_in(dest)
                .map_err(|e| format!("解压 {} 失败：{e}", rel.display()))?;
            if ok {
                summary.files += 1;
                summary.bytes = summary.bytes.saturating_add(entry.size());
            }
        } else {
            continue;
        }
        seen += 1;
        let frac = 1.0 - 1.0 / (1.0 + seen as f32 * 0.12);
        ctx.report(start + (end - start) * frac, "写入文件");
    }
    Ok(summary)
}

pub fn unpack_tar_file(
    path: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<ExtractSummary, String> {
    let file = File::open(path).map_err(|e| format!("打开 TAR 失败：{e}"))?;
    unpack_tar_reader(BufReader::new(file), dest, ctx, start, end)
}

fn copy_entry_stream(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    ctx: &ProgressCtx,
    total: u64,
    done: &mut u64,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<u64, String> {
    let mut buf = vec![0u8; 128 * 1024];
    let mut this = 0u64;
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
            .map_err(|e| format!("写入文件失败：{e}"))?;
        this = this.saturating_add(n as u64);
        *done = done.saturating_add(n as u64);
        if total > 0 {
            let f = (*done as f32 / total as f32).clamp(0.0, 1.0);
            ctx.report(start + (end - start) * f, stage);
        }
    }
    Ok(this)
}

/// ZIP 文件名解码：现代归档多用 UTF-8；Windows 下由资源管理器、WinRAR、
/// bsdtar 等工具创建的旧式 ZIP 往往不带 UTF-8 标志并用 GBK 存中文名，
/// 这里先按 UTF-8 解码，失败后按 GBK（代码页 936）转换。
pub(crate) fn decode_zip_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        if !raw.is_empty() {
            #[link(name = "kernel32")]
            extern "system" {
                fn MultiByteToWideChar(
                    code_page: u32,
                    dw_flags: u32,
                    lp_multi_byte_str: *const u8,
                    cb_multi_byte: i32,
                    lp_wide_char_str: *mut u16,
                    cch_wide_char: i32,
                ) -> i32;
            }
            let len = raw.len().min(i32::MAX as usize) as i32;
            let need = unsafe {
                MultiByteToWideChar(936, 0, raw.as_ptr(), len, std::ptr::null_mut(), 0)
            };
            if need > 0 {
                let mut buf = vec![0u16; need as usize];
                let written = unsafe {
                    MultiByteToWideChar(936, 0, raw.as_ptr(), len, buf.as_mut_ptr(), need)
                };
                if written > 0 {
                    buf.truncate(written as usize);
                    return String::from_utf16_lossy(&buf);
                }
            }
        }
    }
    String::from_utf8_lossy(raw).into_owned()
}

fn zip_entry_err(prefix: &str, e: zip::result::ZipError) -> String {
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("invalid") || lower.contains("decrypt") {
        format!("{prefix}：密码错误或加密数据已损坏（{text}）")
    } else {
        format!("{prefix}：{text}")
    }
}

pub(crate) fn zip_open_entry<'a>(
    zip: &'a mut zip::ZipArchive<File>,
    i: usize,
    encrypted: bool,
    password: Option<&str>,
) -> Result<zip::read::ZipFile<'a, File>, String> {
    if encrypted {
        let pw = password
            .filter(|p| !p.is_empty())
            .ok_or_else(|| "该 ZIP 已加密，请输入密码".to_string())?;
        zip.by_index_decrypt(i, pw.as_bytes())
            .map_err(|e| zip_entry_err("解压 ZIP 失败", e))
    } else {
        zip.by_index(i)
            .map_err(|e| zip_entry_err("读取 ZIP 条目失败", e))
    }
}

pub(crate) fn zip_encrypted_flags(
    zip: &mut zip::ZipArchive<File>,
    password: Option<&str>,
) -> Result<Vec<bool>, String> {
    let len = zip.len();
    let mut flags = Vec::with_capacity(len);
    for i in 0..len {
        let first = zip.by_index(i).map(|e| e.encrypted());
        let enc = match first {
            Ok(enc) => enc,
            Err(_) => {
                let pw = password.filter(|p| !p.is_empty());
                if let Some(pw) = pw {
                    let e = zip
                        .by_index_decrypt(i, pw.as_bytes())
                        .map_err(|e| zip_entry_err("读取 ZIP 条目失败", e))?;
                    e.encrypted()
                } else {
                    return Err("该 ZIP 已加密，请输入密码".into());
                }
            }
        };
        flags.push(enc);
    }
    Ok(flags)
}

fn extract_zip(
    path: &Path,
    dest: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    let file = File::open(path).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
    let len = zip.len();
    let flags = zip_encrypted_flags(&mut zip, password)?;
    let mut total = 0u64;
    for i in 0..len {
        if let Ok(e) = zip_open_entry(&mut zip, i, flags[i], password) {
            if !e.is_dir() {
                total = total.saturating_add(e.size());
            }
        }
    }
    fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let mut summary = ExtractSummary::default();
    let mut done = 0u64;
    for i in 0..len {
        ctx.check_cancel()?;
        let mut entry = zip_open_entry(&mut zip, i, flags[i], password)?;
        let name = decode_zip_name(entry.name_raw()).replace('\\', "/");
        let Some(rel) = safe_rel_path(&name) else {
            continue;
        };
        let target = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("创建目录失败：{e}"))?;
            summary.dirs += 1;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
            }
            let mut out = File::create(&target)
                .map_err(|e| format!("创建 {} 失败：{e}", rel.display()))?;
            let copied = copy_entry_stream(
                &mut entry,
                &mut out,
                ctx,
                total,
                &mut done,
                0.02,
                0.98,
                "解压 ZIP",
            )?;
            summary.files += 1;
            summary.bytes = summary.bytes.saturating_add(copied);
        }
        ctx.report(
            0.02 + 0.96 * (i + 1) as f32 / len.max(1) as f32,
            "解压 ZIP",
        );
    }
    Ok(summary)
}

fn extract_sevenz(
    path: &Path,
    dest: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    let password = sevenz_rust2::Password::from(password.unwrap_or(""));
    let mut reader = sevenz_rust2::ArchiveReader::open(path, password)
        .map_err(|e| format!("打开 7Z 失败（若已加密请核对密码）：{e}"))?;
    let mut total = 0u64;
    for e in &reader.archive().files {
        if !e.is_anti_item && !e.is_directory {
            total = total.saturating_add(e.size);
        }
    }
    fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let mut summary = ExtractSummary::default();
    let mut done = 0u64;
    let mut my_err: Option<String> = None;
    let result = reader.for_each_entries(|entry, r| {
        if let Err(e) = ctx.check_cancel() {
            my_err = Some(e);
            return Err(sevenz_rust2::Error::Other("cancel".into()));
        }
        if entry.is_anti_item {
            return Ok(true);
        }
        let Some(rel) = safe_rel_path(&entry.name) else {
            return Ok(true);
        };
        let target = dest.join(&rel);
        if entry.is_directory {
            if let Err(e) = fs::create_dir_all(&target) {
                my_err = Some(format!("创建目录失败：{e}"));
                return Err(sevenz_rust2::Error::Other("mkdir".into()));
            }
            summary.dirs += 1;
            return Ok(true);
        }
        if let Some(parent) = target.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                my_err = Some(format!("创建目录失败：{e}"));
                return Err(sevenz_rust2::Error::Other("mkdir".into()));
            }
        }
        let mut out = match File::create(&target) {
            Ok(f) => f,
            Err(e) => {
                my_err = Some(format!("创建 {} 失败：{e}", rel.display()));
                return Err(sevenz_rust2::Error::Other("create".into()));
            }
        };
        match copy_entry_stream(r, &mut out, ctx, total, &mut done, 0.02, 0.98, "解压 7Z") {
            Ok(copied) => {
                summary.files += 1;
                summary.bytes = summary.bytes.saturating_add(copied);
                Ok(true)
            }
            Err(e) => {
                my_err = Some(e);
                Err(sevenz_rust2::Error::Other("copy".into()))
            }
        }
    });
    if let Some(e) = my_err {
        return Err(e);
    }
    if ctx.is_cancelled() {
        return Err(CANCEL_MSG.to_string());
    }
    result.map_err(|e| format!("解压 7Z 失败：{e}"))?;
    Ok(summary)
}

fn map_rar_err(e: impl std::fmt::Display) -> String {
    format!("解压 RAR 失败：{e}")
}

fn extract_rar(
    path: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    let mut total = 0u64;
    if let Ok(it) = unrar::Archive::new(path).open_for_listing() {
        for h in it.flatten() {
            if !h.is_directory() {
                total = total.saturating_add(h.unpacked_size);
            }
        }
    }
    fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let mut opened = unrar::Archive::new(path)
        .open_for_processing()
        .map_err(map_rar_err)?;
    let mut summary = ExtractSummary::default();
    let mut done = 0u64;
    loop {
        ctx.check_cancel()?;
        let header = match opened.read_header().map_err(map_rar_err)? {
            Some(h) => h,
            None => break,
        };
        let (name, is_dir, size, encrypted, attrs) = {
            let e = header.entry();
            (
                e.filename.to_string_lossy().replace('\\', "/"),
                e.is_directory(),
                e.unpacked_size,
                e.is_encrypted(),
                e.file_attr,
            )
        };
        if encrypted {
            return Err("该 RAR 含加密内容，当前版本暂不支持密码解压".into());
        }
        if attrs & 0x400 != 0 {
            opened = header.skip().map_err(map_rar_err)?;
            continue;
        }
        let Some(rel) = safe_rel_path(&name) else {
            opened = header.skip().map_err(map_rar_err)?;
            continue;
        };
        let target = dest.join(&rel);
        if is_dir {
            fs::create_dir_all(&target).map_err(|e| format!("创建目录失败：{e}"))?;
            summary.dirs += 1;
            opened = header.skip().map_err(map_rar_err)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        if target.exists() {
            let _ = fs::remove_file(&target);
        }
        opened = header.extract_to(&target).map_err(map_rar_err)?;
        summary.files += 1;
        summary.bytes = summary.bytes.saturating_add(size);
        done = done.saturating_add(size);
        if total > 0 {
            let f = (done as f32 / total as f32).clamp(0.0, 1.0);
            ctx.report(0.02 + 0.96 * f, "解压 RAR");
        }
    }
    Ok(summary)
}

fn extract_single_stream(
    mut reader: Box<dyn Read>,
    archive: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
    let name = single_stream_output_name(archive);
    let target = dest.join(&name);
    let mut out = File::create(&target).map_err(|e| format!("创建 {} 失败：{e}", target.display()))?;
    ctx.report(0.02, "解压数据");
    let copied = copy_stream(&mut reader, &mut out, 0, ctx, 0.02, 0.98, "解压数据")?;
    out.flush().map_err(|e| format!("写入文件失败：{e}"))?;
    ctx.report(1.0, "解压完成");
    Ok(ExtractSummary {
        files: 1,
        dirs: 0,
        bytes: copied,
    })
}

pub fn extract_any(
    path: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    extract_any_with_password(path, dest, None, ctx)
}

pub fn extract_any_with_password(
    path: &Path,
    dest: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    ctx.report(0.0, "准备解压");
    let (real, split_tmp) = resolve_split_input_ctx(path, ctx, 0.0, 0.04, "合并分卷")?;
    let password = password.filter(|p| !p.is_empty());
    let result = (|| -> Result<ExtractSummary, String> {
        let kind = detect_kind(&real)?;
        match kind {
            ArchiveKind::Star => container::extract_star_with_password(&real, dest, password, ctx),
            ArchiveKind::Zip => extract_zip(&real, dest, password, ctx),
            ArchiveKind::Rar => extract_rar(&real, dest, ctx),
            ArchiveKind::SevenZ => extract_sevenz(&real, dest, password, ctx),
            ArchiveKind::Tar => {
                let f = File::open(&real).map_err(|e| format!("打开 TAR 失败：{e}"))?;
                unpack_tar_reader(BufReader::new(f), dest, ctx, 0.02, 0.98)
            }
            ArchiveKind::TarGz => {
                let f = File::open(&real).map_err(|e| format!("打开 TAR.GZ 失败：{e}"))?;
                unpack_tar_reader(
                    BufReader::new(flate2::read::GzDecoder::new(f)),
                    dest,
                    ctx,
                    0.02,
                    0.98,
                )
            }
            ArchiveKind::TarBz2 => {
                let f = File::open(&real).map_err(|e| format!("打开 TAR.BZ2 失败：{e}"))?;
                unpack_tar_reader(
                    BufReader::new(bzip2::read::BzDecoder::new(f)),
                    dest,
                    ctx,
                    0.02,
                    0.98,
                )
            }
            ArchiveKind::TarXz => {
                let f = File::open(&real).map_err(|e| format!("打开 TAR.XZ 失败：{e}"))?;
                unpack_tar_reader(
                    BufReader::new(xz2::read::XzDecoder::new(f)),
                    dest,
                    ctx,
                    0.02,
                    0.98,
                )
            }
            ArchiveKind::TarZst => {
                let f = File::open(&real).map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                let dec = zstd::stream::read::Decoder::new(f)
                    .map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                unpack_tar_reader(BufReader::new(dec), dest, ctx, 0.02, 0.98)
            }
            ArchiveKind::Gz => {
                let f = File::open(&real).map_err(|e| format!("打开 GZ 失败：{e}"))?;
                extract_single_stream(
                    Box::new(flate2::read::GzDecoder::new(f)),
                    &real,
                    dest,
                    ctx,
                )
            }
            ArchiveKind::Bz2 => {
                let f = File::open(&real).map_err(|e| format!("打开 BZ2 失败：{e}"))?;
                extract_single_stream(Box::new(bzip2::read::BzDecoder::new(f)), &real, dest, ctx)
            }
            ArchiveKind::Xz => {
                let f = File::open(&real).map_err(|e| format!("打开 XZ 失败：{e}"))?;
                extract_single_stream(Box::new(xz2::read::XzDecoder::new(f)), &real, dest, ctx)
            }
            ArchiveKind::Zstd => {
                let f = File::open(&real).map_err(|e| format!("打开 ZSTD 失败：{e}"))?;
                let dec = zstd::stream::read::Decoder::new(f)
                    .map_err(|e| format!("打开 ZSTD 失败：{e}"))?;
                extract_single_stream(Box::new(dec), &real, dest, ctx)
            }
        }
    })();
    if let Some(tmp) = split_tmp {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn inspect_archive(path: &Path) -> Result<ArchiveInfo, String> {
    inspect_archive_with_password(path, None)
}

pub fn inspect_archive_with_password(
    path: &Path,
    password: Option<&str>,
) -> Result<ArchiveInfo, String> {
    let (real, split_tmp) = resolve_split_input(path)?;
    let password = password.filter(|p| !p.is_empty());
    let result = (|| -> Result<ArchiveInfo, String> {
        let kind = detect_kind(&real)?;
        match kind {
            ArchiveKind::Star => {
                let header = container::list_star(&real)?;
                Ok(ArchiveInfo {
                    kind,
                    files: header.entries.iter().filter(|e| !e.is_dir).count(),
                    bytes: header.entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum(),
                })
            }
            ArchiveKind::Zip => {
                let file = File::open(&real).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
                let mut zip =
                    zip::ZipArchive::new(file).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
                let flags = zip_encrypted_flags(&mut zip, password)?;
                let mut files = 0usize;
                let mut bytes = 0u64;
                for i in 0..flags.len() {
                    if let Ok(e) = zip_open_entry(&mut zip, i, flags[i], password) {
                        if !e.is_dir() {
                            files += 1;
                            bytes = bytes.saturating_add(e.size());
                        }
                    }
                }
                Ok(ArchiveInfo { kind, files, bytes })
            }
            ArchiveKind::Rar => {
                let it = unrar::Archive::new(&real)
                    .open_for_listing()
                    .map_err(map_rar_err)?;
                let mut files = 0usize;
                let mut bytes = 0u64;
                for h in it.flatten() {
                    if !h.is_directory() {
                        files += 1;
                        bytes = bytes.saturating_add(h.unpacked_size);
                    }
                }
                Ok(ArchiveInfo { kind, files, bytes })
            }
            ArchiveKind::SevenZ => {
                let password = sevenz_rust2::Password::from(password.unwrap_or(""));
                let reader = sevenz_rust2::ArchiveReader::open(&real, password)
                    .map_err(|e| format!("打开 7Z 失败（若已加密请核对密码）：{e}"))?;
                let mut files = 0usize;
                let mut bytes = 0u64;
                for e in &reader.archive().files {
                    if !e.is_anti_item && !e.is_directory {
                        files += 1;
                        bytes = bytes.saturating_add(e.size);
                    }
                }
                Ok(ArchiveInfo { kind, files, bytes })
            }
            ArchiveKind::Tar
            | ArchiveKind::TarGz
            | ArchiveKind::TarBz2
            | ArchiveKind::TarXz
            | ArchiveKind::TarZst => {
                let count_reader = |reader: Box<dyn Read>| -> Result<(usize, u64), String> {
                    let mut ar = tar::Archive::new(reader);
                    let mut files = 0usize;
                    let mut bytes = 0u64;
                    for e in ar.entries().map_err(|e| format!("读取 TAR 失败：{e}"))? {
                        let entry = e.map_err(|e| format!("读取 TAR 条目失败：{e}"))?;
                        if entry.header().entry_type().is_file() {
                            files += 1;
                            bytes = bytes.saturating_add(entry.size());
                        }
                    }
                    Ok((files, bytes))
                };
                let (files, bytes) = match kind {
                    ArchiveKind::Tar => count_reader(Box::new(BufReader::new(
                        File::open(&real).map_err(|e| format!("打开 TAR 失败：{e}"))?,
                    )))?,
                    ArchiveKind::TarGz => count_reader(Box::new(BufReader::new(
                        flate2::read::GzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.GZ 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarBz2 => count_reader(Box::new(BufReader::new(
                        bzip2::read::BzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.BZ2 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarXz => count_reader(Box::new(BufReader::new(
                        xz2::read::XzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.XZ 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarZst => {
                        let f = File::open(&real).map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                        let dec = zstd::stream::read::Decoder::new(f)
                            .map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                        count_reader(Box::new(BufReader::new(dec)))?
                    }
                    _ => unreachable!(),
                };
                Ok(ArchiveInfo { kind, files, bytes })
            }
            _ => Ok(ArchiveInfo {
                kind,
                files: 1,
                bytes: 0,
            }),
        }
    })();
    if let Some(tmp) = split_tmp {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn describe_archive(path: &Path, info: Option<&ArchiveInfo>) -> String {
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    match info {
        Some(i) if i.kind.is_single_stream() => format!("{} · {}", i.kind.label(), format_bytes(size)),
        Some(i) => format!(
            "{} · {} 个文件 · {}（压缩包 {}）",
            i.kind.label(),
            i.files,
            format_bytes(i.bytes),
            format_bytes(size)
        ),
        None => {
            let kind = detect_kind(path)
                .map(|k| k.label())
                .unwrap_or("压缩文件");
            format!("{kind} · {}", format_bytes(size))
        }
    }
}

pub fn suggest_extract_dir(archive: &Path) -> PathBuf {
    default_extract_dir(archive)
}
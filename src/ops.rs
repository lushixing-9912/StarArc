use crate::container::{self, ArchiveFormat, CreateOptions, Profile};
use crate::formats::{self, ArchiveKind};
use crate::util::{
    extension_lower, merge_split_parts_ctx, parent_dir, resolve_split_input_ctx, safe_rel_path,
    single_stream_output_name, split_part_base_name, temp_path_in, ProgressCtx, CANCEL_MSG,
};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct EntryInfo {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub encrypted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct EditOptions {
    pub add: Vec<PathBuf>,
    pub delete: Vec<String>,
    pub rename: Vec<(String, String)>,
    pub password: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EditSummary {
    pub added: usize,
    pub deleted: usize,
    pub renamed: usize,
    pub total_entries: usize,
}

fn is_split_part_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    split_part_base_name(name).is_some()
}

fn normalize_entry_name(name: &str) -> String {
    name.replace('\\', "/").trim_end_matches('/').to_string()
}

fn kind_editable(kind: ArchiveKind) -> bool {
    matches!(
        kind,
        ArchiveKind::Star
            | ArchiveKind::Zip
            | ArchiveKind::SevenZ
            | ArchiveKind::Tar
            | ArchiveKind::TarGz
            | ArchiveKind::TarBz2
            | ArchiveKind::TarXz
            | ArchiveKind::TarZst
    )
}

fn kind_to_create_format(kind: ArchiveKind) -> Option<ArchiveFormat> {
    match kind {
        ArchiveKind::Star => Some(ArchiveFormat::Star),
        ArchiveKind::Zip => Some(ArchiveFormat::Zip),
        ArchiveKind::SevenZ => Some(ArchiveFormat::SevenZ),
        ArchiveKind::Tar => Some(ArchiveFormat::Tar),
        ArchiveKind::TarGz => Some(ArchiveFormat::TarGz),
        ArchiveKind::TarBz2 => Some(ArchiveFormat::TarBz2),
        ArchiveKind::TarXz => Some(ArchiveFormat::TarXz),
        ArchiveKind::TarZst => Some(ArchiveFormat::TarZst),
        _ => None,
    }
}

/// 列出归档内部条目。
pub fn list_entries(
    path: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<(ArchiveKind, Vec<EntryInfo>), String> {
    let (real, split_tmp) = resolve_split_input_ctx(path, ctx, 0.0, 0.05, "合并分卷")?;
    let password = password.filter(|p| !p.is_empty());
    let result = (|| -> Result<(ArchiveKind, Vec<EntryInfo>), String> {
        let kind = formats::detect_kind(&real)?;
        let entries = match kind {
            ArchiveKind::Star => {
                let header = container::list_star(&real)?;
                let encrypted = header.encryption.is_some();
                header
                    .entries
                    .iter()
                    .map(|e| EntryInfo {
                        name: normalize_entry_name(&e.path),
                        size: e.size,
                        is_dir: e.is_dir,
                        encrypted,
                    })
                    .collect()
            }
            ArchiveKind::Zip => {
                let file = File::open(&real).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
                let mut zip =
                    zip::ZipArchive::new(file).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
                let flags = formats::zip_encrypted_flags(&mut zip, password)?;
                let mut out = Vec::with_capacity(flags.len());
                for i in 0..flags.len() {
                    let e = formats::zip_open_entry(&mut zip, i, flags[i], password)?;
                    let name = formats::decode_zip_name(e.name_raw());
                    out.push(EntryInfo {
                        name: normalize_entry_name(&name),
                        size: if e.is_dir() { 0 } else { e.size() },
                        is_dir: e.is_dir(),
                        encrypted: flags[i],
                    });
                }
                out
            }
            ArchiveKind::SevenZ => {
                let pw = sevenz_rust2::Password::from(password.unwrap_or(""));
                let reader = sevenz_rust2::ArchiveReader::open(&real, pw)
                    .map_err(|e| format!("打开 7Z 失败（若已加密请核对密码）：{e}"))?;
                reader
                    .archive()
                    .files
                    .iter()
                    .filter(|e| !e.is_anti_item)
                    .map(|e| EntryInfo {
                        name: normalize_entry_name(&e.name),
                        size: if e.is_directory { 0 } else { e.size },
                        is_dir: e.is_directory,
                        encrypted: false,
                    })
                    .collect()
            }
            ArchiveKind::Rar => {
                let it = unrar::Archive::new(&real)
                    .open_for_listing()
                    .map_err(|e| format!("读取 RAR 失败：{e}"))?;
                let mut out = Vec::new();
                for h in it.flatten() {
                    out.push(EntryInfo {
                        name: normalize_entry_name(&h.filename.to_string_lossy()),
                        size: if h.is_directory() { 0 } else { h.unpacked_size },
                        is_dir: h.is_directory(),
                        encrypted: h.is_encrypted(),
                    });
                }
                out
            }
            ArchiveKind::Tar
            | ArchiveKind::TarGz
            | ArchiveKind::TarBz2
            | ArchiveKind::TarXz
            | ArchiveKind::TarZst => {
                let read_tar = |reader: Box<dyn Read>| -> Result<Vec<EntryInfo>, String> {
                    let mut ar = tar::Archive::new(reader);
                    let mut out = Vec::new();
                    for e in ar.entries().map_err(|e| format!("读取 TAR 失败：{e}"))? {
                        let entry = e.map_err(|e| format!("读取 TAR 条目失败：{e}"))?;
                        let raw = entry
                            .path()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        let is_dir = entry.header().entry_type().is_dir();
                        out.push(EntryInfo {
                            name: normalize_entry_name(&raw),
                            size: if is_dir { 0 } else { entry.size() },
                            is_dir,
                            encrypted: false,
                        });
                    }
                    Ok(out)
                };
                match kind {
                    ArchiveKind::Tar => read_tar(Box::new(BufReader::new(
                        File::open(&real).map_err(|e| format!("打开 TAR 失败：{e}"))?,
                    )))?,
                    ArchiveKind::TarGz => read_tar(Box::new(BufReader::new(
                        flate2::read::GzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.GZ 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarBz2 => read_tar(Box::new(BufReader::new(
                        bzip2::read::BzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.BZ2 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarXz => read_tar(Box::new(BufReader::new(
                        xz2::read::XzDecoder::new(
                            File::open(&real).map_err(|e| format!("打开 TAR.XZ 失败：{e}"))?,
                        ),
                    )))?,
                    ArchiveKind::TarZst => {
                        let f = File::open(&real)
                            .map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                        let dec = zstd::stream::read::Decoder::new(f)
                            .map_err(|e| format!("打开 TAR.ZST 失败：{e}"))?;
                        read_tar(Box::new(BufReader::new(dec)))?
                    }
                    _ => unreachable!(),
                }
            }
            _ if kind.is_single_stream() => vec![EntryInfo {
                name: single_stream_output_name(&real),
                size: 0,
                is_dir: false,
                encrypted: false,
            }],
            _ => return Err("暂不支持列出该格式的条目".into()),
        };
        Ok((kind, entries))
    })();
    if let Some(tmp) = split_tmp {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn remove_any(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    if meta.is_dir() {
        fs::remove_dir_all(path).map_err(|e| format!("删除目录 {} 失败：{e}", path.display()))
    } else {
        fs::remove_file(path).map_err(|e| format!("删除文件 {} 失败：{e}", path.display()))
    }
}

fn copy_file_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    if dst.is_dir() {
        return Err(format!("目标位置已存在同名目录：{}", dst.display()));
    }
    if dst.exists() {
        fs::remove_file(dst).map_err(|e| format!("覆盖 {} 失败：{e}", dst.display()))?;
    }
    fs::copy(src, dst).map_err(|e| format!("复制 {} 失败：{e}", src.display()))?;
    Ok(())
}

fn copy_dir_merge(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败：{e}", dst.display()))?;
    let rd = fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败：{e}", src.display()))?;
    for item in rd {
        let item = item.map_err(|e| format!("读取目录项失败：{e}"))?;
        let from = item.path();
        let to = dst.join(item.file_name());
        let meta = fs::symlink_metadata(&from).map_err(|e| format!("读取 {} 失败：{e}", from.display()))?;
        if meta.is_dir() {
            copy_dir_merge(&from, &to)?;
        } else if meta.is_file() {
            copy_file_overwrite(&from, &to)?;
        }
    }
    Ok(())
}

fn collect_children(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut items = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| format!("读取目录 {} 失败：{e}", dir.display()))?;
    for item in rd {
        let item = item.map_err(|e| format!("读取目录项失败：{e}"))?;
        items.push(item.path());
    }
    items.sort();
    Ok(items)
}

fn repack_dir(
    src_dir: &Path,
    target_hint: &Path,
    format: ArchiveFormat,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<PathBuf, String> {
    let children = collect_children(src_dir)?;
    if children.is_empty() {
        return Err("编辑后归档为空，请至少保留或添加一个文件".into());
    }
    let parent = parent_dir(target_hint);
    fs::create_dir_all(&parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    let tmp_base = temp_path_in(&parent, "stararc-repack");
    let mut opts = CreateOptions::default();
    opts.password = password.filter(|p| !p.is_empty()).map(str::to_string);
    opts.repair_data = true;
    let result = container::create_archive_opts(
        &children,
        &tmp_base,
        format,
        Profile::Standard,
        &opts,
        ctx,
    )?;
    Ok(result.output)
}

/// 用临时文件安全替换目标文件（先备份原文件，失败可回滚）。
fn replace_file_with(src_temp: &Path, target: &Path) -> Result<(), String> {
    let parent = parent_dir(target);
    fs::create_dir_all(&parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    let next = temp_path_in(&parent, "stararc-next");
    fs::copy(src_temp, &next).map_err(|e| format!("写入新归档失败：{e}"))?;
    let backup = if target.exists() {
        let b = temp_path_in(&parent, "stararc-bak");
        fs::rename(target, &b).map_err(|e| format!("备份原文件失败：{e}"))?;
        Some(b)
    } else {
        None
    };
    match fs::rename(&next, target) {
        Ok(()) => {
            if let Some(b) = backup {
                let _ = fs::remove_file(b);
            }
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&next);
            if let Some(b) = backup {
                let _ = fs::rename(b, target);
            }
            Err(format!("替换归档失败：{e}"))
        }
    }
}

/// 编辑已有归档：向已有归档追加/更新文件、删除条目、重命名条目。
/// 支持 STAR / ZIP / 7Z / TAR / TAR.GZ / TAR.BZ2 / TAR.XZ / TAR.ZST，分卷归档需先合并。
pub fn edit_archive(
    path: &Path,
    opts: &EditOptions,
    ctx: &ProgressCtx,
) -> Result<EditSummary, String> {
    if is_split_part_path(path) {
        return Err("分卷归档不支持直接编辑，请先使用 merge 合并为单体归档".into());
    }
    let kind = formats::detect_kind(path)?;
    if !kind_editable(kind) {
        return Err(format!(
            "{} 暂不支持归档编辑（支持 STAR/ZIP/7Z/TAR 系列）",
            kind.label()
        ));
    }
    let format = kind_to_create_format(kind).ok_or_else(|| "不支持的归档格式".to_string())?;
    let password = opts.password.as_deref().filter(|p| !p.is_empty());
    let work_root = temp_path_in(&std::env::temp_dir(), "stararc-edit");
    fs::create_dir_all(&work_root).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let work_src = work_root.join("src");
    fs::create_dir_all(&work_src).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let result = (|| -> Result<EditSummary, String> {
        ctx.report(0.01, "读取归档内容");
        formats::extract_any_with_password(path, &work_src, password, ctx)?;
        let mut summary = EditSummary::default();

        for raw in &opts.delete {
            let name = normalize_entry_name(raw);
            let rel = safe_rel_path(&name)
                .ok_or_else(|| format!("非法的删除路径：{raw}"))?;
            let target = work_src.join(&rel);
            if !target.exists() {
                return Err(format!("要删除的条目不存在：{name}"));
            }
            remove_any(&target)?;
            summary.deleted += 1;
        }

        for (old_raw, new_raw) in &opts.rename {
            let old_name = normalize_entry_name(old_raw);
            let new_name = normalize_entry_name(new_raw);
            let old_rel = safe_rel_path(&old_name)
                .ok_or_else(|| format!("非法的重命名原路径：{old_raw}"))?;
            let new_rel = safe_rel_path(&new_name)
                .ok_or_else(|| format!("非法的重命名目标路径：{new_raw}"))?;
            if old_rel == new_rel {
                continue;
            }
            let from = work_src.join(&old_rel);
            if !from.exists() {
                return Err(format!("要重命名的条目不存在：{old_name}"));
            }
            let to = work_src.join(&new_rel);
            if to.exists() {
                remove_any(&to)?;
            }
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
            }
            fs::rename(&from, &to).map_err(|e| format!("重命名 {old_name} 失败：{e}"))?;
            summary.renamed += 1;
        }

        for add in &opts.add {
            let name = add
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("无法获取添加项名称：{}", add.display()))?;
            let meta = fs::symlink_metadata(add)
                .map_err(|e| format!("无法读取 {}：{e}", add.display()))?;
            let dst = work_src.join(name);
            if meta.is_dir() {
                copy_dir_merge(add, &dst)?;
                summary.added += 1;
            } else if meta.is_file() {
                copy_file_overwrite(add, &dst)?;
                summary.added += 1;
            } else {
                return Err(format!("仅支持添加普通文件或文件夹：{}", add.display()));
            }
        }

        let children = collect_children(&work_src)?;
        if children.is_empty() {
            return Err("编辑后归档为空，请至少保留或添加一个文件".into());
        }
        summary.total_entries = children.len();
        ctx.report(0.55, "重新打包归档");
        let produced = repack_dir(&work_src, path, format, password, ctx)?;
        let replace_res = replace_file_with(&produced, path);
        let _ = fs::remove_file(&produced);
        replace_res?;
        ctx.report(1.0, "编辑完成");
        Ok(summary)
    })();
    let _ = fs::remove_dir_all(&work_root);
    result
}

fn salvage_zip_local_headers(
    input: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
) -> Result<(usize, usize), String> {
    fs::create_dir_all(dest).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let mut file = File::open(input).map_err(|e| format!("打开 ZIP 失败：{e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("读取 ZIP 大小失败：{e}"))?
        .len();
    let mut pos = 0u64;
    let mut recovered = 0usize;
    let mut skipped = 0usize;
    let sig: u32 = 0x0403_4b50;
    while pos + 30 <= file_len {
        ctx.check_cancel()?;
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("定位 ZIP 失败：{e}"))?;
        let mut s = [0u8; 4];
        if file.read_exact(&mut s).is_err() {
            break;
        }
        if u32::from_le_bytes(s) != sig {
            pos += 1;
            continue;
        }
        let mut hdr = [0u8; 26];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let flags = u16::from_le_bytes([hdr[2], hdr[3]]);
        let method = u16::from_le_bytes([hdr[4], hdr[5]]);
        let crc_exp = u32::from_le_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]);
        let comp_size = u32::from_le_bytes([hdr[14], hdr[15], hdr[16], hdr[17]]) as u64;
        let uncomp_size = u32::from_le_bytes([hdr[18], hdr[19], hdr[20], hdr[21]]) as u64;
        let name_len = u16::from_le_bytes([hdr[22], hdr[23]]) as usize;
        let extra_len = u16::from_le_bytes([hdr[24], hdr[25]]) as usize;
        if name_len == 0 || name_len > 4096 {
            pos += 1;
            continue;
        }
        let mut name_buf = vec![0u8; name_len];
        if file.read_exact(&mut name_buf).is_err() {
            break;
        }
        let name = formats::decode_zip_name(&name_buf).replace('\\', "/");
        let data_start = pos + 30 + name_len as u64 + extra_len as u64;
        if data_start > file_len
            || comp_size > 1024 * 1024 * 1024
            || data_start.saturating_add(comp_size) > file_len
        {
            pos += 1;
            continue;
        }
        // 加密条目或带数据描述符的条目需要额外上下文，本地头扫描暂不恢复
        if flags & 0x1 != 0 || flags & 0x8 != 0 || !(method == 0 || method == 8) {
            skipped += 1;
            pos += 1;
            continue;
        }
        file.seek(SeekFrom::Start(data_start))
            .map_err(|e| format!("定位 ZIP 条目失败：{e}"))?;
        let mut comp = vec![0u8; comp_size as usize];
        if comp_size > 0 && file.read_exact(&mut comp).is_err() {
            skipped += 1;
            pos += 1;
            continue;
        }
        let data = if method == 0 {
            comp
        } else {
            let mut dec = flate2::read::DeflateDecoder::new(&comp[..]);
            let mut out = Vec::new();
            match dec.read_to_end(&mut out) {
                Ok(_) => out,
                Err(_) => {
                    skipped += 1;
                    pos += 1;
                    continue;
                }
            }
        };
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        let size_ok = uncomp_size == 0 || data.len() as u64 == uncomp_size;
        if crc.sum() != crc_exp || !size_ok {
            skipped += 1;
            pos += 1;
            continue;
        }
        let is_dir = name.ends_with('/');
        let trimmed = name.trim_end_matches('/');
        if trimmed.is_empty() {
            skipped += 1;
            pos += 1;
            continue;
        }
        let Some(rel) = safe_rel_path(trimmed) else {
            skipped += 1;
            pos += 1;
            continue;
        };
        let target = dest.join(&rel);
        if is_dir {
            fs::create_dir_all(&target).map_err(|e| format!("创建目录失败：{e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
            }
            fs::write(&target, &data).map_err(|e| format!("恢复文件 {} 失败：{e}", rel.display()))?;
        }
        recovered += 1;
        pos = data_start + comp_size;
    }
    Ok((recovered, skipped))
}

/// 修复归档：`.star` 用修复数据重建损坏块；`.zip` 尝试解出条目并重建归档
/// （中央目录损坏时扫描本地文件头抢救未加密、无数据描述符的条目）。
pub fn repair_archive(
    input: &Path,
    output: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<String, String> {
    let kind = formats::detect_kind(input)?;
    let password = password.filter(|p| !p.is_empty());
    match kind {
        ArchiveKind::Star => {
            let n = container::repair_star(input, output, password, ctx)?;
            Ok(format!("STAR 修复完成：重建 {n} 个损坏块，输出 {}", output.display()))
        }
        ArchiveKind::Zip => {
            let work_root = temp_path_in(&std::env::temp_dir(), "stararc-repzip");
            fs::create_dir_all(&work_root).map_err(|e| format!("创建临时目录失败：{e}"))?;
            let result = (|| -> Result<String, String> {
                let valid_dir = work_root.join("valid");
                let first_err = match formats::extract_any_with_password(input, &valid_dir, password, ctx) {
                    Ok(_) => {
                        ctx.report(0.55, "重新打包 ZIP");
                        let produced = repack_dir(&valid_dir, output, ArchiveFormat::Zip, password, ctx)?;
                        let res = replace_file_with(&produced, output);
                        let _ = fs::remove_file(&produced);
                        res?;
                        return Ok(format!("ZIP 修复完成：已读取全部条目并重建，输出 {}", output.display()));
                    }
                    Err(e) => {
                        if ctx.is_cancelled() {
                            return Err(CANCEL_MSG.to_string());
                        }
                        if e.contains("密码") {
                            return Err(e);
                        }
                        e
                    }
                };
                let salvage_dir = work_root.join("salvage");
                let (recovered, skipped) = salvage_zip_local_headers(input, &salvage_dir, ctx)?;
                if recovered == 0 {
                    return Err(format!(
                        "ZIP 修复失败：{first_err}；本地文件头扫描未恢复任何条目"
                    ));
                }
                ctx.report(0.55, "重新打包 ZIP");
                let produced = repack_dir(&salvage_dir, output, ArchiveFormat::Zip, None, ctx)?;
                let res = replace_file_with(&produced, output);
                let _ = fs::remove_file(&produced);
                res?;
                Ok(format!(
                    "ZIP 修复完成：扫描本地文件头恢复 {recovered} 个条目（跳过 {skipped} 个暂不支持恢复的条目），输出 {}",
                    output.display()
                ))
            })();
            let _ = fs::remove_dir_all(&work_root);
            result
        }
        other => Err(format!(
            "{} 暂不支持自动修复（当前支持 .star 与 .zip）",
            other.label()
        )),
    }
}

/// 归档校验结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
}

/// 校验归档完整性：把全部条目解出到临时目录（校验 CRC / 解压数据 / 密码），
/// 完成后自动清理临时目录，不改动原归档与用户目录。
pub fn verify_archive(
    path: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<VerifyReport, String> {
    ctx.report(0.0, "准备校验");
    let work_root = temp_path_in(&std::env::temp_dir(), "stararc-verify");
    fs::create_dir_all(&work_root).map_err(|e| format!("创建校验临时目录失败：{e}"))?;
    let dest = work_root.join("out");
    let result = (|| -> Result<VerifyReport, String> {
        let summary = formats::extract_any_with_password(path, &dest, password, ctx)?;
        Ok(VerifyReport {
            files: summary.files,
            dirs: summary.dirs,
            bytes: summary.bytes,
        })
    })();
    let _ = fs::remove_dir_all(&work_root);
    result
}

/// 合并分卷归档：`input` 可以是 `.part001` 或原始归档名。
pub fn merge_archive(input: &Path, output: &Path) -> Result<u64, String> {
    merge_archive_with_ctx(input, output, &ProgressCtx::silent())
}

pub fn merge_archive_with_ctx(
    input: &Path,
    output: &Path,
    ctx: &ProgressCtx,
) -> Result<u64, String> {
    let _ = extension_lower(input);
    merge_split_parts_ctx(input, output, ctx, 0.0, 1.0, "合并分卷")
}
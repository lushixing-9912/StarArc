use stararc::container::{
    create_archive_opts, list_star, ArchiveFormat, CreateOptions, Profile,
};
use stararc::formats::{
    detect_kind, describe_archive, extract_any_with_password, inspect_archive_with_password,
    ArchiveKind,
};
use stararc::ops::{
    edit_archive, list_entries, merge_archive, repair_archive, verify_archive, EditOptions,
};
use stararc::util::{
    default_extract_dir, format_bytes, split_part_base_name, unique_path, ProgressCtx,
};
use std::env;
use std::path::{Path, PathBuf};

fn usage() {
    println!(
        "stararc-cli <命令>\n\
         \n\
         create --output <输出文件> [--format <格式>] [--profile standard|extreme|store]\n\
                [--password <密码>] [--split <大小，如 10M/1G>] [--threads <线程数>]\n\
                [--memory <内存上限MB>] [--no-repair] <文件或文件夹...>\n\
            格式：star（默认）| zip | 7z | tar | tar.gz | tar.bz2 | tar.xz | tar.zst | gz | bz2 | xz | zst\n\
            未指定 --format 时按输出文件扩展名推断；gz/bz2/xz/zst 只支持单个普通文件。\n\
            加密仅支持 star / zip / 7z；--split 生成 <文件>.part001、.part002…\n\
         extract [--dest <目录>] [--password <密码>] <压缩包>\n\
         batch-extract [--dest <目录>] [--password <密码>] <压缩包...>\n\
         list [--password <密码>] <压缩包...>\n\
         info [--password <密码>] <压缩包>\n\
         edit <压缩包> [--password <密码>] [--add <文件或目录>]... [--delete <条目>]... [--rename <旧=新>]...\n\
         repair <压缩包> [--output <输出文件>] [--password <密码>]   （支持 star 与 zip）\n\
         merge <分卷或原归档名> [--output <输出文件>]               合并 .part001/.part002…\n\
         verify <压缩包> [--password <密码>]      解出到临时目录校验完整性（不修改归档）\n\
         formats                          列出可创建与可解压的格式\n\
         associate [--exe <程序路径>]     注册 .star 关联、右键菜单（当前用户）\n\
         version                          显示版本信息"
    );
}

fn parse_size(text: &str) -> Result<u64, String> {
    let s = text.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("大小不能为空".into());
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
        .map_err(|_| format!("无法识别的大小：{text}（示例：10M、512K、1G）"))?;
    if !(value.is_finite() && value > 0.0) {
        return Err("分卷大小必须大于 0".into());
    }
    let bytes = (value * mult as f64).round();
    if bytes < 1.0 || bytes > u64::MAX as f64 {
        return Err("分卷大小超出范围".into());
    }
    Ok(bytes as u64)
}

fn cmd_create(args: &[String]) -> Result<(), String> {
    let mut profile = Profile::Standard;
    let mut format: Option<ArchiveFormat> = None;
    let mut output: Option<PathBuf> = None;
    let mut inputs = Vec::new();
    let mut opts = CreateOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--profile 缺少参数".to_string())?;
                profile = Profile::from_cli(v).ok_or_else(|| format!("未知压缩档位：{v}"))?;
            }
            "--format" | "-f" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--format 缺少参数".to_string())?;
                format = Some(ArchiveFormat::from_cli(v).ok_or_else(|| {
                    format!(
                        "未知输出格式：{v}（可用：star、zip、7z、tar、tar.gz、tar.bz2、tar.xz、tar.zst、gz、bz2、xz、zst）"
                    )
                })?);
            }
            "--output" | "-o" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--output 缺少路径".to_string())?;
                output = Some(PathBuf::from(v));
            }
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                if v.is_empty() {
                    return Err("密码不能为空".into());
                }
                opts.password = Some(v.clone());
            }
            "--split" | "-s" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--split 缺少参数".to_string())?;
                opts.split_bytes = parse_size(v)?;
            }
            "--threads" | "-t" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--threads 缺少参数".to_string())?;
                opts.threads = v
                    .parse::<u32>()
                    .map_err(|_| "--threads 需要非负整数".to_string())?;
            }
            "--memory" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--memory 缺少参数".to_string())?;
                let mb = v
                    .parse::<u32>()
                    .map_err(|_| "--memory 需要正整数（单位 MB）".to_string())?;
                if mb == 0 {
                    return Err("--memory 必须大于 0".into());
                }
                opts.memory_limit_mb = Some(mb);
            }
            "--no-repair" => opts.repair_data = false,
            other => inputs.push(PathBuf::from(other)),
        }
        i += 1;
    }
    let output = output.ok_or_else(|| "create 需要 --output <输出文件>".to_string())?;
    if inputs.is_empty() {
        return Err("create 需要至少一个输入文件或文件夹".into());
    }
    let format = format
        .or_else(|| ArchiveFormat::from_output_path(&output))
        .unwrap_or(ArchiveFormat::Star);
    let result = create_archive_opts(
        &inputs,
        &output,
        format,
        profile,
        &opts,
        &ProgressCtx::silent(),
    )?;
    println!("已创建：{}", result.output.display());
    println!(
        "格式：{}  方式：{}  条目：{}  原始：{}  归档：{}  压缩比：{:.2}x",
        format.cli_key(),
        result.method,
        result.entry_count,
        format_bytes(result.original_size),
        format_bytes(result.archive_size),
        result.original_size as f64 / result.archive_size.max(1) as f64
    );
    if result.parts.len() > 1 {
        println!("分卷：{} 个", result.parts.len());
        for p in &result.parts {
            println!("  {}", p.display());
        }
    }
    Ok(())
}

fn cmd_extract(args: &[String]) -> Result<(), String> {
    let mut dest: Option<PathBuf> = None;
    let mut archive: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dest" | "-d" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--dest 缺少路径".to_string())?;
                dest = Some(PathBuf::from(v));
            }
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                password = Some(v.clone());
            }
            other => {
                if archive.is_some() {
                    return Err("extract 只能指定一个压缩包".into());
                }
                archive = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let archive = archive.ok_or_else(|| "extract 需要压缩包路径".to_string())?;
    let dest = dest.unwrap_or_else(|| unique_path(&default_extract_dir(&archive)));
    let summary = extract_any_with_password(
        &archive,
        &dest,
        password.as_deref(),
        &ProgressCtx::silent(),
    )?;
    println!(
        "已解压到：{}\n文件：{}  目录：{}  大小：{}",
        dest.display(),
        summary.files,
        summary.dirs,
        format_bytes(summary.bytes)
    );
    Ok(())
}

fn batch_subdir_name(archive: &Path) -> String {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
    let base = split_part_base_name(name).unwrap_or_else(|| name.to_string());
    let lower = base.to_ascii_lowercase();
    for suffix in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar", ".zip", ".star", ".7z",
        ".rar", ".tgz", ".tbz2", ".tbz", ".txz", ".tzst", ".gz", ".bz2", ".xz", ".zst",
    ] {
        if lower.ends_with(suffix) {
            let cut = base.len() - suffix.len();
            if cut > 0 {
                return base[..cut].to_string();
            }
        }
    }
    base
}

fn cmd_batch_extract(args: &[String]) -> Result<(), String> {
    let mut root: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut archives: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dest" | "-d" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--dest 缺少路径".to_string())?;
                root = Some(PathBuf::from(v));
            }
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                password = Some(v.clone());
            }
            other => archives.push(PathBuf::from(other)),
        }
        i += 1;
    }
    if archives.is_empty() {
        return Err("batch-extract 需要至少一个压缩包".into());
    }
    let root = root.unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let total = archives.len();
    let mut failed = Vec::new();
    for (idx, archive) in archives.iter().enumerate() {
        let target = unique_path(&root.join(batch_subdir_name(archive)));
        match extract_any_with_password(
            archive,
            &target,
            password.as_deref(),
            &ProgressCtx::silent(),
        ) {
            Ok(s) => println!(
                "[{}/{}] {} -> {}（{} 文件，{}）",
                idx + 1,
                total,
                archive.display(),
                target.display(),
                s.files,
                format_bytes(s.bytes)
            ),
            Err(e) => {
                println!("[{}/{}] 失败：{}：{e}", idx + 1, total, archive.display());
                failed.push(format!("{}：{e}", archive.display()));
            }
        }
    }
    if failed.is_empty() {
        println!("批量解压完成：{total}/{total} 成功");
        Ok(())
    } else {
        Err(format!(
            "批量解压共有 {} 个失败：{}",
            failed.len(),
            failed.join("；")
        ))
    }
}

fn cmd_list(args: &[String]) -> Result<(), String> {
    let mut password: Option<String> = None;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                password = Some(v.clone());
            }
            other => paths.push(PathBuf::from(other)),
        }
        i += 1;
    }
    if paths.is_empty() {
        return Err("list 需要压缩包路径".into());
    }
    for (idx, path) in paths.iter().enumerate() {
        if paths.len() > 1 {
            if idx > 0 {
                println!();
            }
            println!("== {} ==", path.display());
        }
        let (kind, entries) = list_entries(path, password.as_deref(), &ProgressCtx::silent())?;
        println!("格式：{}  条目：{}", kind.label(), entries.len());
        for e in &entries {
            let dir_mark = if e.is_dir { "  <目录>" } else { "" };
            let enc_mark = if e.encrypted { "  [加密]" } else { "" };
            if e.is_dir {
                println!("  {}/{}{}", e.name, dir_mark, enc_mark);
            } else {
                println!("  {:<12} {}{}{}", format_bytes(e.size), e.name, dir_mark, enc_mark);
            }
        }
    }
    Ok(())
}

fn cmd_edit(args: &[String]) -> Result<(), String> {
    let mut archive: Option<PathBuf> = None;
    let mut opts = EditOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                opts.password = Some(v.clone());
            }
            "--add" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--add 缺少路径".to_string())?;
                opts.add.push(PathBuf::from(v));
            }
            "--delete" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--delete 缺少条目名".to_string())?;
                opts.delete.push(v.clone());
            }
            "--rename" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--rename 缺少 旧=新".to_string())?;
                let (old, new) = v
                    .split_once('=')
                    .ok_or_else(|| "--rename 需要 旧=新 形式".to_string())?;
                if old.is_empty() || new.is_empty() {
                    return Err("--rename 的旧名和新名都不能为空".into());
                }
                opts.rename.push((old.to_string(), new.to_string()));
            }
            other => {
                if archive.is_some() {
                    return Err("edit 只能指定一个压缩包".into());
                }
                archive = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let archive = archive.ok_or_else(|| "edit 需要压缩包路径".to_string())?;
    if opts.add.is_empty() && opts.delete.is_empty() && opts.rename.is_empty() {
        return Err("edit 至少需要 --add / --delete / --rename 之一".into());
    }
    let summary = edit_archive(&archive, &opts, &ProgressCtx::silent())?;
    println!(
        "编辑完成：{}（新增/更新 {}，删除 {}，重命名 {}，顶层条目 {}）",
        archive.display(),
        summary.added,
        summary.deleted,
        summary.renamed,
        summary.total_entries
    );
    Ok(())
}

fn cmd_repair(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--output" | "-o" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--output 缺少路径".to_string())?;
                output = Some(PathBuf::from(v));
            }
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                password = Some(v.clone());
            }
            other => {
                if input.is_some() {
                    return Err("repair 只能指定一个压缩包".into());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let input = input.ok_or_else(|| "repair 需要压缩包路径".to_string())?;
    let output = output.unwrap_or_else(|| {
        let parent = input.parent().unwrap_or_else(|| Path::new("."));
        let stem = input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("archive");
        match input.extension().and_then(|e| e.to_str()) {
            Some(ext) => parent.join(format!("{stem}.repaired.{ext}")),
            None => parent.join(format!("{stem}.repaired")),
        }
    });
    let msg = repair_archive(&input, &output, password.as_deref(), &ProgressCtx::silent())?;
    println!("{msg}");
    Ok(())
}

fn cmd_merge(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--output" | "-o" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--output 缺少路径".to_string())?;
                output = Some(PathBuf::from(v));
            }
            other => {
                if input.is_some() {
                    return Err("merge 只能指定一个分卷输入".into());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let input = input.ok_or_else(|| "merge 需要分卷路径（如 xxx.part001）".to_string())?;
    let output = output.unwrap_or_else(|| {
        let parent = input.parent().unwrap_or_else(|| Path::new("."));
        let name = input.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
        let base = split_part_base_name(name).unwrap_or_else(|| name.to_string());
        parent.join(base)
    });
    let size = merge_archive(&input, &output)?;
    println!("分卷合并完成：{}（{}）", output.display(), format_bytes(size));
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let mut path: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--password" | "-p" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--password 缺少参数".to_string())?;
                password = Some(v.clone());
            }
            other => {
                if path.is_some() {
                    return Err("verify 只能指定一个压缩包".into());
                }
                path = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let path = path.ok_or_else(|| "verify 需要压缩包路径".to_string())?;
    let report = verify_archive(&path, password.as_deref(), &ProgressCtx::silent())?;
    println!(
        "校验通过：{} 个文件，{} 个目录，原始共 {}（{}）",
        report.files,
        report.dirs,
        format_bytes(report.bytes),
        path.display()
    );
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        return Ok(());
    }
    match args[0].as_str() {
        "create" => {
            cmd_create(&args[1..])?;
        }
        "extract" => {
            cmd_extract(&args[1..])?;
        }
        "batch-extract" => {
            cmd_batch_extract(&args[1..])?;
        }
        "list" => {
            cmd_list(&args[1..])?;
        }
        "edit" => {
            cmd_edit(&args[1..])?;
        }
        "repair" => {
            cmd_repair(&args[1..])?;
        }
        "merge" => {
            cmd_merge(&args[1..])?;
        }
        "verify" => {
            cmd_verify(&args[1..])?;
        }
        "formats" => {
            println!("可创建格式（create --format）：");
            for f in ArchiveFormat::ALL {
                println!("  {:<8} {}  扩展名 .{}", f.cli_key(), f.label(), f.extension());
            }
            println!("仅解压格式：rar、rar5（以及以上全部可创建格式）");
            println!("STAR 档位：standard（BCJ+LZMA2）| extreme（LZMA2 与 ZPAQ 5 试压取小）| store（仅打包）");
            println!("密码加密：star / zip / 7z；修复数据：star（默认开启）；分卷：所有格式");
        }
        "associate" => {
            let mut exe: Option<PathBuf> = None;
            let mut check = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--exe" => {
                        i += 1;
                        let v = args
                            .get(i)
                            .ok_or_else(|| "--exe 缺少程序路径".to_string())?;
                        exe = Some(PathBuf::from(v));
                    }
                    "--check" => check = true,
                    other => return Err(format!("未知参数：{other}")),
                }
                i += 1;
            }
            if check {
                let ok = stararc::assoc::star_association_is_current(exe.as_deref())?;
                if ok {
                    println!("文件关联与右键菜单已指向当前程序，无需写入或刷新");
                } else {
                    println!("文件关联与右键菜单需要重新注册");
                }
            } else {
                let exe_path = stararc::assoc::register_star_association(exe.as_deref())?;
                println!("已注册文件关联与右键菜单：{}", exe_path.display());
            }
        }
        "info" => {
            let mut path: Option<PathBuf> = None;
            let mut password: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--password" | "-p" => {
                        i += 1;
                        let v = args
                            .get(i)
                            .ok_or_else(|| "--password 缺少参数".to_string())?;
                        password = Some(v.clone());
                    }
                    other => {
                        if path.is_some() {
                            return Err("info 只能指定一个压缩包".into());
                        }
                        path = Some(PathBuf::from(other));
                    }
                }
                i += 1;
            }
            let path = path.ok_or_else(|| "info 需要压缩包路径".to_string())?;
            let kind = detect_kind(&path)?;
            let info = inspect_archive_with_password(&path, password.as_deref()).ok();
            println!("格式：{}", kind.label());
            println!("{}", describe_archive(&path, info.as_ref()));
            if kind == ArchiveKind::Star {
                let header = list_star(&path)?;
                println!(
                    "方式：{}  字典：{} MiB  原始大小：{}  压缩数据：{}  条目：{}",
                    header.method,
                    header.dict_mb,
                    format_bytes(header.original_size),
                    format_bytes(header.payload_size),
                    header.entries.len()
                );
                println!(
                    "加密：{}  修复数据：{}",
                    if header.encryption.is_some() { "是" } else { "否" },
                    match &header.recovery {
                        Some(r) => format!("是（{} 块，{}）", r.block_hashes.len(), format_bytes(r.parity_size)),
                        None => "否".to_string(),
                    }
                );
            }
        }
        "version" | "--version" | "-V" => {
            println!("简压（StarArc）{}", env!("CARGO_PKG_VERSION"));
            println!("简洁、可靠的本地压缩工具 · Rust / egui · MIT");
            println!("源码：https://github.com/lushixing-9912/StarArc");
        }
        "-h" | "--help" | "help" => usage(),
        other => return Err(format!("未知命令：{other}")),
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("错误：{e}");
        std::process::exit(1);
    }
}
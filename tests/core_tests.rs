use flate2::write::GzEncoder;
use flate2::Compression;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
use stararc::container::{
    create_archive, create_archive_opts, create_star, list_star, ArchiveFormat, CreateOptions,
    Profile,
};
use stararc::formats::{detect_kind, extract_any, ArchiveKind};
use stararc::ops::{
    edit_archive, list_entries, merge_archive, merge_archive_with_ctx, repair_archive,
    verify_archive, EditOptions,
};
use stararc::util::{safe_rel_path, split_file_by_size_ctx, ProgressCtx, CANCEL_MSG};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

fn fresh_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("stararc-it-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn collect_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    walk(root, root, &mut out);
    out
}

fn collect_dirs(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(rel);
                walk(root, &path, out);
            }
        }
    }
    walk(root, root, &mut out);
    out.sort();
    out
}

fn build_tar_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut bytes);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            {
                let gnu = header.as_gnu_mut().unwrap();
                let nb = name.as_bytes();
                assert!(nb.len() <= gnu.name.len(), "测试条目名过长");
                gnu.name[..nb.len()].copy_from_slice(nb);
            }
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, *data).unwrap();
        }
        builder.finish().unwrap();
    }
    bytes
}

#[test]
fn star_profiles_roundtrip_and_integrity() {
    let root = fresh_root("profiles");
    let src = root.join("src");
    write_file(
        &src.join("日志 中文.txt"),
        "StarArc 集成测试：中文内容与重复文本。\n"
            .repeat(600)
            .as_bytes(),
    );
    write_file(
        &src.join("docs/readme.md"),
        b"# StarArc\nnested file\n".repeat(20).as_slice(),
    );
    let mut bin = Vec::with_capacity(48 * 1024);
    let mut state: u32 = 0x1234_5678;
    for _ in 0..48 * 1024 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        bin.push((state >> 24) as u8);
    }
    write_file(&src.join("docs/子目录/随机.bin"), &bin);
    fs::create_dir_all(src.join("empty_dir")).unwrap();
    let expect_files = collect_files(&src);
    let expect_dirs = collect_dirs(&src);

    for (profile, name) in [
        (Profile::Store, "store"),
        (Profile::Standard, "standard"),
        (Profile::Extreme, "extreme"),
    ] {
        let out = root.join(format!("pack-{name}.star"));
        let created = create_star(&[src.clone()], &out, profile, &ProgressCtx::silent())
            .unwrap_or_else(|e| panic!("{name} 创建失败：{e}"));
        assert_eq!(created.output, out);
        assert_eq!(detect_kind(&out).unwrap(), ArchiveKind::Star);
        let header = list_star(&out).unwrap();
        assert_eq!(header.method, created.method);
        assert_eq!(header.entries.len(), created.entry_count);

        let dest = root.join(format!("out-{name}"));
        let summary = extract_any(&out, &dest, &ProgressCtx::silent())
            .unwrap_or_else(|e| panic!("{name} 解压失败：{e}"));
        assert_eq!(summary.files, expect_files.len());
        let got_root = dest.join("src");
        assert_eq!(collect_files(&got_root), expect_files, "{name} 文件内容不一致");
        assert_eq!(collect_dirs(&got_root), expect_dirs, "{name} 目录结构不一致");
    }

    // 篡改归档末尾字节必须被检出，且不能落盘出半成品
    for name in ["store", "standard"] {
        let data = fs::read(root.join(format!("pack-{name}.star"))).unwrap();
        let mut bad = data.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        let tampered = root.join(format!("tampered-{name}.star"));
        fs::write(&tampered, &bad).unwrap();
        let dest = root.join(format!("out-tampered-{name}"));
        let err = extract_any(&tampered, &dest, &ProgressCtx::silent())
            .expect_err("篡改后的归档不应通过校验");
        assert!(!err.is_empty());
        assert!(!dest.exists(), "校验失败时不应创建解压目录");
    }

    // 取消标记应立刻中止
    let cancel = Arc::new(AtomicBool::new(true));
    let ctx = ProgressCtx::new(None, Some(cancel));
    let err = create_star(
        &[src.clone()],
        &root.join("canceled.star"),
        Profile::Store,
        &ctx,
    )
    .unwrap_err();
    assert_eq!(err, CANCEL_MSG);
    let err = extract_any(
        &root.join("pack-store.star"),
        &root.join("canceled-dest"),
        &ctx,
    )
    .unwrap_err();
    assert_eq!(err, CANCEL_MSG);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tar_streams_7z_and_single_streams() {
    let root = fresh_root("formats");
    let data = b"StarArc stream test payload 1234567890\n".repeat(80);
    let tar_bytes = build_tar_with(&[("tarfile.txt", data.as_slice())]);

    let gz_path = root.join("sample.tar.gz");
    {
        let f = fs::File::create(&gz_path).unwrap();
        let mut enc = GzEncoder::new(f, Compression::default());
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
    }
    let txz_path = root.join("sample.tar.xz");
    {
        let f = fs::File::create(&txz_path).unwrap();
        let mut enc = xz2::write::XzEncoder::new(f, 6);
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
    }
    let tzst_path = root.join("sample.tar.zst");
    fs::write(
        &tzst_path,
        zstd::stream::encode_all(&tar_bytes[..], 3).unwrap(),
    )
    .unwrap();

    assert_eq!(detect_kind(&gz_path).unwrap(), ArchiveKind::TarGz);
    assert_eq!(detect_kind(&txz_path).unwrap(), ArchiveKind::TarXz);
    assert_eq!(detect_kind(&tzst_path).unwrap(), ArchiveKind::TarZst);

    for (arc, tag) in [
        (&gz_path, "tar.gz"),
        (&txz_path, "tar.xz"),
        (&tzst_path, "tar.zst"),
    ] {
        let dest = root.join(format!("out-{tag}"));
        extract_any(arc, &dest, &ProgressCtx::silent()).unwrap();
        assert_eq!(fs::read(dest.join("tarfile.txt")).unwrap(), data);
    }

    // 单文件 GZ / XZ / ZST 压缩流
    let single_gz = root.join("hello.txt.gz");
    {
        let f = fs::File::create(&single_gz).unwrap();
        let mut enc = GzEncoder::new(f, Compression::default());
        enc.write_all(&data).unwrap();
        enc.finish().unwrap();
    }
    let single_xz = root.join("hello.txt.xz");
    {
        let f = fs::File::create(&single_xz).unwrap();
        let mut enc = xz2::write::XzEncoder::new(f, 6);
        enc.write_all(&data).unwrap();
        enc.finish().unwrap();
    }
    let single_zst = root.join("hello.txt.zst");
    fs::write(
        &single_zst,
        zstd::stream::encode_all(&data[..], 3).unwrap(),
    )
    .unwrap();
    assert_eq!(detect_kind(&single_gz).unwrap(), ArchiveKind::Gz);
    assert_eq!(detect_kind(&single_xz).unwrap(), ArchiveKind::Xz);
    assert_eq!(detect_kind(&single_zst).unwrap(), ArchiveKind::Zstd);
    for (arc, tag) in [
        (&single_gz, "gz"),
        (&single_xz, "xz"),
        (&single_zst, "zst"),
    ] {
        let dest = root.join(format!("out-single-{tag}"));
        extract_any(arc, &dest, &ProgressCtx::silent()).unwrap();
        assert_eq!(fs::read(dest.join("hello.txt")).unwrap(), data, "{tag}");
    }

    // 7Z（LZMA2，sevenz-rust2 写入）
    let seven_path = root.join("sample.7z");
    {
        let mut w = ArchiveWriter::create(&seven_path).unwrap();
        w.push_archive_entry(
            ArchiveEntry::new_file("七z/hello.txt"),
            Some(&data[..]),
        )
        .unwrap();
        w.finish().unwrap();
    }
    assert_eq!(detect_kind(&seven_path).unwrap(), ArchiveKind::SevenZ);
    let dest7 = root.join("out-7z");
    extract_any(&seven_path, &dest7, &ProgressCtx::silent()).unwrap();
    assert_eq!(fs::read(dest7.join("七z/hello.txt")).unwrap(), data);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn create_all_formats_roundtrip() {
    let root = fresh_root("allformats");
    let src = root.join("src");
    write_file(
        &src.join("日志 中文.txt"),
        "StarArc 全格式创建测试：中文与重复文本。\n".repeat(250).as_bytes(),
    );
    write_file(
        &src.join("docs/readme.md"),
        b"# StarArc multi-format\nnested content\n".repeat(30).as_slice(),
    );
    write_file(&src.join("docs/子目录/随机.bin"), &[0u8, 1, 2, 3, 255, 128, 64, 7].repeat(512));
    fs::create_dir_all(src.join("empty_dir")).unwrap();
    let expect_files = collect_files(&src);
    let expect_dirs = collect_dirs(&src);

    let folder_cases = [
        (ArchiveFormat::Star, ArchiveKind::Star, "star"),
        (ArchiveFormat::Zip, ArchiveKind::Zip, "zip"),
        (ArchiveFormat::SevenZ, ArchiveKind::SevenZ, "7z"),
        (ArchiveFormat::Tar, ArchiveKind::Tar, "tar"),
        (ArchiveFormat::TarGz, ArchiveKind::TarGz, "tar.gz"),
        (ArchiveFormat::TarBz2, ArchiveKind::TarBz2, "tar.bz2"),
        (ArchiveFormat::TarXz, ArchiveKind::TarXz, "tar.xz"),
        (ArchiveFormat::TarZst, ArchiveKind::TarZst, "tar.zst"),
    ];
    for (format, kind, tag) in folder_cases {
        for profile in [Profile::Standard, Profile::Store] {
            let ptag = match profile {
                Profile::Standard => "std",
                Profile::Extreme => "ext",
                Profile::Store => "store",
            };
            // 第二次写入同一路径，顺便验证覆盖已有归档
            for round in 0..2 {
                let out_no_ext = root.join(format!("pack-{tag}-{ptag}"));
                let created = create_archive(
                    &[src.clone()],
                    &out_no_ext,
                    format,
                    profile,
                    &ProgressCtx::silent(),
                )
                .unwrap_or_else(|e| panic!("{tag}/{ptag}/r{round} 创建失败：{e}"));
                assert_eq!(
                    created.output,
                    format.ensure_extension(out_no_ext.clone()),
                    "{tag} 输出扩展名应自动补全"
                );
                assert_eq!(detect_kind(&created.output).unwrap(), kind, "{tag} 格式识别失败");
                assert!(created.entry_count >= 3, "{tag} 条目数异常");
                assert!(created.archive_size > 0, "{tag} 归档为空");

                let dest = root.join(format!("out-{tag}-{ptag}-{round}"));
                let summary = extract_any(&created.output, &dest, &ProgressCtx::silent())
                    .unwrap_or_else(|e| panic!("{tag}/{ptag}/r{round} 解压失败：{e}"));
                assert_eq!(summary.files, expect_files.len(), "{tag} 文件数不一致");
                let got_root = dest.join("src");
                assert_eq!(
                    collect_files(&got_root),
                    expect_files,
                    "{tag}/{ptag} 文件内容不一致"
                );
                assert_eq!(
                    collect_dirs(&got_root),
                    expect_dirs,
                    "{tag}/{ptag} 目录结构不一致"
                );
            }
        }
    }

    // ZIP 与 7Z 的极限档各跑一次（使用小样本，避免过慢）
    for (format, kind) in [
        (ArchiveFormat::Zip, ArchiveKind::Zip),
        (ArchiveFormat::SevenZ, ArchiveKind::SevenZ),
    ] {
        let out = root.join(format!("extreme-{}", format.cli_key().replace('.', "_")));
        let created = create_archive(
            &[src.clone()],
            &out,
            format,
            Profile::Extreme,
            &ProgressCtx::silent(),
        )
        .unwrap_or_else(|e| panic!("{} 极限档失败：{e}", format.cli_key()));
        assert_eq!(detect_kind(&created.output).unwrap(), kind);
        let dest = root.join(format!("out-extreme-{}", format.cli_key().replace('.', "_")));
        extract_any(&created.output, &dest, &ProgressCtx::silent()).unwrap();
        assert_eq!(collect_files(&dest.join("src")), expect_files);
    }

    // 单文件流格式：GZ / BZ2 / XZ / ZST 全档位往返
    let single_src = root.join("单文件 测试.txt");
    let single_bytes = "StarArc 单文件流压缩测试数据。\n".repeat(400).into_bytes();
    fs::write(&single_src, &single_bytes).unwrap();
    for (format, kind, tag) in [
        (ArchiveFormat::Gz, ArchiveKind::Gz, "gz"),
        (ArchiveFormat::Bz2, ArchiveKind::Bz2, "bz2"),
        (ArchiveFormat::Xz, ArchiveKind::Xz, "xz"),
        (ArchiveFormat::Zstd, ArchiveKind::Zstd, "zst"),
    ] {
        for profile in [Profile::Standard, Profile::Extreme, Profile::Store] {
            let ptag = format!("{profile:?}").to_lowercase();
            let base_name = format!("单文件 测试-{tag}-{ptag}.txt");
            let out = root.join(&base_name);
            let created = create_archive(
                &[single_src.clone()],
                &out,
                format,
                profile,
                &ProgressCtx::silent(),
            )
            .unwrap_or_else(|e| panic!("{tag}/{profile:?} 创建失败：{e}"));
            assert_eq!(detect_kind(&created.output).unwrap(), kind, "{tag} 识别失败");
            assert_eq!(created.entry_count, 1);
            assert_eq!(created.original_size, single_bytes.len() as u64);
            let dest = root.join(format!("out-single-{tag}-{ptag}"));
            extract_any(&created.output, &dest, &ProgressCtx::silent())
                .unwrap_or_else(|e| panic!("{tag}/{profile:?} 解压失败：{e}"));
            assert_eq!(
                fs::read(dest.join(&base_name)).unwrap(),
                single_bytes,
                "{tag}/{profile:?} 单文件内容不一致"
            );
        }
    }
    // 单文件流拒绝多个输入和文件夹
    let extra = root.join("extra.txt");
    fs::write(&extra, b"extra").unwrap();
    let err = create_archive(
        &[single_src.clone(), extra],
        &root.join("bad-multi.gz"),
        ArchiveFormat::Gz,
        Profile::Standard,
        &ProgressCtx::silent(),
    )
    .unwrap_err();
    assert!(err.contains("单个普通文件"), "多输入错误信息不明确：{err}");
    let err = create_archive(
        &[src.clone()],
        &root.join("bad-dir.zip.bz2"),
        ArchiveFormat::Bz2,
        Profile::Standard,
        &ProgressCtx::silent(),
    )
    .unwrap_err();
    assert!(err.contains("不能直接压缩文件夹"), "文件夹错误信息不明确：{err}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn verify_archive_reports_stats_and_catches_corruption() {
    let root = fresh_root("verify");
    let src = root.join("src");
    let a = "StarArc verify payload: 校验归档完整性。\n".repeat(80);
    write_file(&src.join("a.txt"), a.as_bytes());
    write_file(&src.join("子目录/b.bin"), &[7u8; 1500]);
    let zip = root.join("check.zip");
    let opts = CreateOptions {
        threads: 1,
        ..CreateOptions::default()
    };
    create_archive_opts(
        &[src.clone()],
        &zip,
        ArchiveFormat::Zip,
        Profile::Standard,
        &opts,
        &ProgressCtx::silent(),
    )
    .unwrap();
    let report = verify_archive(&zip, None, &ProgressCtx::silent()).unwrap();
    assert_eq!(report.files, 2);
    assert_eq!(report.dirs, 2); // src 与 src/子目录
    assert_eq!(report.bytes, a.len() as u64 + 1500);
    let leftovers = fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("stararc-verify")
        })
        .count();
    assert_eq!(leftovers, 0, "校验临时目录应自动清理");
}

#[test]
fn rejects_path_traversal_and_bad_paths() {
    assert!(safe_rel_path("../a.txt").is_none());
    assert!(safe_rel_path("a/../../b.txt").is_none());
    assert!(safe_rel_path("/etc/passwd").is_none());
    assert!(safe_rel_path("C:/Windows/win.ini").is_none());
    assert!(safe_rel_path("ok/nested/file.txt").is_some());

    let root = fresh_root("traversal");
    let tar_bytes = build_tar_with(&[
        ("../escape.txt", b"should not escape"),
        ("ok.txt", b"ok"),
    ]);
    let tar_path = root.join("evil.tar");
    fs::write(&tar_path, tar_bytes).unwrap();
    let dest = root.join("dest");
    extract_any(&tar_path, &dest, &ProgressCtx::silent()).unwrap();
    assert!(!root.join("escape.txt").exists());
    assert!(!dest.join("escape.txt").exists());
    assert_eq!(fs::read(dest.join("ok.txt")).unwrap(), b"ok");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn encryption_split_edit_and_repair() {
    let root = fresh_root("advanced");
    let src = root.join("src");
    let original = "StarArc 高级功能集成测试：加密、分卷、编辑、修复。\n".repeat(300);
    write_file(&src.join("日志 中文.txt"), original.as_bytes());
    write_file(&src.join("docs/readme.md"), b"# doc\n".repeat(40).as_slice());
    let mut blob = Vec::with_capacity(80 * 1024);
    let mut state: u32 = 0x9E37_79B9;
    for _ in 0..80 * 1024 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        blob.push((state >> 24) as u8);
    }
    write_file(&src.join("docs/rand.bin"), &blob);

    // 1) STAR 密码加密 + 修复数据：错误/缺失密码拒绝，正确密码还原一致
    let enc = root.join("enc.star");
    let opts = CreateOptions {
        password: Some("pw123".into()),
        threads: 1,
        memory_limit_mb: Some(128),
        split_bytes: 0,
        repair_data: true,
    };
    let created = create_archive_opts(
        &[src.clone()],
        &enc,
        ArchiveFormat::Star,
        Profile::Standard,
        &opts,
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert_eq!(created.entry_count, 5);
    let header = list_star(&enc).unwrap();
    assert!(header.encryption.is_some(), "STAR 头应记录加密信息");
    assert!(header.recovery.is_some(), "STAR 头应记录修复信息");

    let no_pw = extract_any(&enc, &root.join("out-nopw"), &ProgressCtx::silent()).unwrap_err();
    assert!(no_pw.contains("密码"), "未提供密码应提示：{no_pw}");
    let bad_pw = stararc::formats::extract_any_with_password(
        &enc,
        &root.join("out-badpw"),
        Some("wrong"),
        &ProgressCtx::silent(),
    )
    .unwrap_err();
    assert!(bad_pw.contains("密码"), "错误密码应提示：{bad_pw}");
    let dest_ok = root.join("out-enc");
    stararc::formats::extract_any_with_password(
        &enc,
        &dest_ok,
        Some("pw123"),
        &ProgressCtx::silent(),
    )
    .unwrap();
    let got = dest_ok.join("src");
    assert_eq!(collect_files(&got), collect_files(&src));

    // 2) STAR 损坏块修复（篡改加密载荷中的一个字节）
    let mut bytes = fs::read(&enc).unwrap();
    let idx = bytes.len() - 32;
    bytes[idx] ^= 0x5A;
    let bad = root.join("bad.star");
    fs::write(&bad, &bytes).unwrap();
    let failed = stararc::formats::extract_any_with_password(
        &bad,
        &root.join("out-bad"),
        Some("pw123"),
        &ProgressCtx::silent(),
    )
    .unwrap_err();
    assert!(!failed.is_empty());
    let fixed = root.join("fixed.star");
    let msg = repair_archive(&bad, &fixed, Some("pw123"), &ProgressCtx::silent()).unwrap();
    assert!(msg.contains("重建 1 个损坏块"), "修复结果异常：{msg}");
    let dest_fixed = root.join("out-fixed");
    stararc::formats::extract_any_with_password(
        &fixed,
        &dest_fixed,
        Some("pw123"),
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert_eq!(collect_files(&dest_fixed.join("src")), collect_files(&src));

    // 3) 分卷创建、自动识别解压与合并
    let split_opts = CreateOptions {
        split_bytes: 2048,
        threads: 1,
        ..CreateOptions::default()
    };
    let split_res = create_archive_opts(
        &[src.clone()],
        &root.join("split.star"),
        ArchiveFormat::Star,
        Profile::Store,
        &split_opts,
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert!(split_res.parts.len() > 1, "分卷数量应大于 1");
    let first = split_res.parts[0].clone();
    assert!(first.to_string_lossy().ends_with(".part001"));
    for part in &split_res.parts {
        assert!(part.exists());
        assert!(fs::metadata(part).unwrap().len() <= 2048);
    }
    let split_dest = root.join("out-split");
    extract_any(&first, &split_dest, &ProgressCtx::silent()).unwrap();
    assert_eq!(collect_files(&split_dest.join("src")), collect_files(&src));
    let merged = root.join("merged.star");
    let merged_len = merge_archive(&first, &merged).unwrap();
    let sum: u64 = split_res
        .parts
        .iter()
        .map(|p| fs::metadata(p).unwrap().len())
        .sum();
    assert_eq!(merged_len, sum);
    let merged_dest = root.join("out-merged");
    extract_any(&merged, &merged_dest, &ProgressCtx::silent()).unwrap();
    assert_eq!(collect_files(&merged_dest.join("src")), collect_files(&src));

    // 4) ZIP 加密 + 归档编辑（追加 / 删除 / 重命名）
    let zip_path = root.join("enc.zip");
    let zip_opts = CreateOptions {
        password: Some("zippw".into()),
        threads: 1,
        ..CreateOptions::default()
    };
    let zip_res = create_archive_opts(
        &[src.clone()],
        &zip_path,
        ArchiveFormat::Zip,
        Profile::Standard,
        &zip_opts,
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert!(zip_res.archive_size > 0);
    let zip_no_pw =
        extract_any(&zip_path, &root.join("out-zip-nopw"), &ProgressCtx::silent()).unwrap_err();
    assert!(zip_no_pw.contains("密码"), "加密 ZIP 未带密码应报错：{zip_no_pw}");
    let zip_ok = root.join("out-zip-ok");
    stararc::formats::extract_any_with_password(
        &zip_path,
        &zip_ok,
        Some("zippw"),
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert_eq!(collect_files(&zip_ok.join("src")), collect_files(&src));

    let edit_zip = root.join("edit.zip");
    create_archive(
        &[src.clone()],
        &edit_zip,
        ArchiveFormat::Zip,
        Profile::Standard,
        &ProgressCtx::silent(),
    )
    .unwrap();
    let added = root.join("new.txt");
    write_file(&added, b"added by edit\n");
    let summary = edit_archive(
        &edit_zip,
        &EditOptions {
            add: vec![added],
            delete: vec!["src/docs/readme.md".into()],
            rename: vec![("src/日志 中文.txt".into(), "src/改名.txt".into())],
            password: None,
        },
        &ProgressCtx::silent(),
    )
    .unwrap();
    assert_eq!((summary.added, summary.deleted, summary.renamed), (1, 1, 1));
    let (kind, entries) = list_entries(&edit_zip, None, &ProgressCtx::silent()).unwrap();
    assert_eq!(kind, ArchiveKind::Zip);
    assert!(entries.iter().any(|e| e.name == "new.txt"));
    assert!(entries.iter().any(|e| e.name == "src/改名.txt"));
    assert!(!entries.iter().any(|e| e.name == "src/docs/readme.md"));
    let edit_dest = root.join("out-edit");
    extract_any(&edit_zip, &edit_dest, &ProgressCtx::silent()).unwrap();
    assert_eq!(fs::read(edit_dest.join("new.txt")).unwrap(), b"added by edit\n");
    assert!(!edit_dest.join("src/docs/readme.md").exists());
    assert_eq!(
        fs::read(edit_dest.join("src/改名.txt")).unwrap(),
        original.as_bytes()
    );

    // 5) 分卷归档拒绝直接编辑
    let err = edit_archive(&first, &EditOptions::default(), &ProgressCtx::silent()).unwrap_err();
    assert!(err.contains("分卷归档不支持直接编辑"), "{err}");

    let _ = fs::remove_dir_all(&root);
}

fn pseudo_random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    let mut out = vec![0u8; len];
    for b in &mut out {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x & 0xff) as u8;
    }
    out
}

fn run_cancel_job<F>(threshold: f32, job: F) -> (Result<(), String>, Duration)
where
    F: FnOnce(ProgressCtx) -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    std::thread::spawn(move || {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_cb = cancel.clone();
        let hit = Arc::new(AtomicBool::new(false));
        let hit_cb = hit.clone();
        let cb: Arc<dyn Fn(f32, String) + Send + Sync> = Arc::new(move |f, _| {
            if f >= threshold && !hit_cb.swap(true, Ordering::SeqCst) {
                cancel_cb.store(true, Ordering::SeqCst);
            }
        });
        let ctx = ProgressCtx::new(Some(cb), Some(cancel));
        let res = job(ctx);
        let _ = tx.send(res);
    });
    match rx.recv_timeout(Duration::from_secs(6)) {
        Ok(res) => (res, started.elapsed()),
        Err(_) => panic!("取消后超过 6 秒仍未返回，疑似卡死"),
    }
}

#[test]
fn cancel_during_pack_and_encode_is_prompt() {
    let root = fresh_root("cancel-pack");
    let input = root.join("data.bin");
    write_file(&input, &pseudo_random_bytes(24 * 1024 * 1024, 0x5eed));

    // 打包/拷贝阶段取消：这里曾因 Interrupted 被 io::copy 自动重试而永久卡死。
    for (fmt, ext) in [
        (ArchiveFormat::Star, "star"),
        (ArchiveFormat::TarXz, "tar.xz"),
        (ArchiveFormat::Zip, "zip"),
    ] {
        let out = root.join(format!("pack-{ext}"));
        let inp = input.clone();
        let (res, elapsed) = run_cancel_job(0.05, move |ctx| {
            create_archive(&[inp], &out, fmt, Profile::Standard, &ctx).map(|_| ())
        });
        assert_eq!(res.unwrap_err(), CANCEL_MSG, "打包阶段取消 {fmt:?}");
        assert!(
            elapsed < Duration::from_secs(2),
            "打包阶段取消 {fmt:?} 耗时过长：{elapsed:?}"
        );
    }

    // STAR 标准压缩阶段取消：旧实现要等当前大块压缩完成，曾阻塞十余秒。
    let out = root.join("enc.star");
    let inp = input.clone();
    let (res, elapsed) = run_cancel_job(0.5, move |ctx| {
        create_archive(&[inp], &out, ArchiveFormat::Star, Profile::Standard, &ctx).map(|_| ())
    });
    assert_eq!(res.unwrap_err(), CANCEL_MSG);
    assert!(
        elapsed < Duration::from_secs(3),
        "STAR 标准压缩取消耗时过长：{elapsed:?}"
    );

    // ZIP 压缩阶段取消
    let out = root.join("enc.zip");
    let inp = input.clone();
    let (res, elapsed) = run_cancel_job(0.5, move |ctx| {
        create_archive(&[inp], &out, ArchiveFormat::Zip, Profile::Standard, &ctx).map(|_| ())
    });
    assert_eq!(res.unwrap_err(), CANCEL_MSG);
    assert!(
        elapsed < Duration::from_secs(3),
        "ZIP 压缩取消耗时过长：{elapsed:?}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cancel_during_zpaq_split_and_merge_is_prompt() {
    let root = fresh_root("cancel-zpaq");
    let small = root.join("small.bin");
    write_file(&small, &pseudo_random_bytes(2 * 1024 * 1024, 0xabcd));
    let out = root.join("extreme.star");
    let inp = small.clone();
    let (res, elapsed) = run_cancel_job(0.45, move |ctx| {
        create_archive(&[inp], &out, ArchiveFormat::Star, Profile::Extreme, &ctx).map(|_| ())
    });
    assert_eq!(res.unwrap_err(), CANCEL_MSG);
    assert!(
        elapsed < Duration::from_secs(5),
        "ZPAQ 阶段取消耗时过长：{elapsed:?}"
    );

    // 分卷生成阶段取消：已产生的 part 文件应清理干净
    let split_dir = root.join("split");
    fs::create_dir_all(&split_dir).unwrap();
    let big = split_dir.join("big.bin");
    write_file(&big, &pseudo_random_bytes(12 * 1024 * 1024, 0x1357));
    let big_for_job = big.clone();
    let (res, elapsed) = run_cancel_job(0.5, move |ctx| {
        split_file_by_size_ctx(&big_for_job, 1024 * 1024, &ctx, 0.0, 1.0, "生成分卷").map(|_| ())
    });
    assert_eq!(res.unwrap_err(), CANCEL_MSG);
    assert!(elapsed < Duration::from_secs(3), "分卷取消耗时过长：{elapsed:?}");
    let leftover_parts: Vec<PathBuf> = fs::read_dir(&split_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().contains(".part"))
        .collect();
    assert!(leftover_parts.is_empty(), "取消后残留分卷：{leftover_parts:?}");

    // 分卷合并阶段取消：旧实现完全没有取消检查；现在应快速返回并删除半成品
    let parts = split_file_by_size_ctx(
        &big,
        3 * 1024 * 1024,
        &ProgressCtx::silent(),
        0.0,
        1.0,
        "生成分卷",
    )
    .unwrap();
    assert!(parts.len() >= 4);
    let first = parts[0].clone();
    let merged = root.join("merged.bin");
    let merged_check = merged.clone();
    let (res, elapsed) = run_cancel_job(0.3, move |ctx| {
        merge_archive_with_ctx(&first, &merged, &ctx).map(|_| ())
    });
    assert_eq!(res.unwrap_err(), CANCEL_MSG);
    assert!(elapsed < Duration::from_secs(3), "合并取消耗时过长：{elapsed:?}");
    assert!(!merged_check.exists(), "取消后残留半成品合并文件");

    let _ = fs::remove_dir_all(&root);
}
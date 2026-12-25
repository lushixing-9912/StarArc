use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_stararc-cli"))
}

fn run_ok(args: &[&str]) -> String {
    let out = bin()
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("无法启动 CLI：{e}"));
    assert!(
        out.status.success(),
        "命令失败 {:?}\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_fail(args: &[&str]) -> String {
    let out = bin().args(args).output().unwrap();
    assert!(!out.status.success(), "命令本应失败：{args:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn fresh_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("stararc-cli-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn cli_version_help_and_formats() {
    let version = run_ok(&["version"]);
    assert!(version.contains("简压（StarArc）"), "{version}");
    assert!(version.contains(env!("CARGO_PKG_VERSION")), "{version}");
    assert!(version.contains("github.com/lushixing-9912/StarArc"), "{version}");
    assert!(run_ok(&["--version"]).contains(env!("CARGO_PKG_VERSION")));
    let help = run_ok(&["--help"]);
    assert!(help.contains("version"), "{help}");
    assert!(help.contains("create --output"), "{help}");
    assert!(help.contains("verify"), "{help}");
    let formats = run_ok(&["formats"]);
    assert!(formats.contains("star"), "{formats}");
    assert!(formats.contains("rar"), "{formats}");
    assert!(formats.to_lowercase().contains("zpaq"), "{formats}");
}

#[test]
fn cli_roundtrip_list_info_edit_repair_and_split() {
    let root = fresh_root("roundtrip");
    let src = root.join("资料");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("日志 中文.txt"), "StarArc CLI 测试内容。\n".repeat(40)).unwrap();
    fs::write(src.join("sub/readme.md"), b"nested cli test\n".repeat(20)).unwrap();

    // 创建、查看、列表、信息
    let zip = root.join("pack.zip");
    let created = run_ok(&[
        "create", "--profile", "store", "--output", s(&zip), s(&src),
    ]);
    assert!(created.contains("已创建"), "{created}");
    assert!(zip.exists());
    let listed = run_ok(&["list", s(&zip)]);
    assert!(listed.contains("日志 中文.txt"), "{listed}");
    assert!(listed.contains("sub/readme.md"), "{listed}");
    let info = run_ok(&["info", s(&zip)]);
    assert!(info.contains("格式："), "{info}");
    assert!(info.contains("ZIP"), "{info}");
    // verify：正常归档通过，篡改内容后的副本应失败
    let verified = run_ok(&["verify", s(&zip)]);
    assert!(verified.contains("校验通过"), "{verified}");
    assert!(verified.contains("个文件"), "{verified}");
    let mut bad_bytes = fs::read(&zip).unwrap();
    let needle = "StarArc CLI 测试内容".as_bytes();
    let pos = bad_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("store ZIP 应包含原始内容");
    bad_bytes[pos] ^= 0xFF;
    let bad_zip = root.join("bad.zip");
    fs::write(&bad_zip, &bad_bytes).unwrap();
    let bad_msg = run_fail(&["verify", s(&bad_zip)]);
    assert!(!bad_msg.trim().is_empty(), "损坏归档应返回错误");

    // 解压并比对
    let out = root.join("out");
    let extracted = run_ok(&["extract", "--dest", s(&out), s(&zip)]);
    assert!(extracted.contains("已解压到"), "{extracted}");
    let base = out.join("资料");
    assert_eq!(
        fs::read(base.join("日志 中文.txt")).unwrap(),
        "StarArc CLI 测试内容。\n".repeat(40).as_bytes()
    );

    // 编辑：重命名 + 删除
    let edited = run_ok(&[
        "edit",
        s(&zip),
        "--rename",
        "资料/sub/readme.md=资料/sub/说明.md",
        "--delete",
        "资料/日志 中文.txt",
    ]);
    assert!(edited.contains("重命名"), "{edited}");
    let listed2 = run_ok(&["list", s(&zip)]);
    assert!(listed2.contains("资料/sub/说明.md"), "{listed2}");
    assert!(!listed2.contains("日志 中文.txt"), "{listed2}");

    // 加密 ZIP：无密码拒绝、有密码可解压
    let enc_zip = root.join("enc.zip");
    run_ok(&[
        "create",
        "--profile",
        "store",
        "--password",
        "cli-pw",
        "--output",
        s(&enc_zip),
        s(&src),
    ]);
    let err = run_fail(&["extract", "--dest", s(&root.join("out-nopw")), s(&enc_zip)]);
    assert!(err.contains("密码") || err.contains("password"), "{err}");
    assert!(run_fail(&["verify", s(&enc_zip)]).contains("密码"));
    let enc_ok = run_ok(&["verify", "--password", "cli-pw", s(&enc_zip)]);
    assert!(enc_ok.contains("校验通过"), "{enc_ok}");
    run_ok(&[
        "extract",
        "--password",
        "cli-pw",
        "--dest",
        s(&root.join("out-enc")),
        s(&enc_zip),
    ]);
    assert_eq!(
        fs::read(root.join("out-enc/资料/sub/readme.md")).unwrap(),
        b"nested cli test\n".repeat(20)
    );

    // STAR 分卷创建、合并与修复
    let split = root.join("split.star");
    let split_out = run_ok(&[
        "create",
        "--profile",
        "store",
        "--split",
        "2K",
        "--output",
        s(&split),
        s(&src),
    ]);
    assert!(split_out.contains("分卷"), "{split_out}");
    let part1 = root.join("split.star.part001");
    assert!(part1.exists(), "未生成分卷 part001");
    let merged = root.join("merged.star");
    let merged_out = run_ok(&["merge", s(&part1), "--output", s(&merged)]);
    assert!(merged_out.contains("分卷合并完成"), "{merged_out}");
    let out_merged = root.join("out-merged");
    run_ok(&["extract", "--dest", s(&out_merged), s(&merged)]);
    assert_eq!(
        fs::read(out_merged.join("资料/日志 中文.txt")).unwrap(),
        "StarArc CLI 测试内容。\n".repeat(40).as_bytes()
    );
    let repaired = root.join("repaired.star");
    let repair_out = run_ok(&["repair", s(&merged), "--output", s(&repaired)]);
    assert!(repair_out.contains("修复"), "{repair_out}");
    assert!(repaired.exists());
    assert!(run_ok(&["info", s(&repaired)]).contains("修复数据：是"));

    // 批量解压
    let batch_dest = root.join("batch");
    let batch = run_ok(&[
        "batch-extract",
        "--dest",
        s(&batch_dest),
        s(&zip),
        s(&merged),
    ]);
    assert!(batch.contains("完成") || batch.contains("已解压"), "{batch}");

    let _ = fs::remove_dir_all(&root);
}
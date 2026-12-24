use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn find_windres() -> String {
    if let Ok(v) = env::var("WINDRES") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    let local = PathBuf::from(r"C:\Users\10290\AppData\Local\fftools\winlibs\mingw64\bin\windres.exe");
    if local.exists() {
        return local.display().to_string();
    }
    "windres".to_string()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon = manifest.join("assets").join("icon.ico");
    if !icon.exists() {
        panic!("图标文件不存在：{}（请先运行 tools/make_icon.ps1）", icon.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc = out.join("stararc_icon.rc");
    let obj = out.join("stararc_icon.o");
    let icon_rc_path = icon.display().to_string().replace('\\', "/");
    fs::write(&rc, format!("1 ICON \"{icon_rc_path}\"\n")).expect("写入图标资源脚本失败");

    let windres = find_windres();
    let status = Command::new(&windres)
        .arg("-i")
        .arg(&rc)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj)
        .status()
        .unwrap_or_else(|e| panic!("无法运行 windres（{windres}）：{e}"));
    if !status.success() {
        panic!("windres 编译图标资源失败：{status}");
    }
    println!("cargo:rustc-link-arg-bin=StarArc={}", obj.display());
}
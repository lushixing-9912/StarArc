use std::path::{Path, PathBuf};

/// `.star` 关联使用的 ProgID，写入当前用户注册表（HKCU），无需管理员权限。
pub const PROG_ID: &str = "JianYa.StarArchive";

#[allow(dead_code)]
const EXTRACT_EXTS: [&str; 13] = [
    ".star", ".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz",
    ".zst", ".tzst",
];

#[cfg(windows)]
mod winreg {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    type Hkey = *mut c_void;
    type Lstatus = i32;

    const HKEY_CURRENT_USER: Hkey = 0x8000_0001usize as Hkey;
    const KEY_READ: u32 = 0x20019;
    const KEY_WRITE: u32 = 0x20006;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegCreateKeyExW(
            hkey: Hkey,
            subkey: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut Hkey,
            disposition: *mut u32,
        ) -> Lstatus;
        fn RegOpenKeyExW(
            hkey: Hkey,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut Hkey,
        ) -> Lstatus;
        fn RegSetValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: u32,
            ty: u32,
            data: *const u8,
            cb: u32,
        ) -> Lstatus;
        fn RegQueryValueExW(
            hkey: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            cb: *mut u32,
        ) -> Lstatus;
        fn RegCloseKey(hkey: Hkey) -> Lstatus;
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn get_string(subkey: &str, value_name: Option<&str>) -> Option<String> {
        let sub = wide(subkey);
        let mut hkey: Hkey = ptr::null_mut();
        let err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if err != 0 || hkey.is_null() {
            return None;
        }
        let name = value_name.map(wide);
        let name_ptr = name
            .as_ref()
            .map_or(ptr::null(), |v| v.as_ptr());
        let mut ty = 0u32;
        let mut cb = 0u32;
        let err = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                ptr::null_mut(),
                &mut ty,
                ptr::null_mut(),
                &mut cb,
            )
        };
        if err != 0 || ty != REG_SZ {
            unsafe {
                RegCloseKey(hkey);
            }
            return None;
        }
        if cb == 0 {
            unsafe {
                RegCloseKey(hkey);
            }
            return Some(String::new());
        }
        let mut buf = vec![0u8; cb as usize + 2];
        let mut read_cb = buf.len() as u32;
        let err = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut read_cb,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if err != 0 || ty != REG_SZ {
            return None;
        }
        let mut units = Vec::with_capacity(read_cb as usize / 2);
        for chunk in buf[..read_cb as usize].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        while units.last() == Some(&0) {
            units.pop();
        }
        Some(String::from_utf16_lossy(&units))
    }

    pub fn set_string(subkey: &str, value_name: Option<&str>, value: &str) -> Result<(), String> {
        let sub = wide(subkey);
        let mut hkey: Hkey = ptr::null_mut();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                ptr::null_mut(),
                0,
                KEY_WRITE,
                ptr::null(),
                &mut hkey,
                ptr::null_mut(),
            )
        };
        if err != 0 || hkey.is_null() {
            return Err(format!(
                "写入注册表失败（HKCU\\{subkey}）：错误码 {err}"
            ));
        }
        let name = value_name.map(wide);
        let name_ptr = name
            .as_ref()
            .map_or(ptr::null(), |v| v.as_ptr());
        let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = (data.len() * std::mem::size_of::<u16>()) as u32;
        let err = unsafe {
            RegSetValueExW(
                hkey,
                name_ptr,
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                bytes,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if err != 0 {
            return Err(format!(
                "写入注册表失败（HKCU\\{subkey}）：错误码 {err}"
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
fn notify_shell() {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(
            event: i32,
            flags: u32,
            item1: *const std::ffi::c_void,
            item2: *const std::ffi::c_void,
        );
    }
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

#[cfg(windows)]
fn resolve_exe(exe: Option<&Path>) -> Result<(String, PathBuf), String> {
    use std::fs;
    let raw = match exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))?,
    };
    let raw = fs::canonicalize(&raw).unwrap_or(raw);
    if !raw.is_file() {
        return Err(format!("程序文件不存在：{}", raw.display()));
    }
    let exe_text = raw.to_string_lossy();
    let exe_text = exe_text
        .strip_prefix(r"\\?\")
        .unwrap_or(&exe_text)
        .to_string();
    Ok((exe_text.clone(), PathBuf::from(exe_text)))
}

#[cfg(windows)]
fn association_entries(exe_text: &str) -> Vec<(String, Option<&'static str>, String)> {
    let classes = r"Software\Classes";
    let icon = format!("\"{exe_text}\",0");
    let mut entries = vec![
        (
            format!(r"{classes}\.star"),
            None,
            PROG_ID.to_string(),
        ),
        (
            format!(r"{classes}\{PROG_ID}"),
            None,
            "简压 STAR 归档".to_string(),
        ),
        (
            format!(r"{classes}\{PROG_ID}\DefaultIcon"),
            None,
            icon.clone(),
        ),
        (
            format!(r"{classes}\{PROG_ID}\shell\open"),
            None,
            "open".to_string(),
        ),
        (
            format!(r"{classes}\{PROG_ID}\shell\open\command"),
            None,
            format!("\"{exe_text}\" \"%1\""),
        ),
    ];

    // 右键菜单：常见归档“用简压解压”
    let extract_cmd = format!("\"{exe_text}\" --extract \"%1\"");
    for ext in EXTRACT_EXTS {
        let root = format!(r"{classes}\SystemFileAssociations\{ext}\shell\JianYaExtract");
        entries.push((root.clone(), None, "用简压解压".to_string()));
        entries.push((root.clone(), Some("Icon"), icon.clone()));
        entries.push((format!(r"{root}\command"), None, extract_cmd.clone()));
    }

    // 右键菜单：文件/文件夹/文件夹空白处“压缩到 .star”
    let compress_cmd = format!("\"{exe_text}\" --compress \"%1\"");
    for shell_root in [
        format!(r"{classes}\*\shell\JianYaCompress"),
        format!(r"{classes}\Directory\shell\JianYaCompress"),
    ] {
        entries.push((shell_root.clone(), None, "压缩到 .star（简压）".to_string()));
        entries.push((shell_root.clone(), Some("Icon"), icon.clone()));
        entries.push((format!(r"{shell_root}\command"), None, compress_cmd.clone()));
    }

    let bg_shell = format!(r"{classes}\Directory\Background\shell\JianYaCompress");
    entries.push((
        bg_shell.clone(),
        None,
        "压缩当前文件夹到 .star（简压）".to_string(),
    ));
    entries.push((bg_shell.clone(), Some("Icon"), icon));
    entries.push((
        format!(r"{bg_shell}\command"),
        None,
        format!("\"{exe_text}\" --compress \"%V\""),
    ));

    entries
}

#[cfg(windows)]
fn association_is_current(exe_text: &str) -> bool {
    association_entries(exe_text).into_iter().all(|(key, name, expected)| {
        winreg::get_string(&key, name).as_deref() == Some(expected.as_str())
    })
}

#[cfg(windows)]
fn write_associations(exe_text: &str) -> Result<(), String> {
    for (key, name, value) in association_entries(exe_text) {
        winreg::set_string(&key, name, &value)?;
    }
    Ok(())
}

/// 将 `.star` 扩展名、默认图标、右键菜单和打开命令关联到指定程序（默认当前程序），并刷新外壳。
/// 写入 HKCU\Software\Classes，便携运行即可生效，不需要管理员权限；手动 `associate` 使用本函数。
pub fn register_star_association(exe: Option<&Path>) -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("文件关联仅支持 Windows".to_string())
    }
    #[cfg(windows)]
    {
        let (exe_text, path) = resolve_exe(exe)?;
        write_associations(&exe_text)?;
        notify_shell();
        Ok(path)
    }
}

/// 只读核对当前程序是否已完整注册（不写注册表、不刷新外壳）。
pub fn star_association_is_current(exe: Option<&Path>) -> Result<bool, String> {
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("文件关联仅支持 Windows".to_string())
    }
    #[cfg(windows)]
    {
        let (exe_text, _) = resolve_exe(exe)?;
        Ok(association_is_current(&exe_text))
    }
}

/// 启动时静默维护关联：逐项核对注册表，当前程序路径已完整注册时直接跳过，不写注册表也不刷新外壳；
/// 仅首次运行或程序移动路径后执行一次注册与外壳刷新。
pub fn ensure_star_association(exe: Option<&Path>) -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("文件关联仅支持 Windows".to_string())
    }
    #[cfg(windows)]
    {
        let (exe_text, path) = resolve_exe(exe)?;
        if association_is_current(&exe_text) {
            return Ok(path);
        }
        write_associations(&exe_text)?;
        notify_shell();
        Ok(path)
    }
}
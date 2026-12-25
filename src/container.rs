use crate::formats::unpack_tar_file;
use crate::util::{
    copy_stream, format_bytes, parent_dir, remove_quiet, safe_rel_path, sanitize_file_stem,
    temp_path_in, unix_now, ExtractSummary, ProgressCtx, CANCEL_MSG,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;
use xz2::read::XzDecoder;
use xz2::stream::{Action, Check, Filters, LzmaOptions, MtStreamBuilder, Status, Stream};

pub const MAGIC: &[u8; 8] = b"STARARC1";
pub const FORMAT_NAME: &str = "stararc";
pub const FORMAT_VERSION: u32 = 2;
pub const DEFAULT_DICT_MB: u32 = 128;
pub const RECOVERY_BLOCK_SIZE: u32 = 64 * 1024;
pub const RECOVERY_GROUP_BLOCKS: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Standard,
    Extreme,
    Store,
}

impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Profile::Standard => "标准",
            Profile::Extreme => "极限",
            Profile::Store => "仅存储",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Profile::Standard => "x86 BCJ + LZMA2 最高档，速度快，日常推荐",
            Profile::Extreme => "ZPAQ 5 与标准档试压取更小，文本更省空间，耗时较长",
            Profile::Store => "只打包不压缩，适合已经压缩过的文件",
        }
    }

    pub fn cli_key(self) -> &'static str {
        match self {
            Profile::Standard => "standard",
            Profile::Extreme => "extreme",
            Profile::Store => "store",
        }
    }

    pub fn from_cli(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "standard" | "std" => Some(Profile::Standard),
            "extreme" | "max" => Some(Profile::Extreme),
            "store" => Some(Profile::Store),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Star,
    Zip,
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

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 12] = [
        ArchiveFormat::Star,
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZ,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarBz2,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZst,
        ArchiveFormat::Gz,
        ArchiveFormat::Bz2,
        ArchiveFormat::Xz,
        ArchiveFormat::Zstd,
    ];

    pub fn cli_key(self) -> &'static str {
        match self {
            ArchiveFormat::Star => "star",
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::SevenZ => "7z",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarBz2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZst => "tar.zst",
            ArchiveFormat::Gz => "gz",
            ArchiveFormat::Bz2 => "bz2",
            ArchiveFormat::Xz => "xz",
            ArchiveFormat::Zstd => "zst",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ArchiveFormat::Star => "STAR 归档 (.star)",
            ArchiveFormat::Zip => "ZIP 归档 (.zip)",
            ArchiveFormat::SevenZ => "7Z 归档 (.7z)",
            ArchiveFormat::Tar => "TAR 归档 (.tar)",
            ArchiveFormat::TarGz => "TAR.GZ 归档 (.tar.gz)",
            ArchiveFormat::TarBz2 => "TAR.BZ2 归档 (.tar.bz2)",
            ArchiveFormat::TarXz => "TAR.XZ 归档 (.tar.xz)",
            ArchiveFormat::TarZst => "TAR.ZST 归档 (.tar.zst)",
            ArchiveFormat::Gz => "GZ 单文件压缩 (.gz)",
            ArchiveFormat::Bz2 => "BZ2 单文件压缩 (.bz2)",
            ArchiveFormat::Xz => "XZ 单文件压缩 (.xz)",
            ArchiveFormat::Zstd => "ZSTD 单文件压缩 (.zst)",
        }
    }

    /// 极简界面下拉框使用的短标签。
    pub fn short_label(self) -> &'static str {
        match self {
            ArchiveFormat::Star => "STAR (.star)",
            ArchiveFormat::Zip => "ZIP (.zip)",
            ArchiveFormat::SevenZ => "7Z (.7z)",
            ArchiveFormat::Tar => "TAR (.tar)",
            ArchiveFormat::TarGz => "TAR.GZ (.tar.gz)",
            ArchiveFormat::TarBz2 => "TAR.BZ2 (.tar.bz2)",
            ArchiveFormat::TarXz => "TAR.XZ (.tar.xz)",
            ArchiveFormat::TarZst => "TAR.ZST (.tar.zst)",
            ArchiveFormat::Gz => "GZ (.gz)",
            ArchiveFormat::Bz2 => "BZ2 (.bz2)",
            ArchiveFormat::Xz => "XZ (.xz)",
            ArchiveFormat::Zstd => "ZSTD (.zst)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Star => "star",
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::SevenZ => "7z",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarBz2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZst => "tar.zst",
            ArchiveFormat::Gz => "gz",
            ArchiveFormat::Bz2 => "bz2",
            ArchiveFormat::Xz => "xz",
            ArchiveFormat::Zstd => "zst",
        }
    }

    pub fn from_cli(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "star" | "stararc" => Some(ArchiveFormat::Star),
            "zip" => Some(ArchiveFormat::Zip),
            "7z" | "7zip" => Some(ArchiveFormat::SevenZ),
            "tar" => Some(ArchiveFormat::Tar),
            "tar.gz" | "tgz" => Some(ArchiveFormat::TarGz),
            "tar.bz2" | "tbz2" | "tbz" => Some(ArchiveFormat::TarBz2),
            "tar.xz" | "txz" => Some(ArchiveFormat::TarXz),
            "tar.zst" | "tzst" => Some(ArchiveFormat::TarZst),
            "gz" | "gzip" => Some(ArchiveFormat::Gz),
            "bz2" | "bzip2" => Some(ArchiveFormat::Bz2),
            "xz" => Some(ArchiveFormat::Xz),
            "zst" | "zstd" => Some(ArchiveFormat::Zstd),
            _ => None,
        }
    }

    /// 按输出文件名后缀推断格式，用于命令行未显式指定 --format 时。
    pub fn from_output_path(path: &Path) -> Option<Self> {
        let lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let checks: [(&[&str], ArchiveFormat); 12] = [
            (&[".tar.gz"], ArchiveFormat::TarGz),
            (&[".tar.bz2"], ArchiveFormat::TarBz2),
            (&[".tar.xz"], ArchiveFormat::TarXz),
            (&[".tar.zst"], ArchiveFormat::TarZst),
            (&[".tgz"], ArchiveFormat::TarGz),
            (&[".tbz2", ".tbz"], ArchiveFormat::TarBz2),
            (&[".txz"], ArchiveFormat::TarXz),
            (&[".tzst"], ArchiveFormat::TarZst),
            (&[".star"], ArchiveFormat::Star),
            (&[".zip"], ArchiveFormat::Zip),
            (&[".7z"], ArchiveFormat::SevenZ),
            (&[".tar"], ArchiveFormat::Tar),
        ];
        for (suffixes, fmt) in checks {
            if suffixes.iter().any(|s| lower.ends_with(s)) {
                return Some(fmt);
            }
        }
        for (suffix, fmt) in [
            (".gz", ArchiveFormat::Gz),
            (".bz2", ArchiveFormat::Bz2),
            (".xz", ArchiveFormat::Xz),
            (".zst", ArchiveFormat::Zstd),
        ] {
            if lower.ends_with(suffix) {
                return Some(fmt);
            }
        }
        None
    }

    pub fn is_single_stream(self) -> bool {
        matches!(
            self,
            ArchiveFormat::Gz | ArchiveFormat::Bz2 | ArchiveFormat::Xz | ArchiveFormat::Zstd
        )
    }

    pub fn supports_directories(self) -> bool {
        !self.is_single_stream()
    }

    pub fn ensure_extension(self, path: PathBuf) -> PathBuf {
        let suffix = format!(".{}", self.extension());
        let lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if lower.ends_with(&suffix) {
            path
        } else {
            let mut os = path.into_os_string();
            os.push(suffix);
            PathBuf::from(os)
        }
    }

    pub fn profile_hint(self, profile: Profile) -> &'static str {
        match self {
            ArchiveFormat::Star => profile.description(),
            ArchiveFormat::Zip => match profile {
                Profile::Standard => "ZIP Deflate 标准压缩，Windows 资源管理器可直接解压",
                Profile::Extreme => "ZIP Deflate 最高压缩级别，耗时更长",
                Profile::Store => "ZIP 仅打包不压缩，速度最快",
            },
            ArchiveFormat::SevenZ => match profile {
                Profile::Standard => "7Z LZMA2 标准压缩，高压缩率",
                Profile::Extreme => "7Z LZMA2 9 级压缩，耗时更长",
                Profile::Store => "7Z 仅打包不压缩，速度最快",
            },
            ArchiveFormat::Tar => "TAR 只打包不压缩，保留目录结构与权限",
            ArchiveFormat::TarGz => match profile {
                Profile::Standard => "TAR.GZ 标准压缩，通用兼容",
                Profile::Extreme => "TAR.GZ 最高压缩级别，耗时更长",
                Profile::Store => "GZIP 最低压缩等级，速度最快",
            },
            ArchiveFormat::TarBz2 => match profile {
                Profile::Standard => "TAR.BZ2 标准压缩，文本压缩率较好",
                Profile::Extreme => "TAR.BZ2 最高压缩级别，耗时较长",
                Profile::Store => "BZIP2 最低压缩等级，速度最快",
            },
            ArchiveFormat::TarXz => match profile {
                Profile::Standard => "TAR.XZ 标准压缩，高压缩率",
                Profile::Extreme => "TAR.XZ 最高压缩级别，耗时较长",
                Profile::Store => "XZ 最低压缩等级，速度最快",
            },
            ArchiveFormat::TarZst => match profile {
                Profile::Standard => "TAR.ZST 标准压缩，速度快",
                Profile::Extreme => "TAR.ZST 最高压缩级别，耗时较长",
                Profile::Store => "ZSTD 最低压缩等级，速度最快",
            },
            ArchiveFormat::Gz => match profile {
                Profile::Standard => "GZ 单文件压缩，标准等级；仅支持单个普通文件",
                Profile::Extreme => "GZ 单文件最高压缩级别；仅支持单个普通文件",
                Profile::Store => "GZIP 最低压缩等级；仅支持单个普通文件",
            },
            ArchiveFormat::Bz2 => match profile {
                Profile::Standard => "BZ2 单文件压缩，标准等级；仅支持单个普通文件",
                Profile::Extreme => "BZ2 单文件最高压缩级别；仅支持单个普通文件",
                Profile::Store => "BZIP2 最低压缩等级；仅支持单个普通文件",
            },
            ArchiveFormat::Xz => match profile {
                Profile::Standard => "XZ 单文件压缩，标准等级；仅支持单个普通文件",
                Profile::Extreme => "XZ 单文件最高压缩级别；仅支持单个普通文件",
                Profile::Store => "XZ 最低压缩等级；仅支持单个普通文件",
            },
            ArchiveFormat::Zstd => match profile {
                Profile::Standard => "ZSTD 单文件压缩，标准等级；仅支持单个普通文件",
                Profile::Extreme => "ZSTD 单文件最高压缩级别（19 级），较慢；仅支持单个普通文件",
                Profile::Store => "ZSTD 最低压缩等级；仅支持单个普通文件",
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StarEntry {
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    pub mode: u32,
    pub is_dir: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StarHeader {
    pub format: String,
    pub version: u32,
    pub method: String,
    pub dict_mb: u32,
    pub original_size: u64,
    pub payload_size: u64,
    pub sha256: String,
    pub created_unix: u64,
    pub entries: Vec<StarEntry>,
    #[serde(default)]
    pub encryption: Option<StarEncryption>,
    #[serde(default)]
    pub recovery: Option<StarRecovery>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StarEncryption {
    pub scheme: String,
    pub salt: String,
    pub nonce: String,
    pub mac: String,
    pub iterations: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StarRecovery {
    pub block_size: u32,
    pub group_blocks: u32,
    pub parity_size: u64,
    pub block_hashes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CreateOptions {
    pub password: Option<String>,
    pub threads: u32,
    pub memory_limit_mb: Option<u32>,
    pub split_bytes: u64,
    pub repair_data: bool,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            password: None,
            threads: 0,
            memory_limit_mb: None,
            split_bytes: 0,
            repair_data: true,
        }
    }
}

impl CreateOptions {
    pub fn password_ref(&self) -> Option<&str> {
        self.password.as_deref().filter(|p| !p.is_empty())
    }

    pub fn effective_threads(&self) -> u32 {
        if self.threads > 0 {
            return self.threads.clamp(1, 32);
        }
        std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1)
            .clamp(1, 8)
    }
}

#[derive(Clone, Debug)]
pub struct CreateResult {
    pub output: PathBuf,
    pub parts: Vec<PathBuf>,
    pub method: String,
    pub original_size: u64,
    pub archive_size: u64,
    pub entry_count: usize,
}

struct CollectedEntry {
    logical: String,
    source: Option<PathBuf>,
    size: u64,
    mtime: u64,
    mode: u32,
    is_dir: bool,
}

struct ProgressRead<R> {
    inner: R,
    ctx: ProgressCtx,
    done: u64,
    total: u64,
    start: f32,
    end: f32,
    stage: &'static str,
}

impl<R: Read> Read for ProgressRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ctx.is_cancelled() {
            // 不能用 Interrupted：tar/zip 等标准库 io::copy 会自动重试 Interrupted，导致取消时死循环。
            return Err(io::Error::new(io::ErrorKind::Other, CANCEL_MSG));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.done = self.done.saturating_add(n as u64);
            if self.total > 0 {
                let f = (self.done as f32 / self.total as f32).clamp(0.0, 1.0);
                self.ctx
                    .report(self.start + (self.end - self.start) * f, self.stage);
            }
        }
        Ok(n)
    }
}

struct CountingWriter<W: Write> {
    inner: W,
    ctx: ProgressCtx,
    done: u64,
    total: u64,
    start: f32,
    end: f32,
    stage: &'static str,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.ctx.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Other, CANCEL_MSG));
        }
        let n = self.inner.write(buf)?;
        if n > 0 {
            self.done = self.done.saturating_add(n as u64);
            if self.total > 0 {
                let f = (self.done as f32 / self.total as f32).clamp(0.0, 1.0);
                self.ctx
                    .report(self.start + (self.end - self.start) * f, self.stage);
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    getrandom::fill(buf).map_err(|e| format!("生成随机数失败：{e}"))
}

fn sha256_array(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn derive_star_keys(password: &str, salt: &[u8], iterations: u32) -> ([u8; 32], [u8; 32]) {
    let derive = |label: &[u8]| -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(label);
        h.update(password.as_bytes());
        h.update(salt);
        let mut out = [0u8; 32];
        let d = h.finalize();
        out.copy_from_slice(&d);
        for _ in 1..iterations.max(1) {
            out = sha256_array(&out);
        }
        out
    };
    (
        derive(b"jianya-star-enc-v1"),
        derive(b"jianya-star-mac-v1"),
    )
}

fn keystream_block(key: &[u8; 32], nonce: &[u8; 16], counter: u64) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(key);
    h.update(nonce);
    h.update(counter.to_be_bytes());
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

struct Keystream {
    key: [u8; 32],
    nonce: [u8; 16],
    counter: u64,
    buf: [u8; 32],
    pos: usize,
}

impl Keystream {
    fn new(key: [u8; 32], nonce: [u8; 16]) -> Self {
        Self {
            key,
            nonce,
            counter: 0,
            buf: [0u8; 32],
            pos: 32,
        }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            if self.pos >= 32 {
                self.buf = keystream_block(&self.key, &self.nonce, self.counter);
                self.counter = self.counter.wrapping_add(1);
                self.pos = 0;
            }
            *b ^= self.buf[self.pos];
            self.pos += 1;
        }
    }
}

struct DecryptReader<R: Read> {
    inner: R,
    ks: Keystream,
    left: u64,
}

impl<R: Read> DecryptReader<R> {
    fn new(inner: R, key: [u8; 32], nonce: [u8; 16], total: u64) -> Self {
        Self {
            inner,
            ks: Keystream::new(key, nonce),
            left: total,
        }
    }
}

impl<R: Read> Read for DecryptReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.left) as usize;
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "加密数据不完整",
            ));
        }
        self.ks.apply(&mut buf[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}

fn encrypt_payload_file(
    src: &Path,
    dst: &Path,
    password: &str,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<StarEncryption, String> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 16];
    random_bytes(&mut salt)?;
    random_bytes(&mut nonce)?;
    let iterations = 120_000u32;
    let (key_enc, key_mac) = derive_star_keys(password, &salt, iterations);
    let total = fs::metadata(src)
        .map_err(|e| format!("读取待加密数据大小失败：{e}"))?
        .len()
        .max(1);
    let mut reader = BufReader::new(File::open(src).map_err(|e| format!("打开待加密数据失败：{e}"))?);
    let mut writer =
        BufWriter::new(File::create(dst).map_err(|e| format!("创建加密数据失败：{e}"))?);
    let mut ks = Keystream::new(key_enc, nonce);
    let mut mac = Sha256::new();
    mac.update(key_mac);
    mac.update(nonce);
    let mut buf = vec![0u8; 128 * 1024];
    let mut done = 0u64;
    loop {
        ctx.check_cancel()?;
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取待加密数据失败：{e}"))?;
        if n == 0 {
            break;
        }
        ks.apply(&mut buf[..n]);
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("写入加密数据失败：{e}"))?;
        mac.update(&buf[..n]);
        done += n as u64;
        let f = (done as f32 / total as f32).clamp(0.0, 1.0);
        ctx.report(start + (end - start) * f, "加密数据");
    }
    writer.flush().map_err(|e| format!("刷新加密数据失败：{e}"))?;
    let tag = mac.finalize();
    Ok(StarEncryption {
        scheme: "sha256-ctr-hmac".to_string(),
        salt: hex_bytes(&salt),
        nonce: hex_bytes(&nonce),
        mac: hex_bytes(&tag),
        iterations,
    })
}

fn verify_star_encryption(
    path: &Path,
    offset: u64,
    header: &StarHeader,
    password: &str,
) -> Result<([u8; 32], [u8; 16]), String> {
    let enc = header
        .encryption
        .as_ref()
        .ok_or_else(|| "归档未标记加密信息".to_string())?;
    if enc.scheme != "sha256-ctr-hmac" {
        return Err(format!("不支持的加密方式：{}", enc.scheme));
    }
    let salt = hex_decode(&enc.salt).ok_or_else(|| "加密盐值损坏".to_string())?;
    let nonce_vec = hex_decode(&enc.nonce).ok_or_else(|| "加密随机数损坏".to_string())?;
    let expected_mac = hex_decode(&enc.mac).ok_or_else(|| "加密校验值损坏".to_string())?;
    if salt.len() != 16 || nonce_vec.len() != 16 || expected_mac.len() != 32 {
        return Err("加密参数损坏".into());
    }
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&nonce_vec);
    let (key_enc, key_mac) = derive_star_keys(password, &salt, enc.iterations);
    let mut file = File::open(path).map_err(|e| format!("打开归档失败：{e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("定位归档数据失败：{e}"))?;
    let mut reader = BufReader::new(file.take(header.payload_size));
    let mut mac = Sha256::new();
    mac.update(key_mac);
    mac.update(nonce);
    let mut buf = vec![0u8; 128 * 1024];
    let mut total_read = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取加密数据失败：{e}"))?;
        if n == 0 {
            break;
        }
        mac.update(&buf[..n]);
        total_read += n as u64;
    }
    if total_read != header.payload_size {
        return Err("加密数据不完整，归档可能已损坏".into());
    }
    let actual = mac.finalize();
    if actual.as_slice() != expected_mac.as_slice() {
        return Err("密码错误，或加密数据已被损坏".into());
    }
    Ok((key_enc, nonce))
}

fn build_recovery(
    payload: &Path,
    parity_out: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<StarRecovery, String> {
    let total = fs::metadata(payload)
        .map_err(|e| format!("读取数据大小失败：{e}"))?
        .len();
    let max_block = RECOVERY_BLOCK_SIZE as usize;
    let block = if total == 0 {
        max_block
    } else {
        let want = ((total / 32).max(4096) as usize).min(max_block);
        let mut b = 4096usize;
        while b < want && b < max_block {
            b *= 2;
        }
        b.min(max_block)
    };
    let group = RECOVERY_GROUP_BLOCKS as usize;
    let blocks = if total == 0 {
        0usize
    } else {
        ((total as usize) + block - 1) / block
    };
    let mut reader = BufReader::new(File::open(payload).map_err(|e| format!("打开压缩数据失败：{e}"))?);
    let mut parity_writer =
        BufWriter::new(File::create(parity_out).map_err(|e| format!("创建修复数据失败：{e}"))?);
    let mut hashes = Vec::with_capacity(blocks);
    let mut parity = vec![0u8; block];
    let mut in_group = 0usize;
    let mut done = 0u64;
    for i in 0..blocks {
        ctx.check_cancel()?;
        let remain = total - (i as u64) * block as u64;
        let len = remain.min(block as u64) as usize;
        let mut buf = vec![0u8; block];
        reader
            .read_exact(&mut buf[..len])
            .map_err(|e| format!("读取压缩数据失败：{e}"))?;
        let h = Sha256::new();
        let mut h = h;
        h.update(&buf[..len]);
        hashes.push(hex_bytes(&h.finalize()));
        for j in 0..block {
            parity[j] ^= buf[j];
        }
        in_group += 1;
        done += len as u64;
        let f = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
        ctx.report(start + (end - start) * f, "生成修复数据");
        if in_group == group || i + 1 == blocks {
            parity_writer
                .write_all(&parity)
                .map_err(|e| format!("写入修复数据失败：{e}"))?;
            parity.fill(0);
            in_group = 0;
        }
    }
    parity_writer
        .flush()
        .map_err(|e| format!("刷新修复数据失败：{e}"))?;
    let groups = if blocks == 0 { 0 } else { (blocks + group - 1) / group };
    Ok(StarRecovery {
        block_size: block as u32,
        group_blocks: group as u32,
        parity_size: (groups * block) as u64,
        block_hashes: hashes,
    })
}

#[cfg(windows)]
fn total_ram_mb() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 && status.ull_total_phys > 0 {
        (status.ull_total_phys / (1024 * 1024)).max(512)
    } else {
        8192
    }
}

#[cfg(not(windows))]
fn total_ram_mb() -> u64 {
    8192
}

fn xz_memory_budget_mb(opts: &CreateOptions) -> u64 {
    let total = total_ram_mb();
    let auto = (total / 3).clamp(768, 2048);
    match opts.memory_limit_mb {
        Some(limit) => (limit as u64).min((total * 2 / 3).max(1024)).max(128),
        None => auto,
    }
}

#[derive(Clone, Copy)]
struct XzEncodePlan {
    preset: u32,
    dict_mb: u32,
    threads: u32,
    block_bytes: u64,
    single_thread: bool,
    bcj_x86: bool,
}

fn xz_filters(plan: &XzEncodePlan) -> Result<Filters, String> {
    let mut lzma = LzmaOptions::new_preset(plan.preset)
        .map_err(|e| format!("初始化 LZMA2 参数失败：{e}"))?;
    lzma.dict_size(plan.dict_mb.saturating_mul(1024 * 1024).max(4096));
    let mut filters = Filters::new();
    if plan.bcj_x86 {
        filters.x86();
    }
    filters.lzma2(&lzma);
    Ok(filters)
}

fn xz_mt_memusage(plan: &XzEncodePlan, threads: u32) -> u64 {
    let mut lzma = match LzmaOptions::new_preset(plan.preset) {
        Ok(o) => o,
        Err(_) => return u64::MAX,
    };
    lzma.dict_size(plan.dict_mb.saturating_mul(1024 * 1024).max(4096));
    let mut filters = Filters::new();
    if plan.bcj_x86 {
        filters.x86();
    }
    filters.lzma2(&lzma);
    let mut builder = MtStreamBuilder::new();
    builder
        .threads(threads.max(1))
        .filters(filters)
        .check(Check::Crc64);
    if plan.block_bytes > 0 {
        builder.block_size(plan.block_bytes);
    }
    builder.memusage()
}

/// 根据内存预算选择 XZ/LZMA2 参数。标准档用多线程 + 小块（取消后最多等当前 16MB 小块）；
/// 极限档用单线程完整字典流，取消时无需等待任何后台压缩线程。
fn plan_xz(
    opts: &CreateOptions,
    profile: Profile,
    desired_dict_mb: u32,
    bcj_x86: bool,
    allow_mt: bool,
) -> XzEncodePlan {
    let preset = match profile {
        Profile::Standard => 6u32,
        Profile::Extreme => 9u32 | 0x8000_0000,
        Profile::Store => 0u32,
    };
    let budget_mb = xz_memory_budget_mb(opts);
    let budget_bytes = budget_mb.saturating_mul(1024 * 1024);
    let mut dict_mb = desired_dict_mb.max(1);
    if opts.memory_limit_mb.is_some() {
        let max_dict = (budget_mb / 14).max(1) as u32;
        dict_mb = dict_mb.min(max_dict).max(1);
    }
    let force_single = !allow_mt || preset == 0 || (preset & 0x8000_0000) != 0;
    if force_single {
        while dict_mb > 1 && (dict_mb as u64) * 14 * 1024 * 1024 > budget_bytes {
            dict_mb = (dict_mb / 2).max(1);
        }
        return XzEncodePlan {
            preset,
            dict_mb,
            threads: 1,
            block_bytes: 0,
            single_thread: true,
            bcj_x86,
        };
    }
    let block_bytes = 16u64.min(dict_mb as u64).max(1) * 1024 * 1024;
    let max_threads = if opts.threads > 0 {
        opts.threads.clamp(1, 32)
    } else {
        opts.effective_threads()
    };
    let mut threads = max_threads.max(1);
    loop {
        if threads <= 1 {
            while dict_mb > 1 && (dict_mb as u64) * 14 * 1024 * 1024 > budget_bytes {
                dict_mb = (dict_mb / 2).max(1);
            }
            return XzEncodePlan {
                preset,
                dict_mb,
                threads: 1,
                block_bytes: 0,
                single_thread: true,
                bcj_x86,
            };
        }
        let probe = XzEncodePlan {
            preset,
            dict_mb,
            threads,
            block_bytes,
            single_thread: false,
            bcj_x86,
        };
        if xz_mt_memusage(&probe, threads) <= budget_bytes {
            return probe;
        }
        threads -= 1;
    }
}

fn encode_xz_reader(
    reader: &mut dyn Read,
    out_path: &Path,
    total: u64,
    plan: &XzEncodePlan,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<u64, String> {
    let filters = xz_filters(plan)?;
    let mut stream = if plan.single_thread {
        Stream::new_stream_encoder(&filters, Check::Crc64)
            .map_err(|e| format!("初始化 LZMA2 失败：{e}"))?
    } else {
        let mut builder = MtStreamBuilder::new();
        builder
            .threads(plan.threads.max(1))
            .filters(filters)
            .check(Check::Crc64)
            .block_size(plan.block_bytes.max(1 << 20))
            .timeout_ms(20);
        builder
            .encoder()
            .map_err(|e| format!("初始化多线程 LZMA2 失败：{e}"))?
    };
    let file = File::create(out_path).map_err(|e| format!("创建临时压缩数据失败：{e}"))?;
    let mut writer = BufWriter::new(file);
    let mut inbuf = vec![0u8; 256 * 1024];
    let mut outbuf = vec![0u8; 256 * 1024];
    let mut in_len = 0usize;
    let mut in_pos = 0usize;
    let mut eof = false;
    let mut last_pct = -1i32;
    loop {
        ctx.check_cancel()?;
        if !eof && in_pos >= in_len {
            let n = reader
                .read(&mut inbuf)
                .map_err(|e| format!("{stage}读取失败：{e}"))?;
            if n == 0 {
                eof = true;
            } else {
                in_len = n;
                in_pos = 0;
            }
        }
        let finishing = eof && in_pos >= in_len;
        let action = if finishing {
            Action::Finish
        } else {
            Action::Run
        };
        let input: &[u8] = if finishing {
            &[]
        } else {
            &inbuf[in_pos..in_len]
        };
        let before_in = stream.total_in();
        let before_out = stream.total_out();
        let status = stream
            .process(input, &mut outbuf, action)
            .map_err(|e| format!("{stage}失败：{e}"))?;
        in_pos += (stream.total_in() - before_in) as usize;
        let produced = (stream.total_out() - before_out) as usize;
        if produced > 0 {
            writer
                .write_all(&outbuf[..produced])
                .map_err(|e| format!("{stage}写入失败：{e}"))?;
        }
        if total > 0 {
            let f = (stream.total_in() as f64 / total as f64).clamp(0.0, 1.0) as f32;
            let pct = (f * 100.0) as i32;
            if pct != last_pct {
                last_pct = pct;
                ctx.report(start + (end - start) * f, stage);
            }
        }
        match status {
            Status::StreamEnd => break,
            Status::Ok => {}
            other => return Err(format!("{stage}未完成（{:?}）", other)),
        }
    }
    writer
        .flush()
        .map_err(|e| format!("刷新 {stage} 失败：{e}"))?;
    ctx.report(end, stage);
    Ok(fs::metadata(out_path)
        .map_err(|e| format!("读取临时压缩数据失败：{e}"))?
        .len())
}

fn hash_file_with_progress(
    path: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
    stage: &str,
) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("打开文件失败：{e}"))?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        ctx.check_cancel()?;
        let n = file.read(&mut buf).map_err(|e| format!("读取文件失败：{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done = done.saturating_add(n as u64);
        if total > 0 {
            let f = (done as f32 / total as f32).clamp(0.0, 1.0);
            ctx.report(start + (end - start) * f, stage);
        }
    }
    Ok(hex_bytes(&hasher.finalize()))
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn make_root_name(raw: &str, used: &mut HashSet<String>) -> String {
    let base = sanitize_file_stem(raw);
    if used.insert(base.clone()) {
        return base;
    }
    let (stem, ext) = match base.rfind('.') {
        Some(i) if i > 0 => (&base[..i], &base[i..]),
        _ => (base.as_str(), ""),
    };
    for i in 2..10000 {
        let candidate = format!("{stem} ({i}){ext}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("{base}-{}", unix_now())
}

fn collect_dir(
    dir: &Path,
    logical: &str,
    out: &mut Vec<CollectedEntry>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("读取目录失败：{e}"))?;
    out.push(CollectedEntry {
        logical: logical.to_string(),
        source: None,
        size: 0,
        mtime: mtime_secs(&meta),
        mode: 0o755,
        is_dir: true,
    });
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("读取目录 {} 失败：{e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    children.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .cmp(&b.file_name().unwrap_or_default().to_string_lossy())
    });
    for child in children {
        let meta = match fs::symlink_metadata(&child) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = child
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "未命名".to_string());
        let child_logical = format!("{logical}/{name}");
        if meta.is_dir() {
            collect_dir(&child, &child_logical, out)?;
        } else if meta.is_file() {
            out.push(CollectedEntry {
                logical: child_logical,
                source: Some(child),
                size: meta.len(),
                mtime: mtime_secs(&meta),
                mode: 0o644,
                is_dir: false,
            });
        }
    }
    Ok(())
}

fn collect_inputs(inputs: &[PathBuf]) -> Result<(Vec<CollectedEntry>, u64), String> {
    if inputs.is_empty() {
        return Err("请先添加要压缩的文件或文件夹".into());
    }
    let mut out = Vec::new();
    let mut used = HashSet::new();
    for input in inputs {
        let meta = fs::symlink_metadata(input)
            .map_err(|e| format!("无法读取 {}：{e}", input.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let raw_name = input
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未命名".to_string());
        let root = make_root_name(&raw_name, &mut used);
        if meta.is_dir() {
            collect_dir(input, &root, &mut out)?;
        } else if meta.is_file() {
            out.push(CollectedEntry {
                logical: root,
                source: Some(input.clone()),
                size: meta.len(),
                mtime: mtime_secs(&meta),
                mode: 0o644,
                is_dir: false,
            });
        }
    }
    if out.is_empty() {
        return Err("没有可压缩的普通文件或文件夹".into());
    }
    out.sort_by(|a, b| a.logical.cmp(&b.logical));
    let total: u64 = out
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.size)
        .sum();
    Ok((out, total))
}

fn build_tar(
    inputs: &[PathBuf],
    tar_path: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<(Vec<StarEntry>, u64), String> {
    let (collected, total) = collect_inputs(inputs)?;
    let file = File::create(tar_path).map_err(|e| format!("创建临时 tar 失败：{e}"))?;
    let mut builder = tar::Builder::new(BufWriter::new(file));
    let mut done = 0u64;
    for e in &collected {
        ctx.check_cancel()?;
        let mut header = tar::Header::new_gnu();
        header.set_size(e.size);
        header.set_mode(e.mode);
        header.set_mtime(e.mtime);
        header.set_uid(0);
        header.set_gid(0);
        if e.is_dir {
            header.set_entry_type(tar::EntryType::Directory);
            let path = format!("{}/", e.logical);
            let logical = e.logical.clone();
            builder
                .append_data(&mut header, Path::new(&path), io::empty())
                .map_err(|err| format!("写入目录 {logical} 失败：{err}"))?;
        } else {
            header.set_entry_type(tar::EntryType::Regular);
            let source = e
                .source
                .as_ref()
                .ok_or_else(|| "内部错误：缺少文件路径".to_string())?;
            let inner = BufReader::new(
                File::open(source).map_err(|e| format!("打开 {} 失败：{e}", source.display()))?,
            );
            let mut pr = ProgressRead {
                inner,
                ctx: ctx.clone(),
                done: 0,
                total: e.size.max(1),
                start,
                end,
                stage: "打包文件",
            };
            builder
                .append_data(&mut header, Path::new(&e.logical), &mut pr)
                .map_err(|err| {
                    if ctx.is_cancelled() {
                        CANCEL_MSG.to_string()
                    } else {
                        format!("写入 {} 失败：{err}", e.logical)
                    }
                })?;
            done = done.saturating_add(e.size);
            if total > 0 {
                let f = (done as f32 / total as f32).clamp(0.0, 1.0);
                ctx.report(start + (end - start) * f, "打包文件");
            }
        }
    }
    builder
        .finish()
        .map_err(|e| format!("完成 tar 打包失败：{e}"))?;
    let mut inner = builder
        .into_inner()
        .map_err(|e| format!("完成 tar 打包失败：{e}"))?;
    inner.flush().map_err(|e| format!("刷新 tar 失败：{e}"))?;
    let entries = collected
        .into_iter()
        .map(|e| StarEntry {
            path: e.logical,
            size: e.size,
            mtime: e.mtime,
            mode: e.mode,
            is_dir: e.is_dir,
        })
        .collect();
    let tar_size = fs::metadata(tar_path)
        .map_err(|e| format!("读取临时 tar 失败：{e}"))?
        .len();
    Ok((entries, tar_size))
}

fn encode_store(
    tar_path: &Path,
    out_path: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<u64, String> {
    let total = fs::metadata(tar_path)
        .map_err(|e| format!("读取 tar 大小失败：{e}"))?
        .len();
    let mut reader =
        BufReader::new(File::open(tar_path).map_err(|e| format!("打开 tar 失败：{e}"))?);
    let mut writer = BufWriter::new(
        File::create(out_path).map_err(|e| format!("创建临时归档失败：{e}"))?,
    );
    copy_stream(&mut reader, &mut writer, total, ctx, start, end, "写入归档")?;
    writer.flush().map_err(|e| format!("写入归档失败：{e}"))?;
    Ok(fs::metadata(out_path)
        .map_err(|e| format!("读取临时归档失败：{e}"))?
        .len())
}

fn encode_lzma2(
    tar_path: &Path,
    out_path: &Path,
    plan: &XzEncodePlan,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<u64, String> {
    let total = fs::metadata(tar_path)
        .map_err(|e| format!("读取 tar 大小失败：{e}"))?
        .len();
    let mut reader =
        BufReader::new(File::open(tar_path).map_err(|e| format!("打开 tar 失败：{e}"))?);
    let stage = if plan.bcj_x86 {
        "BCJ + LZMA2 压缩"
    } else {
        "LZMA2 压缩"
    };
    encode_xz_reader(&mut reader, out_path, total, plan, ctx, start, end, stage)
}

fn encode_zpaq(
    tar_path: &Path,
    out_path: &Path,
    ctx: &ProgressCtx,
    start: f32,
    end: f32,
) -> Result<u64, String> {
    static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
    let total = fs::metadata(tar_path)
        .map_err(|e| format!("读取 tar 大小失败：{e}"))?
        .len();
    let file = File::open(tar_path).map_err(|e| format!("打开 tar 失败：{e}"))?;
    let reader = ProgressRead {
        inner: BufReader::new(file),
        ctx: ctx.clone(),
        done: 0,
        total: total.max(1),
        start,
        end,
        stage: "ZPAQ 5 极限压缩",
    };
    let out = File::create(out_path).map_err(|e| format!("创建临时 ZPAQ 数据失败：{e}"))?;
    let mut writer = BufWriter::new(out);
    let cancel = ctx.cancel_ref().unwrap_or(&NEVER_CANCEL);
    let res = zpaq_rs::compress_stream_with_cancel(reader, &mut writer, "5", None, None, cancel);
    if ctx.is_cancelled() {
        return Err(CANCEL_MSG.to_string());
    }
    res.map_err(|e| format!("ZPAQ 压缩失败：{e}"))?;
    writer
        .flush()
        .map_err(|e| format!("刷新 ZPAQ 数据失败：{e}"))?;
    Ok(fs::metadata(out_path)
        .map_err(|e| format!("读取临时 ZPAQ 数据失败：{e}"))?
        .len())
}

pub fn create_star(
    inputs: &[PathBuf],
    output: &Path,
    profile: Profile,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    create_star_opts(inputs, output, profile, &CreateOptions::default(), ctx)
}

pub fn create_star_opts(
    inputs: &[PathBuf],
    output: &Path,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    if inputs.is_empty() {
        return Err("请先添加要压缩的文件或文件夹".into());
    }
    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_parent.display()))?;

    let tar_path = temp_path_in(&out_parent, "stararc-tar");
    let payload_std = temp_path_in(&out_parent, "stararc-std");
    let payload_zpaq = temp_path_in(&out_parent, "stararc-zpaq");
    let payload_enc = temp_path_in(&out_parent, "stararc-enc");
    let parity_path = temp_path_in(&out_parent, "stararc-rec");
    let out_tmp = temp_path_in(&out_parent, "stararc-out");

    let result = (|| -> Result<CreateResult, String> {
        ctx.report(0.0, "正在收集文件");
        let (entries, tar_size) = build_tar(inputs, &tar_path, ctx, 0.01, 0.08)?;
        let sha256 = hash_file_with_progress(&tar_path, ctx, 0.08, 0.14, "校验数据")?;
        let std_dict_mb = if profile == Profile::Extreme {
            DEFAULT_DICT_MB
        } else {
            32
        };
        let std_plan = plan_xz(opts, profile, std_dict_mb, true, true);
        let dict_mb = if profile == Profile::Store {
            0
        } else {
            std_plan.dict_mb
        };

        ctx.report(0.14, "开始压缩");
        let (method, mut payload_path, payload_size): (&str, PathBuf, u64) = match profile {
            Profile::Store => {
                let size = encode_store(&tar_path, &payload_std, ctx, 0.14, 0.86)?;
                ("store", payload_std.clone(), size)
            }
            Profile::Standard => {
                let size = encode_lzma2(
                    &tar_path,
                    &payload_std,
                    &std_plan,
                    ctx,
                    0.14,
                    0.86,
                )?;
                ("lzma2-bcj", payload_std.clone(), size)
            }
            Profile::Extreme => {
                if opts.memory_limit_mb.map(|m| m < 1024).unwrap_or(false) {
                    let size = encode_lzma2(
                        &tar_path,
                        &payload_std,
                        &std_plan,
                        ctx,
                        0.14,
                        0.84,
                    )?;
                    ("lzma2-bcj", payload_std.clone(), size)
                } else {
                    let std_size = encode_lzma2(
                        &tar_path,
                        &payload_std,
                        &std_plan,
                        ctx,
                        0.14,
                        0.40,
                    )?;
                    let zpaq_size = encode_zpaq(&tar_path, &payload_zpaq, ctx, 0.40, 0.84)?;
                    if zpaq_size < std_size {
                        ("zpaq5", payload_zpaq.clone(), zpaq_size)
                    } else {
                        ("lzma2-bcj", payload_std.clone(), std_size)
                    }
                }
            }
        };

        let encryption = if let Some(password) = opts.password_ref() {
            let enc = encrypt_payload_file(&payload_path, &payload_enc, password, ctx, 0.84, 0.88)?;
            payload_path = payload_enc.clone();
            let enc_size = fs::metadata(&payload_path)
                .map_err(|e| format!("读取加密数据大小失败：{e}"))?
                .len();
            if enc_size != payload_size {
                return Err("内部错误：加密数据长度不一致".into());
            }
            Some(enc)
        } else {
            None
        };

        let recovery = if opts.repair_data {
            Some(build_recovery(&payload_path, &parity_path, ctx, 0.88, 0.93)?)
        } else {
            None
        };

        let header = StarHeader {
            format: FORMAT_NAME.to_string(),
            version: FORMAT_VERSION,
            method: method.to_string(),
            dict_mb,
            original_size: tar_size,
            payload_size,
            sha256,
            created_unix: unix_now(),
            entries: entries.clone(),
            encryption,
            recovery: recovery.clone(),
        };
        let header_json =
            serde_json::to_vec(&header).map_err(|e| format!("序列化归档信息失败：{e}"))?;
        if header_json.len() > u32::MAX as usize {
            return Err("归档条目过多，超出格式限制".into());
        }

        ctx.report(0.93, "写入归档文件");
        let out_file =
            File::create(&out_tmp).map_err(|e| format!("创建归档临时文件失败：{e}"))?;
        let mut writer = BufWriter::new(out_file);
        writer
            .write_all(MAGIC)
            .map_err(|e| format!("写入归档失败：{e}"))?;
        writer
            .write_all(&(header_json.len() as u32).to_le_bytes())
            .map_err(|e| format!("写入归档失败：{e}"))?;
        writer
            .write_all(&header_json)
            .map_err(|e| format!("写入归档失败：{e}"))?;
        if let Some(rec) = &header.recovery {
            let mut parity_reader = BufReader::new(
                File::open(&parity_path).map_err(|e| format!("打开修复数据失败：{e}"))?,
            );
            copy_stream(
                &mut parity_reader,
                &mut writer,
                rec.parity_size.max(1),
                ctx,
                0.93,
                0.96,
                "写入修复数据",
            )?;
        }
        let mut payload_reader = BufReader::new(
            File::open(&payload_path).map_err(|e| format!("打开压缩数据失败：{e}"))?,
        );
        copy_stream(
            &mut payload_reader,
            &mut writer,
            payload_size,
            ctx,
            0.96,
            0.995,
            "写入归档文件",
        )?;
        writer.flush().map_err(|e| format!("刷新归档失败：{e}"))?;

        if output.exists() {
            fs::remove_file(output)
                .map_err(|e| format!("覆盖已有文件 {} 失败：{e}", output.display()))?;
        }
        fs::rename(&out_tmp, output)
            .map_err(|e| format!("保存归档 {} 失败：{e}", output.display()))?;

        let archive_size = fs::metadata(output)
            .map_err(|e| format!("读取归档大小失败：{e}"))?
            .len();
        ctx.report(1.0, "压缩完成");
        Ok(CreateResult {
            output: output.to_path_buf(),
            parts: vec![output.to_path_buf()],
            method: method.to_string(),
            original_size: tar_size,
            archive_size,
            entry_count: entries.len(),
        })
    })();

    for p in [
        &tar_path,
        &payload_std,
        &payload_zpaq,
        &payload_enc,
        &parity_path,
        &out_tmp,
    ] {
        remove_quiet(p);
    }
    result
}

fn replace_output(out_tmp: &Path, output: &Path) -> Result<(), String> {
    if output.exists() {
        fs::remove_file(output)
            .map_err(|e| format!("覆盖已有文件 {} 失败：{e}", output.display()))?;
    }
    fs::rename(out_tmp, output).map_err(|e| format!("保存归档 {} 失败：{e}", output.display()))
}

fn entry_progress_bounds(done: u64, size: u64, total: u64, start: f32, end: f32) -> (f32, f32) {
    let t = total.max(1) as f32;
    let s = start + (end - start) * (done as f32 / t);
    let e = start + (end - start) * ((done.saturating_add(size)) as f32 / t);
    (s.clamp(0.0, 1.0), e.max(s).clamp(0.0, 1.0))
}

fn create_zip(
    inputs: &[PathBuf],
    output: &Path,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_parent.display()))?;
    let (collected, total) = collect_inputs(inputs)?;
    let out_tmp = temp_path_in(&out_parent, "stararc-zip");
    let result = (|| -> Result<CreateResult, String> {
        let file = File::create(&out_tmp).map_err(|e| format!("创建 ZIP 临时文件失败：{e}"))?;
        let mut zip = zip::ZipWriter::new(BufWriter::new(file));
        let (method, comp, level) = match profile {
            Profile::Store => ("zip-store", zip::CompressionMethod::Stored, None),
            Profile::Standard => ("zip-deflate", zip::CompressionMethod::Deflated, Some(6)),
            Profile::Extreme => ("zip-deflate", zip::CompressionMethod::Deflated, Some(9)),
        };
        let base_opts = zip::write::SimpleFileOptions::default()
            .compression_method(comp)
            .compression_level(level);
        let mut done = 0u64;
        for e in &collected {
            ctx.check_cancel()?;
            if e.is_dir {
                let opt = base_opts.unix_permissions(0o755);
                zip.add_directory(format!("{}/", e.logical), opt)
                    .map_err(|err| format!("写入 ZIP 目录 {} 失败：{err}", e.logical))?;
            } else {
                let source = e
                    .source
                    .as_ref()
                    .ok_or_else(|| "内部错误：缺少文件路径".to_string())?;
                let opt = if let Some(password) = opts.password_ref() {
                    base_opts.with_aes_encryption(zip::AesMode::Aes256, password)
                } else {
                    base_opts
                };
                let opt = opt.unix_permissions(e.mode);
                zip.start_file(&e.logical, opt)
                    .map_err(|err| format!("写入 ZIP 条目 {} 失败：{err}", e.logical))?;
                let mut reader = BufReader::new(
                    File::open(source).map_err(|err| format!("打开 {} 失败：{err}", source.display()))?,
                );
                let (s, en) = entry_progress_bounds(done, e.size, total, 0.02, 0.97);
                copy_stream(
                    &mut reader,
                    &mut zip,
                    e.size.max(1),
                    ctx,
                    s,
                    en,
                    "压缩 ZIP",
                )?;
            }
            done = done.saturating_add(e.size);
            if total > 0 {
                ctx.report(
                    0.02 + 0.95 * (done as f32 / total as f32).min(1.0),
                    "压缩 ZIP",
                );
            }
        }
        let mut inner = zip.finish().map_err(|e| format!("完成 ZIP 归档失败：{e}"))?;
        inner.flush().map_err(|e| format!("刷新 ZIP 归档失败：{e}"))?;
        replace_output(&out_tmp, output)?;
        let archive_size = fs::metadata(output)
            .map_err(|e| format!("读取归档大小失败：{e}"))?
            .len();
        ctx.report(1.0, "压缩完成");
        Ok(CreateResult {
            output: output.to_path_buf(),
            parts: vec![output.to_path_buf()],
            method: method.to_string(),
            original_size: total,
            archive_size,
            entry_count: collected.len(),
        })
    })();
    remove_quiet(&out_tmp);
    result
}

fn create_sevenz(
    inputs: &[PathBuf],
    output: &Path,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_parent.display()))?;
    let (collected, total) = collect_inputs(inputs)?;
    let out_tmp = temp_path_in(&out_parent, "stararc-7z");
    let result = (|| -> Result<CreateResult, String> {
        let mut writer = sevenz_rust2::ArchiveWriter::create(&out_tmp)
            .map_err(|e| format!("创建 7Z 归档失败：{e}"))?;
        let (method, cfg) = match profile {
            Profile::Store => (
                "7z-copy",
                sevenz_rust2::EncoderConfiguration::new(sevenz_rust2::EncoderMethod::COPY),
            ),
            Profile::Standard => (
                "7z-lzma2",
                sevenz_rust2::EncoderConfiguration::new(sevenz_rust2::EncoderMethod::LZMA2),
            ),
            Profile::Extreme => (
                "7z-lzma2",
                sevenz_rust2::encoder_options::Lzma2Options::from_level(9).into(),
            ),
        };
        let mut configs = Vec::new();
        if let Some(password) = opts.password_ref() {
            let aes = sevenz_rust2::encoder_options::AesEncoderOptions::new(
                sevenz_rust2::Password::from(password),
            );
            configs.push(aes.into());
        }
        configs.push(cfg);
        writer.set_content_methods(configs);
        let mut done = 0u64;
        for e in &collected {
            ctx.check_cancel()?;
            if e.is_dir {
                let entry = sevenz_rust2::ArchiveEntry::new_directory(&e.logical);
                writer
                    .push_archive_entry::<io::Empty>(entry, None)
                    .map_err(|err| format!("写入 7Z 目录 {} 失败：{err}", e.logical))?;
            } else {
                let source = e
                    .source
                    .as_ref()
                    .ok_or_else(|| "内部错误：缺少文件路径".to_string())?;
                let mut entry = sevenz_rust2::ArchiveEntry::from_path(source, e.logical.clone());
                entry.size = e.size;
                entry.has_stream = true;
                entry.is_directory = false;
                let reader = BufReader::new(
                    File::open(source).map_err(|err| format!("打开 {} 失败：{err}", source.display()))?,
                );
                let (s, en) = entry_progress_bounds(done, e.size, total, 0.02, 0.97);
                let pr = ProgressRead {
                    inner: reader,
                    ctx: ctx.clone(),
                    done: 0,
                    total: e.size.max(1),
                    start: s,
                    end: en,
                    stage: "压缩 7Z",
                };
                let pushed = writer.push_archive_entry(entry, Some(pr));
                if let Err(err) = pushed {
                    if ctx.is_cancelled() {
                        return Err(CANCEL_MSG.to_string());
                    }
                    return Err(format!("写入 7Z 文件 {} 失败：{err}", e.logical));
                }
            }
            done = done.saturating_add(e.size);
            if total > 0 {
                ctx.report(
                    0.02 + 0.95 * (done as f32 / total as f32).min(1.0),
                    "压缩 7Z",
                );
            }
        }
        let file = writer
            .finish()
            .map_err(|e| format!("完成 7Z 归档失败：{e}"))?;
        drop(file);
        replace_output(&out_tmp, output)?;
        let archive_size = fs::metadata(output)
            .map_err(|e| format!("读取归档大小失败：{e}"))?
            .len();
        ctx.report(1.0, "压缩完成");
        Ok(CreateResult {
            output: output.to_path_buf(),
            parts: vec![output.to_path_buf()],
            method: method.to_string(),
            original_size: total,
            archive_size,
            entry_count: collected.len(),
        })
    })();
    remove_quiet(&out_tmp);
    result
}

fn create_tar_family(
    inputs: &[PathBuf],
    output: &Path,
    format: ArchiveFormat,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_parent.display()))?;
    let tar_path = temp_path_in(&out_parent, "stararc-tar");
    let out_tmp = temp_path_in(&out_parent, "stararc-tarout");
    let result = (|| -> Result<CreateResult, String> {
        let (entries, tar_size) = build_tar(inputs, &tar_path, ctx, 0.01, 0.35)?;
        let original_size: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
        let method = match format {
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarBz2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZst => "tar.zst",
            _ => return Err("内部错误：不是 TAR 系列格式".into()),
        };
        let (standard_level, extreme_level, fast_level) = match format {
            ArchiveFormat::TarGz => (6u32, 9u32, 0u32),
            ArchiveFormat::TarBz2 => (6, 9, 1),
            ArchiveFormat::TarXz => (6, 9, 0),
            ArchiveFormat::TarZst => (3, 19, 1),
            _ => (0, 0, 0),
        };
        let level = match profile {
            Profile::Standard => standard_level,
            Profile::Extreme => extreme_level,
            Profile::Store => fast_level,
        };
        let threads = opts.effective_threads();
        let mut reader = BufReader::new(
            File::open(&tar_path).map_err(|e| format!("打开临时 TAR 失败：{e}"))?,
        );
        let total = tar_size.max(1);
        match format {
            ArchiveFormat::Tar => {
                let mut w = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 TAR 失败：{e}"))?,
                );
                copy_stream(&mut reader, &mut w, total, ctx, 0.35, 0.98, "写入 TAR")?;
                w.flush().map_err(|e| format!("刷新 TAR 失败：{e}"))?;
            }
            ArchiveFormat::TarGz => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 TAR.GZ 失败：{e}"))?,
                );
                let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::new(level));
                copy_stream(&mut reader, &mut enc, total, ctx, 0.35, 0.98, "压缩 TAR.GZ")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 TAR.GZ 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 TAR.GZ 失败：{e}"))?;
            }
            ArchiveFormat::TarBz2 => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 TAR.BZ2 失败：{e}"))?,
                );
                let mut enc = bzip2::write::BzEncoder::new(f, bzip2::Compression::new(level));
                copy_stream(&mut reader, &mut enc, total, ctx, 0.35, 0.98, "压缩 TAR.BZ2")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 TAR.BZ2 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 TAR.BZ2 失败：{e}"))?;
            }
            ArchiveFormat::TarXz => {
                let desired_dict = if profile == Profile::Extreme { 64 } else { 32 };
                let plan = plan_xz(opts, profile, desired_dict, false, true);
                encode_xz_reader(
                    &mut reader,
                    &out_tmp,
                    total,
                    &plan,
                    ctx,
                    0.35,
                    0.98,
                    "压缩 TAR.XZ",
                )?;
            }
            ArchiveFormat::TarZst => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 TAR.ZST 失败：{e}"))?,
                );
                let mut enc = zstd::stream::write::Encoder::new(f, level as i32)
                    .map_err(|e| format!("初始化 TAR.ZST 失败：{e}"))?;
                if threads > 1 {
                    enc.multithread(threads)
                        .map_err(|e| format!("启用 TAR.ZST 多线程失败：{e}"))?;
                }
                copy_stream(&mut reader, &mut enc, total, ctx, 0.35, 0.98, "压缩 TAR.ZST")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 TAR.ZST 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 TAR.ZST 失败：{e}"))?;
            }
            _ => unreachable!(),
        }
        replace_output(&out_tmp, output)?;
        let archive_size = fs::metadata(output)
            .map_err(|e| format!("读取归档大小失败：{e}"))?
            .len();
        ctx.report(1.0, "压缩完成");
        Ok(CreateResult {
            output: output.to_path_buf(),
            parts: vec![output.to_path_buf()],
            method: method.to_string(),
            original_size,
            archive_size,
            entry_count: entries.len(),
        })
    })();
    remove_quiet(&tar_path);
    remove_quiet(&out_tmp);
    result
}

fn create_single_stream(
    inputs: &[PathBuf],
    output: &Path,
    format: ArchiveFormat,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    if inputs.len() != 1 {
        return Err(format!(
            "{} 只支持压缩单个普通文件，请只选择一个文件",
            format.label()
        ));
    }
    let src = &inputs[0];
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("无法读取 {}：{e}", src.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{} 只能压缩单个普通文件，不能直接压缩文件夹",
            format.label()
        ));
    }
    let size = meta.len();
    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_parent.display()))?;
    let out_tmp = temp_path_in(&out_parent, "stararc-stream");
    let result = (|| -> Result<CreateResult, String> {
        let mut reader = BufReader::new(
            File::open(src).map_err(|e| format!("打开 {} 失败：{e}", src.display()))?,
        );
        let (standard, extreme, fast) = match format {
            ArchiveFormat::Gz => (6u32, 9u32, 0u32),
            ArchiveFormat::Bz2 => (6, 9, 1),
            ArchiveFormat::Xz => (6, 9, 0),
            ArchiveFormat::Zstd => (3, 19, 1),
            _ => return Err("内部错误：不是单文件压缩格式".into()),
        };
        let level = match profile {
            Profile::Standard => standard,
            Profile::Extreme => extreme,
            Profile::Store => fast,
        };
        let total = size.max(1);
        let method = match format {
            ArchiveFormat::Gz => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 GZ 失败：{e}"))?,
                );
                let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::new(level));
                copy_stream(&mut reader, &mut enc, total, ctx, 0.02, 0.98, "压缩 GZ")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 GZ 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 GZ 失败：{e}"))?;
                "gzip"
            }
            ArchiveFormat::Bz2 => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 BZ2 失败：{e}"))?,
                );
                let mut enc = bzip2::write::BzEncoder::new(f, bzip2::Compression::new(level));
                copy_stream(&mut reader, &mut enc, total, ctx, 0.02, 0.98, "压缩 BZ2")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 BZ2 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 BZ2 失败：{e}"))?;
                "bzip2"
            }
            ArchiveFormat::Xz => {
                let desired_dict = if profile == Profile::Extreme { 64 } else { 32 };
                let plan = plan_xz(opts, profile, desired_dict, false, true);
                encode_xz_reader(
                    &mut reader,
                    &out_tmp,
                    total,
                    &plan,
                    ctx,
                    0.02,
                    0.98,
                    "压缩 XZ",
                )?;
                "xz"
            }
            ArchiveFormat::Zstd => {
                let f = BufWriter::new(
                    File::create(&out_tmp).map_err(|e| format!("创建 ZST 失败：{e}"))?,
                );
                let mut enc = zstd::stream::write::Encoder::new(f, level as i32)
                    .map_err(|e| format!("初始化 ZST 失败：{e}"))?;
                let threads = opts.effective_threads();
                if threads > 1 {
                    enc.multithread(threads)
                        .map_err(|e| format!("启用 ZST 多线程失败：{e}"))?;
                }
                copy_stream(&mut reader, &mut enc, total, ctx, 0.02, 0.98, "压缩 ZST")?;
                let mut inner = enc.finish().map_err(|e| format!("完成 ZST 失败：{e}"))?;
                inner.flush().map_err(|e| format!("刷新 ZST 失败：{e}"))?;
                "zstd"
            }
            _ => unreachable!(),
        };
        replace_output(&out_tmp, output)?;
        let archive_size = fs::metadata(output)
            .map_err(|e| format!("读取归档大小失败：{e}"))?
            .len();
        ctx.report(1.0, "压缩完成");
        Ok(CreateResult {
            output: output.to_path_buf(),
            parts: vec![output.to_path_buf()],
            method: method.to_string(),
            original_size: size,
            archive_size,
            entry_count: 1,
        })
    })();
    remove_quiet(&out_tmp);
    result
}

/// 统一压缩入口（带高级选项：加密、分卷、线程数、内存上限、修复数据）。
pub fn create_archive_opts(
    inputs: &[PathBuf],
    output: &Path,
    format: ArchiveFormat,
    profile: Profile,
    opts: &CreateOptions,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    if inputs.is_empty() {
        return Err("请先添加要压缩的文件或文件夹".into());
    }
    if opts.password_ref().is_some()
        && !matches!(
            format,
            ArchiveFormat::Star | ArchiveFormat::Zip | ArchiveFormat::SevenZ
        )
    {
        return Err("当前格式不支持加密：仅 .star、.zip、.7z 支持密码加密".into());
    }
    if opts.threads != 0 && (opts.threads > 64) {
        return Err("线程数超出范围（0 表示自动，最多 64）".into());
    }
    let output = format.ensure_extension(output.to_path_buf());
    let mut result = match format {
        ArchiveFormat::Star => create_star_opts(inputs, &output, profile, opts, ctx)?,
        ArchiveFormat::Zip => create_zip(inputs, &output, profile, opts, ctx)?,
        ArchiveFormat::SevenZ => create_sevenz(inputs, &output, profile, opts, ctx)?,
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarBz2
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => create_tar_family(inputs, &output, format, profile, opts, ctx)?,
        ArchiveFormat::Gz | ArchiveFormat::Bz2 | ArchiveFormat::Xz | ArchiveFormat::Zstd => {
            create_single_stream(inputs, &output, format, profile, opts, ctx)?
        }
    };
    if opts.split_bytes > 0 {
        let single = result.output.clone();
        let parts = match crate::util::split_file_by_size_ctx(
            &single,
            opts.split_bytes,
            ctx,
            0.98,
            0.995,
            "生成分卷",
        ) {
            Ok(parts) => parts,
            Err(e) => {
                remove_quiet(&single);
                return Err(e);
            }
        };
        let _ = fs::remove_file(&single);
        let first = parts
            .first()
            .cloned()
            .ok_or_else(|| "分卷创建失败".to_string())?;
        result.parts = parts;
        result.output = first;
    }
    Ok(result)
}

/// 统一压缩入口：按 `format` 创建 `.star`、ZIP、7Z、TAR 系列或单文件压缩流。
/// 输出路径缺少对应扩展名时会自动补上。
pub fn create_archive(
    inputs: &[PathBuf],
    output: &Path,
    format: ArchiveFormat,
    profile: Profile,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    create_archive_opts(inputs, output, format, profile, &CreateOptions::default(), ctx)
}

/// 带仅密码选项的便捷入口（GUI/CLI 旧调用可逐步迁移）。
pub fn create_archive_with_password(
    inputs: &[PathBuf],
    output: &Path,
    format: ArchiveFormat,
    profile: Profile,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<CreateResult, String> {
    let mut opts = CreateOptions::default();
    opts.password = password.filter(|p| !p.is_empty()).map(str::to_string);
    create_archive_opts(inputs, output, format, profile, &opts, ctx)
}

struct StarLayout {
    header: StarHeader,
    header_end: u64,
    payload_offset: u64,
    parity_offset: Option<u64>,
}

fn read_star_layout(path: &Path) -> Result<StarLayout, String> {
    let mut file = File::open(path).map_err(|e| format!("打开归档失败：{e}"))?;
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic)
        .map_err(|_| "不是有效的 StarArc 归档".to_string())?;
    if &magic != MAGIC {
        return Err("不是有效的 StarArc 归档".into());
    }
    let mut len_buf = [0u8; 4];
    file.read_exact(&mut len_buf)
        .map_err(|_| "归档头损坏".to_string())?;
    let header_len = u32::from_le_bytes(len_buf) as usize;
    if header_len == 0 || header_len > 32 * 1024 * 1024 {
        return Err("归档头大小异常".into());
    }
    let mut header_buf = vec![0u8; header_len];
    file.read_exact(&mut header_buf)
        .map_err(|_| "归档头不完整".to_string())?;
    let header: StarHeader =
        serde_json::from_slice(&header_buf).map_err(|e| format!("解析归档头失败：{e}"))?;
    if header.format != FORMAT_NAME {
        return Err("不支持该归档格式".into());
    }
    if header.version > FORMAT_VERSION {
        return Err("该归档由更新版本的 StarArc 创建，请升级后再试".into());
    }
    let header_end = 8u64 + 4 + header_len as u64;
    let (parity_offset, payload_offset) = if let Some(rec) = &header.recovery {
        (Some(header_end), header_end.saturating_add(rec.parity_size))
    } else {
        (None, header_end)
    };
    Ok(StarLayout {
        header,
        header_end,
        payload_offset,
        parity_offset,
    })
}

pub fn open_star(path: &Path) -> Result<(StarHeader, u64), String> {
    let layout = read_star_layout(path)?;
    let file_len = fs::metadata(path)
        .map_err(|e| format!("读取归档信息失败：{e}"))?
        .len();
    if file_len < layout.payload_offset.saturating_add(layout.header.payload_size) {
        return Err("归档文件不完整，可能未下载完或已损坏".into());
    }
    Ok((layout.header, layout.payload_offset))
}

pub fn list_star(path: &Path) -> Result<StarHeader, String> {
    open_star(path).map(|(h, _)| h)
}

fn decompress_payload(
    path: &Path,
    offset: u64,
    header: &StarHeader,
    temp_tar: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<(), String> {
    let decrypt_info = if header.encryption.is_some() {
        let pw = password
            .filter(|p| !p.is_empty())
            .ok_or_else(|| "该归档已加密，请输入密码".to_string())?;
        Some(verify_star_encryption(path, offset, header, pw)?)
    } else {
        None
    };
    let mut file = File::open(path).map_err(|e| format!("打开归档失败：{e}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("定位归档数据失败：{e}"))?;
    let out = File::create(temp_tar).map_err(|e| format!("创建临时解压文件失败：{e}"))?;
    let mut cw = CountingWriter {
        inner: BufWriter::new(out),
        ctx: ctx.clone(),
        done: 0,
        total: header.original_size.max(1),
        start: 0.02,
        end: 0.82,
        stage: "解压数据",
    };
    let method = header.method.as_str();
    match (method, decrypt_info) {
        ("store", None) => {
            let mut reader = BufReader::new(file.take(header.payload_size));
            copy_stream(
                &mut reader,
                &mut cw,
                header.original_size.max(1),
                ctx,
                0.02,
                0.82,
                "读取归档数据",
            )?;
        }
        ("store", Some((key, nonce))) => {
            let dr = DecryptReader::new(
                BufReader::new(file.take(header.payload_size)),
                key,
                nonce,
                header.payload_size,
            );
            let mut reader = BufReader::new(dr);
            copy_stream(
                &mut reader,
                &mut cw,
                header.original_size.max(1),
                ctx,
                0.02,
                0.82,
                "读取归档数据",
            )?;
        }
        ("lzma2" | "lzma2-bcj", None) => {
            let mut decoder = XzDecoder::new(BufReader::new(file.take(header.payload_size)));
            copy_stream(
                &mut decoder,
                &mut cw,
                header.original_size.max(1),
                ctx,
                0.02,
                0.82,
                "解压数据",
            )?;
        }
        ("lzma2" | "lzma2-bcj", Some((key, nonce))) => {
            let dr = DecryptReader::new(
                BufReader::new(file.take(header.payload_size)),
                key,
                nonce,
                header.payload_size,
            );
            let mut decoder = XzDecoder::new(BufReader::new(dr));
            copy_stream(
                &mut decoder,
                &mut cw,
                header.original_size.max(1),
                ctx,
                0.02,
                0.82,
                "解压数据",
            )?;
        }
        ("zpaq5", None) => {
            static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
            let reader = BufReader::new(file.take(header.payload_size));
            let cancel = ctx.cancel_ref().unwrap_or(&NEVER_CANCEL);
            let res = zpaq_rs::decompress_stream_with_cancel(reader, &mut cw, cancel);
            if ctx.is_cancelled() {
                return Err(CANCEL_MSG.to_string());
            }
            res.map_err(|e| format!("ZPAQ 解压失败：{e}"))?;
        }
        ("zpaq5", Some((key, nonce))) => {
            static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);
            let dr = DecryptReader::new(
                BufReader::new(file.take(header.payload_size)),
                key,
                nonce,
                header.payload_size,
            );
            let reader = BufReader::new(dr);
            let cancel = ctx.cancel_ref().unwrap_or(&NEVER_CANCEL);
            let res = zpaq_rs::decompress_stream_with_cancel(reader, &mut cw, cancel);
            if ctx.is_cancelled() {
                return Err(CANCEL_MSG.to_string());
            }
            res.map_err(|e| format!("ZPAQ 解压失败：{e}"))?;
        }
        (other, _) => return Err(format!("不支持的压缩方式：{other}")),
    }
    cw.inner
        .flush()
        .map_err(|e| format!("刷新临时解压文件失败：{e}"))?;
    Ok(())
}

pub fn extract_star(
    path: &Path,
    dest: &Path,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    extract_star_with_password(path, dest, None, ctx)
}

pub fn extract_star_with_password(
    path: &Path,
    dest: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<ExtractSummary, String> {
    let (header, offset) = open_star(path)?;
    let temp_dir = std::env::temp_dir();
    let temp_tar = temp_path_in(&temp_dir, "stararc-unpack");
    let result = (|| -> Result<ExtractSummary, String> {
        ctx.report(0.01, "准备解压");
        decompress_payload(path, offset, &header, &temp_tar, password, ctx)?;
        ctx.check_cancel()?;
        let size = fs::metadata(&temp_tar)
            .map_err(|e| format!("读取临时解压文件失败：{e}"))?
            .len();
        if size != header.original_size {
            return Err(format!(
                "数据长度不一致：期望 {}，实际 {}",
                header.original_size, size
            ));
        }
        let hash = hash_file_with_progress(&temp_tar, ctx, 0.82, 0.88, "校验解压数据")?;
        if !hash.eq_ignore_ascii_case(&header.sha256) {
            return Err("数据校验失败：SHA-256 不一致，归档可能已损坏".into());
        }
        fs::create_dir_all(dest).map_err(|e| format!("创建解压目录失败：{e}"))?;
        unpack_tar_file(&temp_tar, dest, ctx, 0.88, 1.0)
    })();
    remove_quiet(&temp_tar);
    result
}

/// 修复 .star 归档（校验块哈希 + 每组 1 块 XOR 恢复），返回重建的损坏块数量。
/// 修复后的归档会重新生成修复数据，并做完整解密/解压 + SHA-256 校验。
pub fn repair_star(
    input: &Path,
    output: &Path,
    password: Option<&str>,
    ctx: &ProgressCtx,
) -> Result<u32, String> {
    let layout = read_star_layout(input)?;
    let header = layout.header.clone();
    let rec = header
        .recovery
        .as_ref()
        .ok_or_else(|| "该 .star 归档没有修复数据，无法修复".to_string())?;
    let block = rec.block_size as usize;
    let group = rec.group_blocks as usize;
    if block == 0 || block > 16 * 1024 * 1024 || group == 0 || group > 4096 {
        return Err("修复数据参数无效".into());
    }
    let payload_size = header.payload_size;
    let blocks = rec.block_hashes.len();
    let expect_blocks = if payload_size == 0 {
        0
    } else {
        ((payload_size as usize) + block - 1) / block
    };
    if blocks != expect_blocks {
        return Err("修复数据块数量与归档不匹配".into());
    }
    let block_len = |i: usize| -> usize {
        let remain = payload_size - (i as u64) * block as u64;
        remain.min(block as u64) as usize
    };
    let mut file = File::open(input).map_err(|e| format!("打开归档失败：{e}"))?;
    let mut block_data: Vec<Vec<u8>> = Vec::with_capacity(blocks);
    let mut bad: Vec<bool> = Vec::with_capacity(blocks);
    for i in 0..blocks {
        ctx.check_cancel()?;
        let len = block_len(i);
        let mut buf = vec![0u8; len];
        file.seek(SeekFrom::Start(layout.payload_offset + (i as u64) * block as u64))
            .map_err(|e| format!("定位归档数据失败：{e}"))?;
        let mut got = 0usize;
        while got < len {
            match file.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(format!("读取归档数据失败：{e}")),
            }
        }
        let mut is_bad = got < len;
        if !is_bad {
            let h = {
                let mut hasher = Sha256::new();
                hasher.update(&buf);
                hex_bytes(&hasher.finalize())
            };
            is_bad = !h.eq_ignore_ascii_case(&rec.block_hashes[i]);
        }
        block_data.push(buf);
        bad.push(is_bad);
    }
    let bad_count = bad.iter().filter(|b| **b).count();
    if bad_count == 0 {
        ctx.report(0.3, "归档数据完整，无需重建");
    } else {
        let groups = (blocks + group - 1) / group;
        let parity_offset = layout
            .parity_offset
            .ok_or_else(|| "缺少修复数据区".to_string())?;
        let mut parity_all = vec![0u8; groups * block];
        file.seek(SeekFrom::Start(parity_offset))
            .map_err(|e| format!("定位修复数据失败：{e}"))?;
        let mut got = 0usize;
        while got < parity_all.len() {
            match file.read(&mut parity_all[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(format!("读取修复数据失败：{e}")),
            }
        }
        for g in 0..groups {
            let start = g * group;
            let end = (start + group).min(blocks);
            let bad_in_group: Vec<usize> = (start..end).filter(|i| bad[*i]).collect();
            if bad_in_group.is_empty() {
                continue;
            }
            if bad_in_group.len() > 1 {
                return Err(format!(
                    "第 {} 组有 {} 个损坏块，超过单组可恢复上限（每组最多 1 块）",
                    g + 1,
                    bad_in_group.len()
                ));
            }
            let target = bad_in_group[0];
            let parity = &parity_all[g * block..(g + 1) * block];
            if got < (g + 1) * block {
                return Err("修复数据不完整，无法重建损坏块".into());
            }
            ctx.report(0.3 + 0.3 * (g as f32 / groups.max(1) as f32), "重建损坏数据");
            let mut rebuilt = parity.to_vec();
            for i in start..end {
                if i == target {
                    continue;
                }
                let data = &block_data[i];
                for (j, byte) in data.iter().enumerate() {
                    rebuilt[j] ^= *byte;
                }
            }
            let len = block_len(target);
            rebuilt.truncate(len);
            let h = {
                let mut hasher = Sha256::new();
                hasher.update(&rebuilt);
                hex_bytes(&hasher.finalize())
            };
            if !h.eq_ignore_ascii_case(&rec.block_hashes[target]) {
                return Err("重建后的数据块校验失败，修复数据可能已损坏".into());
            }
            block_data[target] = rebuilt;
            bad[target] = false;
        }
    }

    let out_parent = parent_dir(output);
    fs::create_dir_all(&out_parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    let tmp_payload = temp_path_in(&out_parent, "stararc-rep-pay");
    let tmp_parity = temp_path_in(&out_parent, "stararc-rep-par");
    let tmp_out = temp_path_in(&out_parent, "stararc-rep-out");
    let tmp_tar = temp_path_in(&std::env::temp_dir(), "stararc-rep-verify");
    let result = (|| -> Result<u32, String> {
        {
            let mut w = BufWriter::new(
                File::create(&tmp_payload).map_err(|e| format!("创建修复数据失败：{e}"))?,
            );
            for (i, data) in block_data.iter().enumerate() {
                let _ = i;
                w.write_all(data)
                    .map_err(|e| format!("写入修复数据失败：{e}"))?;
            }
            w.flush().map_err(|e| format!("刷新修复数据失败：{e}"))?;
        }
        let new_rec = build_recovery(&tmp_payload, &tmp_parity, ctx, 0.62, 0.74)?;
        let mut new_header = header.clone();
        new_header.recovery = Some(new_rec);
        let header_json =
            serde_json::to_vec(&new_header).map_err(|e| format!("序列化归档头失败：{e}"))?;
        {
            let mut w = BufWriter::new(
                File::create(&tmp_out).map_err(|e| format!("创建修复归档失败：{e}"))?,
            );
            w.write_all(MAGIC).map_err(|e| format!("写入归档失败：{e}"))?;
            w.write_all(&(header_json.len() as u32).to_le_bytes())
                .map_err(|e| format!("写入归档失败：{e}"))?;
            w.write_all(&header_json)
                .map_err(|e| format!("写入归档失败：{e}"))?;
            let mut pr = BufReader::new(
                File::open(&tmp_parity).map_err(|e| format!("打开修复数据失败：{e}"))?,
            );
            let ps = new_header.recovery.as_ref().map(|r| r.parity_size).unwrap_or(0);
            copy_stream(&mut pr, &mut w, ps.max(1), ctx, 0.74, 0.82, "写入修复数据")?;
            let mut pay = BufReader::new(
                File::open(&tmp_payload).map_err(|e| format!("打开修复数据失败：{e}"))?,
            );
            copy_stream(
                &mut pay,
                &mut w,
                payload_size.max(1),
                ctx,
                0.82,
                0.9,
                "写入修复归档",
            )?;
            w.flush().map_err(|e| format!("刷新修复归档失败：{e}"))?;
        }
        // 完整验证：解密/解压并校验原始 TAR 的 SHA-256
        decompress_payload(&tmp_out, layout.header_end + new_header.recovery.as_ref().map(|r| r.parity_size).unwrap_or(0), &new_header, &tmp_tar, password, ctx)?;
        let hash = hash_file_with_progress(&tmp_tar, ctx, 0.9, 0.98, "校验修复结果")?;
        if !hash.eq_ignore_ascii_case(&header.sha256) {
            return Err("修复后 SHA-256 仍不一致，无法完整恢复".into());
        }
        replace_output(&tmp_out, output)?;
        ctx.report(1.0, "修复完成");
        Ok(bad_count as u32)
    })();
    for p in [&tmp_payload, &tmp_parity, &tmp_out, &tmp_tar] {
        remove_quiet(p);
    }
    result
}

pub fn star_summary(result: &CreateResult) -> String {
    let saved = if result.original_size > 0 {
        (1.0 - result.archive_size as f64 / result.original_size as f64).max(0.0) * 100.0
    } else {
        0.0
    };
    let method_label = match result.method.as_str() {
        "lzma2-bcj" => "BCJ + LZMA2",
        "lzma2" => "LZMA2",
        "zpaq5" => "ZPAQ 5",
        "store" => "仅存储",
        "zip-store" => "ZIP 仅存储",
        "zip-deflate" => "ZIP Deflate",
        "7z-copy" => "7Z 仅存储",
        "7z-lzma2" => "7Z LZMA2",
        "tar" => "TAR 打包",
        "tar.gz" => "TAR.GZ",
        "tar.bz2" => "TAR.BZ2",
        "tar.xz" => "TAR.XZ",
        "tar.zst" => "TAR.ZST",
        "gzip" => "GZIP",
        "bzip2" => "BZIP2",
        "xz" => "XZ",
        "zstd" => "ZSTD",
        other => other,
    };
    format!(
        "已创建 {}（{} · {} 个条目，{} → {}，节省 {:.1}%）",
        result
            .output
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("归档"),
        method_label,
        result.entry_count,
        format_bytes(result.original_size),
        format_bytes(result.archive_size),
        saved
    )
}

/// 保留给后续扩展：安全相对路径校验测试入口。
pub fn is_safe_archive_path(raw: &str) -> bool {
    safe_rel_path(raw).is_some()
}
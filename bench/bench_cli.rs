use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use xz2::read::XzDecoder;
use xz2::stream::{Check, Filters, LzmaOptions, Stream};
use xz2::write::XzEncoder;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        return Ok(());
    }
    match args[1].as_str() {
        "make-tar" => {
            if args.len() < 4 {
                return Err("make-tar needs <input_dir> <output_tar>".into());
            }
            make_tar(Path::new(&args[2]), Path::new(&args[3]))?;
        }
        "xz-pack" => xz_pack(&args[2..])?,
        "xz-unpack" => {
            if args.len() < 4 {
                return Err("xz-unpack needs <input_xz> <output_tar>".into());
            }
            xz_unpack(&args[2], &args[3])?;
        }
        "zpaq-pack" => zpaq_pack(&args[2..])?,
        "zpaq-unpack" => {
            if args.len() < 4 {
                return Err("zpaq-unpack needs <input_zpaq> <output_tar>".into());
            }
            zpaq_unpack(&args[2], &args[3])?;
        }
        _ => {
            print_usage();
            return Err("unknown command".into());
        }
    }
    Ok(())
}

fn print_usage() {
    println!(
        "stararc-bench <command> ...\n\
         \n\
         make-tar <input_dir> <output_tar>\n\
         xz-pack <input_tar> <output_xz> [--dict-mb N] [--bcj x86]\n\
         xz-unpack <input_xz> <output_tar>\n\
         zpaq-pack <input_tar> <output_zpaq> [--method 5]\n\
         zpaq-unpack <input_zpaq> <output_tar>"
    );
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].clone())
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(PathBuf, String)>,
) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.to_string_lossy().replace('\\', "/");
            out.push((path, rel));
        }
    }
    Ok(())
}

fn make_tar(input_dir: &Path, output_tar: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    collect_files(input_dir, input_dir, &mut files)?;
    files.sort_by(|a, b| a.1.cmp(&b.1));

    let mut builder = tar::Builder::new(BufWriter::new(File::create(output_tar)?));
    for (abs, rel) in &files {
        let meta = fs::metadata(abs)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(meta.len());
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        let mut file = BufReader::new(File::open(abs)?);
        builder.append_data(&mut header, Path::new(rel), &mut file)?;
    }
    builder.finish()?;
    let mut inner = builder.into_inner()?;
    inner.flush()?;
    println!("{}", fs::metadata(output_tar)?.len());
    Ok(())
}

fn xz_pack(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 2 {
        return Err("xz-pack needs <input_tar> <output_xz>".into());
    }
    let input = Path::new(&args[0]);
    let output = Path::new(&args[1]);
    let dict_mb: u32 = flag_value(args, "--dict-mb")
        .as_deref()
        .unwrap_or("128")
        .parse()?;
    let bcj_x86 = flag_value(args, "--bcj").as_deref() == Some("x86");

    // LZMA_PRESET_EXTREME = 1 << 31, combined with preset 9 (ultra).
    let mut opts = LzmaOptions::new_preset(9 | 0x8000_0000)?;
    opts.dict_size(dict_mb.saturating_mul(1024 * 1024));

    let mut filters = Filters::new();
    if bcj_x86 {
        filters.x86();
    }
    filters.lzma2(&opts);

    let stream = Stream::new_stream_encoder(&filters, Check::Crc64)?;
    let writer = BufWriter::new(File::create(output)?);
    let mut encoder = XzEncoder::new_stream(writer, stream);
    let mut reader = BufReader::new(File::open(input)?);
    io::copy(&mut reader, &mut encoder)?;
    let mut writer = encoder.finish()?;
    writer.flush()?;
    println!("{}", fs::metadata(output)?.len());
    Ok(())
}

fn xz_unpack(
    input: &str,
    output: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let reader = BufReader::new(File::open(input)?);
    let mut decoder = XzDecoder::new(reader);
    let mut writer = BufWriter::new(File::create(output)?);
    io::copy(&mut decoder, &mut writer)?;
    writer.flush()?;
    println!("{}", fs::metadata(output)?.len());
    Ok(())
}

fn zpaq_pack(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 2 {
        return Err("zpaq-pack needs <input_tar> <output_zpaq>".into());
    }
    let input = Path::new(&args[0]);
    let output = Path::new(&args[1]);
    let method = flag_value(args, "--method").unwrap_or_else(|| "5".to_string());

    let reader = BufReader::new(File::open(input)?);
    let mut writer = BufWriter::new(File::create(output)?);
    zpaq_rs::compress_stream(reader, &mut writer, &method, None, None)?;
    writer.flush()?;
    println!("{}", fs::metadata(output)?.len());
    Ok(())
}

fn zpaq_unpack(
    input: &str,
    output: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let reader = BufReader::new(File::open(input)?);
    let mut writer = BufWriter::new(File::create(output)?);
    zpaq_rs::decompress_stream(reader, &mut writer)?;
    writer.flush()?;
    println!("{}", fs::metadata(output)?.len());
    Ok(())
}
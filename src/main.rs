use std::io::{self, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use osmium::{Format, Options};

/// Like `println!`, which aborts the program when the output can't be written.
macro_rules! say {
    ($($arg:tt)*) => { print_line(&format!($($arg)*))? };
}

/// Like `eprint!`, but messages that nobody can read any more don't stop the work.
macro_rules! note {
    ($($arg:tt)*) => { { let _ = write!(io::stderr(), $($arg)*); } };
}

/// Writes a line to standard output. A reader that has seen enough, like `head`, is no error.
fn print_line(line: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(format!("standard output: {e}")),
        _ => Ok(()),
    }
}

const USAGE: &str = "usage:
  osmium c <input> <output> [options]   compress ('-' for stdin/stdout uses v3 streaming)
  osmium d <input> <output> [options]   decompress ('-' for stdin/stdout)
  osmium t <input> [options]            compress, decompress in memory, verify, report
  osmium i <archive> [--json]           inspect archive headers and blocks without decoding
  osmium v <archive> [options]          verify archive integrity (v3: CRC-32C and SHA-256)
  osmium a <input> [options]            entropy & per-stage predictor diagnostics

options:
  --v2                    write legacy OSM v2 format (default for plain 'c'/'t' with no v3 flags)
  --v3                    write framed OSM v3 format (CRC-32C + SHA-256)
  -l, --level <0..7>      memory preset (0=auto, 1=~7 MiB .. 7=~9 GiB; implies --v3)
  --table-bits <12..23>   explicit context table exponent (implies --v3)
  -b, --block-size <size> block size, e.g. 256K, 1M, 4M (implies --v3)
  -j, --threads <n>       worker threads for multi-block v3 (0=auto)
  -x, --transform         reversible UTF-8/case/markup preprocessor (implies --v3)
  --json                  emit machine-readable JSON summary to stdout
  -V, --version           print version
  -h, --help              print this help";

fn parse_size(s: &str) -> Result<usize, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty size value".into());
    }
    let (num_part, mult) = match s.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1024usize),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1usize),
    };
    let n: usize = num_part
        .parse()
        .map_err(|_| format!("invalid size '{s}'"))?;
    n.checked_mul(mult)
        .ok_or_else(|| format!("size overflow '{s}'"))
}

struct ParsedFlags {
    positional: Vec<String>,
    options: Options,
    explicit_v2: bool,
    json: bool,
}

fn parse_flags(args: &[String]) -> Result<ParsedFlags, String> {
    let mut positional = Vec::new();
    let mut options = Options::default();
    let mut explicit_v2 = false;
    let mut explicit_v3 = false;
    let mut json = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--v2" => {
                explicit_v2 = true;
                options.format = Format::V2;
            }
            "--v3" => {
                explicit_v3 = true;
                options.format = Format::V3;
            }
            "-x" | "--transform" => {
                explicit_v3 = true;
                options.text_transform = true;
            }
            "--json" => json = true,
            "-l" | "--level" => {
                i += 1;
                let v = args.get(i).ok_or("--level requires a value (0..7)")?;
                options.level = v.parse().map_err(|_| format!("invalid level '{v}'"))?;
                explicit_v3 = true;
            }
            "--table-bits" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--table-bits requires a value (12..23)")?;
                options.table_bits =
                    Some(v.parse().map_err(|_| format!("invalid table-bits '{v}'"))?);
                explicit_v3 = true;
            }
            "-b" | "--block-size" => {
                i += 1;
                let v = args.get(i).ok_or("--block-size requires a value")?;
                options.block_size = parse_size(v)?;
                explicit_v3 = true;
            }
            "-j" | "--threads" => {
                i += 1;
                let v = args.get(i).ok_or("--threads requires a value")?;
                options.threads = v.parse().map_err(|_| format!("invalid threads '{v}'"))?;
            }
            arg if arg.starts_with('-') && arg != "-" => {
                return Err(format!("unknown option '{arg}'\n{USAGE}"));
            }
            arg => positional.push(arg.to_string()),
        }
        i += 1;
    }

    if explicit_v2 && explicit_v3 {
        return Err("cannot combine --v2 with v3-only options".into());
    }
    // Preserve v0.2.0 default format when no v3 flags were given.
    if !explicit_v3 {
        options.format = Format::V2;
    }

    Ok(ParsedFlags {
        positional,
        options,
        explicit_v2,
        json,
    })
}

/// A result on its way to `target`. The data goes to a file next to it, which takes the
/// target's name in [`OutputFile::commit`] once everything has been written. A failure
/// leaves an existing target as it was, and no partial result under its name.
struct OutputFile {
    file: std::fs::File,
    target: PathBuf,
    /// `None` when writing straight to something that is not a regular file, like a device.
    temp: Option<PathBuf>,
}

impl OutputFile {
    fn create(path: &str) -> Result<Self, String> {
        let fail = |e: io::Error| format!("{path}: {e}");
        // Follow links, so that the file they name is replaced and not the link.
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let existing = std::fs::metadata(&target).ok();
        if existing.as_ref().is_some_and(|m| !m.is_file()) {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .map_err(fail)?;
            return Ok(OutputFile {
                file,
                target,
                temp: None,
            });
        }
        if existing
            .as_ref()
            .is_some_and(|m| m.permissions().readonly())
        {
            return Err(format!("{path}: the file is read-only"));
        }
        let mut name = std::ffi::OsString::from(".");
        name.push(
            target
                .file_name()
                .ok_or(format!("{path}: not a file name"))?,
        );
        name.push(format!(".{}.tmp", std::process::id()));
        let temp = target.with_file_name(name);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(fail)?;
        let output = OutputFile {
            file,
            target,
            temp: Some(temp),
        };
        if let Some(meta) = existing {
            output
                .file
                .set_permissions(meta.permissions())
                .map_err(fail)?;
        }
        Ok(output)
    }

    fn commit(mut self) -> Result<(), String> {
        if let Some(temp) = &self.temp {
            // The data has to be on the disk before it replaces anything.
            self.file
                .sync_all()
                .and_then(|()| std::fs::rename(temp, &self.target))
                .map_err(|e| format!("{}: {e}", self.target.display()))?;
            self.temp = None;
        }
        Ok(())
    }
}

impl Drop for OutputFile {
    fn drop(&mut self) {
        if let Some(temp) = &self.temp {
            let _ = std::fs::remove_file(temp);
        }
    }
}

fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let mut out = OutputFile::create(path)?;
    out.file
        .write_all(data)
        .map_err(|e| format!("{path}: {e}"))?;
    out.commit()
}

/// Refuses to replace the input with the result, which would destroy the only copy.
fn check_distinct(input: &str, output: &str) -> Result<(), String> {
    let (Ok(a), Ok(b)) = (std::fs::canonicalize(input), std::fs::canonicalize(output)) else {
        return Ok(());
    };
    if a == b && a.is_file() {
        return Err(format!("{input} and {output} are the same file"));
    }
    Ok(())
}

fn progress(total: usize, t0: Instant, quiet: bool) -> impl FnMut(usize) {
    move |done| {
        if !quiet && total > (16 << 20) && done > 0 {
            let s = t0.elapsed().as_secs_f64();
            if s > 0.0 {
                note!(
                    "\r  {:5.1}%  {:6.2} MB/s",
                    100.0 * done as f64 / total as f64,
                    done as f64 / s / 1e6
                );
            }
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(USAGE.into());
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            say!("{USAGE}");
            return Ok(());
        }
        "-V" | "--version" | "version" => {
            say!("osmium {}", osmium::VERSION);
            return Ok(());
        }
        _ => {}
    }

    let cmd = args[0].as_str();
    let parsed = parse_flags(&args[1..])?;
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));

    match (cmd, parsed.positional.as_slice()) {
        ("c", [i, o]) => {
            check_distinct(i, o)?;
            let streaming = i == "-" || o == "-";
            let t0 = Instant::now();
            if streaming {
                if parsed.explicit_v2 {
                    return Err("streaming via stdin/stdout requires OSM v3 (omit --v2)".into());
                }
                let mut opts = parsed.options.clone();
                opts.format = Format::V3;
                let stdin = io::stdin();
                let stdout = io::stdout();
                let stats = match (i.as_str(), o.as_str()) {
                    ("-", "-") => osmium::compress_stream(
                        BufReader::new(stdin.lock()),
                        BufWriter::new(stdout.lock()),
                        &opts,
                        |_| {},
                    ),
                    ("-", path) => {
                        let f = OutputFile::create(path)?;
                        let stats = osmium::compress_stream(
                            BufReader::new(stdin.lock()),
                            BufWriter::new(&f.file),
                            &opts,
                            |_| {},
                        );
                        if stats.is_ok() {
                            f.commit()?;
                        }
                        stats
                    }
                    (path, "-") => {
                        let f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
                        osmium::compress_stream(
                            BufReader::new(f),
                            BufWriter::new(stdout.lock()),
                            &opts,
                            |_| {},
                        )
                    }
                    _ => unreachable!(),
                }
                .map_err(|e| e.to_string())?;
                let secs = t0.elapsed().as_secs_f64();
                if parsed.json && o != "-" {
                    let sha = stats
                        .sha256
                        .map(|d| format!("\"{}\"", osmium::checksum::hex_digest(&d)))
                        .unwrap_or_else(|| "null".into());
                    say!(
                        "{{\"command\":\"compress\",\"format\":\"OSM3\",\"input_bytes\":{},\"output_bytes\":{},\"blocks\":{},\"seconds\":{secs:.4},\"sha256\":{sha}}}",
                        stats.input_bytes, stats.output_bytes, stats.blocks
                    );
                } else {
                    report(
                        stats.input_bytes as usize,
                        stats.output_bytes as usize,
                        secs,
                        "compressed",
                    );
                }
            } else {
                let data = read(i)?;
                let out = osmium::compress_with_options(
                    &data,
                    &parsed.options,
                    progress(data.len(), t0, parsed.json),
                )
                .map_err(|e| e.to_string())?;
                write_file(o, &out)?;
                let secs = t0.elapsed().as_secs_f64();
                if parsed.json {
                    let info = osmium::inspect(&out).map_err(|e| e.to_string())?;
                    say!(
                        "{{\"command\":\"compress\",\"seconds\":{secs:.4},\"archive\":{}}}",
                        info.to_json()
                    );
                } else {
                    report(data.len(), out.len(), secs, "compressed");
                }
            }
        }
        ("d", [i, o]) => {
            check_distinct(i, o)?;
            let streaming = i == "-" || o == "-";
            let t0 = Instant::now();
            if streaming {
                let stdin = io::stdin();
                let stdout = io::stdout();
                let stats = match (i.as_str(), o.as_str()) {
                    ("-", "-") => osmium::decompress_stream(
                        BufReader::new(stdin.lock()),
                        BufWriter::new(stdout.lock()),
                        |_| {},
                    ),
                    ("-", path) => {
                        let f = OutputFile::create(path)?;
                        let stats = osmium::decompress_stream(
                            BufReader::new(stdin.lock()),
                            BufWriter::new(&f.file),
                            |_| {},
                        );
                        if stats.is_ok() {
                            f.commit()?;
                        }
                        stats
                    }
                    (path, "-") => {
                        let f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
                        osmium::decompress_stream(
                            BufReader::new(f),
                            BufWriter::new(stdout.lock()),
                            |_| {},
                        )
                    }
                    _ => unreachable!(),
                }
                .map_err(|e| format!("{i}: {e}"))?;
                let secs = t0.elapsed().as_secs_f64();
                if parsed.json && o != "-" {
                    say!(
                        "{{\"command\":\"decompress\",\"input_bytes\":{},\"output_bytes\":{},\"blocks\":{},\"seconds\":{secs:.4}}}",
                        stats.input_bytes, stats.output_bytes, stats.blocks
                    );
                } else {
                    note!(
                        "\rdecompressed {} -> {} bytes in {:.1} s\n",
                        stats.input_bytes,
                        stats.output_bytes,
                        secs
                    );
                }
            } else {
                let data = read(i)?;
                let total = osmium::inspect(&data).map_or(0, |info| info.original_len);
                let out = osmium::decompress_with_threads(
                    &data,
                    parsed.options.threads,
                    progress(total as usize, t0, parsed.json),
                )
                .map_err(|e| format!("{i}: {e}"))?;
                write_file(o, &out)?;
                let secs = t0.elapsed().as_secs_f64();
                if parsed.json {
                    say!(
                        "{{\"command\":\"decompress\",\"input_bytes\":{},\"output_bytes\":{},\"seconds\":{secs:.4}}}",
                        data.len(),
                        out.len()
                    );
                } else {
                    note!(
                        "\rdecompressed {} -> {} bytes in {:.1} s\n",
                        data.len(),
                        out.len(),
                        secs
                    );
                }
            }
        }
        ("t", [i]) => {
            let data = read(i)?;
            let t0 = Instant::now();
            let out = osmium::compress_with_options(
                &data,
                &parsed.options,
                progress(data.len(), t0, parsed.json),
            )
            .map_err(|e| e.to_string())?;
            let c_secs = t0.elapsed().as_secs_f64();
            if !parsed.json {
                report(data.len(), out.len(), c_secs, "compressed");
            }
            let t1 = Instant::now();
            let back = osmium::decompress_with_threads(
                &out,
                parsed.options.threads,
                progress(data.len(), t1, parsed.json),
            )
            .map_err(|e| e.to_string())?;
            let d_secs = t1.elapsed().as_secs_f64();
            if back != data {
                return Err("ROUND TRIP FAILED: decompressed data differs".into());
            }
            if parsed.json {
                let mut info = osmium::inspect(&out).map_err(|e| e.to_string())?;
                info.verified = true;
                say!(
                    "{{\"command\":\"test\",\"roundtrip_ok\":true,\"compress_seconds\":{c_secs:.4},\"decompress_seconds\":{d_secs:.4},\"archive\":{}}}",
                    info.to_json()
                );
            } else {
                note!("\rround trip OK, decompressed in {:.1} s\n", d_secs);
            }
        }
        ("i" | "info", [archive]) => {
            let data = read(archive)?;
            let info = osmium::inspect(&data).map_err(|e| format!("{archive}: {e}"))?;
            if parsed.json {
                say!("{}", info.to_json());
            } else {
                let fmt = match info.format {
                    Format::V2 => "OSM v2",
                    Format::V3 => "OSM v3",
                };
                say!("format:       {fmt}");
                say!("original:     {} bytes", info.original_len);
                say!(
                    "compressed:   {} bytes ({:.4} bits/byte, ratio {:.3})",
                    info.compressed_len,
                    info.bits_per_byte(),
                    info.ratio()
                );
                say!("table_bits:   {}", info.table_bits);
                if info.format == Format::V3 {
                    say!("transform:    {}", info.text_transform);
                    say!("block_size:   {}", info.block_size);
                    say!("blocks:       {}", info.blocks.len());
                    if let Some(d) = &info.sha256 {
                        say!("sha256:       {}", osmium::checksum::hex_digest(d));
                    }
                }
            }
        }
        ("v" | "verify", [archive]) => {
            let data = read(archive)?;
            let t0 = Instant::now();
            let info = osmium::verify(&data, parsed.options.threads)
                .map_err(|e| format!("{archive}: {e}"))?;
            let secs = t0.elapsed().as_secs_f64();
            if parsed.json {
                say!(
                    "{{\"command\":\"verify\",\"ok\":true,\"seconds\":{secs:.4},\"archive\":{}}}",
                    info.to_json()
                );
            } else {
                let fmt = match info.format {
                    Format::V2 => "OSM v2",
                    Format::V3 => "OSM v3",
                };
                note!(
                    "verified OK ({fmt}, {} -> {} bytes, {:.4} bits/byte) in {:.2} s\n",
                    info.original_len,
                    info.compressed_len,
                    info.bits_per_byte(),
                    secs
                );
            }
        }
        ("a" | "analyze", [input]) => {
            let data = read(input)?;
            let mut opts = parsed.options.clone();
            opts.format = Format::V3;
            let report = osmium::analyze(&data, &opts).map_err(|e| e.to_string())?;
            if parsed.json {
                say!("{}", report.to_json());
            } else {
                say!(
                    "input:        {} bytes (coded: {} bytes, transform: {}, table_bits: {})",
                    report.input_bytes,
                    report.coded_bytes,
                    report.text_transform,
                    report.table_bits
                );
                say!(
                    "entropy:      {:.4} bits/byte (order-0 Shannon) -> {:.4} bits/byte (coded, {} bytes)",
                    report.shannon_bpb, report.coded_bpb, report.compressed_bytes
                );
                let s = &report.stages;
                say!(
                    "mixers (bpb): m1={:.4} m2={:.4} m3={:.4} m4={:.4} -> mf={:.4}",
                    s.mixer1,
                    s.mixer2,
                    s.mixer3,
                    s.mixer4,
                    s.mixer_final
                );
                say!(
                    "sse (bpb):    a1={:.4} a2={:.4} a3={:.4} a4={:.4} ms={:.4} -> final={:.4}",
                    s.apm1,
                    s.apm2,
                    s.apm3,
                    s.apm4,
                    s.sse_mixer,
                    s.final_pred
                );
                say!(
                    "matches:      short={:.1}% (avg {:.1} B), long={:.1}% (avg {:.1} B)",
                    report.short_match_hit_rate * 100.0,
                    report.short_match_avg_len,
                    report.long_match_hit_rate * 100.0,
                    report.long_match_avg_len
                );
                let rates: String = report
                    .context_hit_rates
                    .iter()
                    .map(|(name, rate)| format!(" {name}={:.0}%", rate * 100.0))
                    .collect();
                say!("ctx hit rate:{rates}");
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn report(n: usize, m: usize, secs: f64, what: &str) {
    let bpc = if n == 0 {
        0.0
    } else {
        m as f64 * 8.0 / n as f64
    };
    let mb_s = if secs > 0.0 {
        n as f64 / secs / 1e6
    } else {
        0.0
    };
    note!(
        "\r{what} {n} -> {m} bytes ({bpc:.4} bits/byte, ratio {:.3}) in {secs:.1} s ({mb_s:.2} MB/s)\n",
        n as f64 / m.max(1) as f64
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            note!("{e}\n");
            ExitCode::FAILURE
        }
    }
}

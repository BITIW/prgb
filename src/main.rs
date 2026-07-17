use std::env;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::hint::black_box;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use image::{ColorType, ImageReader, RgbImage, imageops::FilterType};
use prgb::{ByteSink, Prgb, encode_rgb8};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = r#"PRGB — Planar RGB8 converter and terminal viewer

Usage:
  prgb encode <INPUT> [OUTPUT.prgb] [-v]
  prgb decode <INPUT.prgb> [OUTPUT.png] [-v]
  prgb view   <INPUT.prgb> [--width COLUMNS] [-v]
  prgb info   <INPUT.prgb> [-v]
  prgb bench  [--size WIDTHxHEIGHT] [--seconds N]
  prgb help

Commands:
  encode    Open a supported image and write canonical PRGB
  decode    Validate PRGB and write an image selected by output extension
  view      Render PRGB with 24-bit ANSI color in the terminal
  info      Validate PRGB and print dimensions and channel statistics
  bench     Measure this host's peak and sustained PRGB codec throughput

Options:
  -v, --verbose    Detailed timings, sizes, ratios, and throughput
  --width N        Viewer width (default: $COLUMNS, terminal query, or 80)
  --size WxH       Benchmark raster size (default: 1920x1080)
  --seconds N      Benchmark time per stage (default: 1.0)
  -h, --help       Show this help
  -V, --version    Show the version

Examples:
  prgb encode photo.png photo.prgb -v
  prgb view photo.prgb --width 100
  prgb decode photo.prgb restored.png -v
  prgb bench
"#;

type AppResult<T = ()> = Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prgb: error: {error}");
            eprintln!("Try 'prgb help' for usage.");
            ExitCode::from(2)
        }
    }
}

fn run() -> AppResult {
    match parse_args(env::args().skip(1).collect())? {
        Command::Help => print!("{HELP}"),
        Command::Version => println!("prgb {VERSION}"),
        Command::Encode { input, output, log } => encode(&input, &output, log)?,
        Command::Decode { input, output, log } => decode(&input, &output, log)?,
        Command::View { input, width, log } => view(&input, width, log)?,
        Command::Info { input, log } => info(&input, log)?,
        Command::Bench { config, log } => bench(config, log)?,
    }
    Ok(())
}

#[derive(Debug)]
enum Command {
    Help,
    Version,
    Encode {
        input: PathBuf,
        output: PathBuf,
        log: Verbose,
    },
    Decode {
        input: PathBuf,
        output: PathBuf,
        log: Verbose,
    },
    View {
        input: PathBuf,
        width: Option<usize>,
        log: Verbose,
    },
    Info {
        input: PathBuf,
        log: Verbose,
    },
    Bench {
        config: BenchConfig,
        log: Verbose,
    },
}

fn parse_args(mut args: Vec<String>) -> AppResult<Command> {
    if args.is_empty() {
        return Ok(Command::Help);
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Ok(Command::Help);
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        return Ok(Command::Version);
    }

    let verbose = args.iter().any(|arg| arg == "-v" || arg == "--verbose");
    args.retain(|arg| arg != "-v" && arg != "--verbose");
    let log = Verbose(verbose);
    let command = args.remove(0);

    match command.as_str() {
        "encode" => {
            reject_options(&args, &[])?;
            require_arity("encode", &args, 1, 2)?;
            let input = PathBuf::from(&args[0]);
            let output = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| input.with_extension("prgb"));
            ensure_distinct(&input, &output)?;
            Ok(Command::Encode { input, output, log })
        }
        "decode" => {
            reject_options(&args, &[])?;
            require_arity("decode", &args, 1, 2)?;
            let input = PathBuf::from(&args[0]);
            let output = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| input.with_extension("png"));
            ensure_distinct(&input, &output)?;
            Ok(Command::Decode { input, output, log })
        }
        "view" => {
            let (positionals, width) = parse_view_args(&args)?;
            require_arity("view", &positionals, 1, 1)?;
            Ok(Command::View {
                input: PathBuf::from(&positionals[0]),
                width,
                log,
            })
        }
        "info" => {
            reject_options(&args, &[])?;
            require_arity("info", &args, 1, 1)?;
            Ok(Command::Info {
                input: PathBuf::from(&args[0]),
                log,
            })
        }
        "bench" => {
            let config = parse_bench_args(&args)?;
            // Bench is diagnostic by nature, so verbose is enabled by default.
            Ok(Command::Bench {
                config,
                log: Verbose(true),
            })
        }
        "help" => Ok(Command::Help),
        other => Err(invalid(format!("unknown command '{other}'"))),
    }
}

#[derive(Clone, Copy, Debug)]
struct BenchConfig {
    width: usize,
    height: usize,
    stage_duration: Duration,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            stage_duration: Duration::from_secs(1),
        }
    }
}

fn parse_bench_args(args: &[String]) -> AppResult<BenchConfig> {
    let mut config = BenchConfig::default();
    let mut cursor = 0;
    while cursor < args.len() {
        let (option, inline_value) = args[cursor]
            .split_once('=')
            .map_or((args[cursor].as_str(), None), |(option, value)| {
                (option, Some(value))
            });
        match option {
            "--size" => {
                let value = option_value(args, &mut cursor, inline_value, "--size")?;
                (config.width, config.height) = parse_dimensions(value)?;
            }
            "--seconds" => {
                let value = option_value(args, &mut cursor, inline_value, "--seconds")?;
                config.stage_duration = parse_bench_duration(value)?;
            }
            arg if arg.starts_with('-') => {
                return Err(invalid(format!("unknown benchmark option '{arg}'")));
            }
            arg => return Err(invalid(format!("unexpected benchmark argument '{arg}'"))),
        }
        cursor += 1;
    }
    Ok(config)
}

fn option_value<'a>(
    args: &'a [String],
    cursor: &mut usize,
    inline: Option<&'a str>,
    option: &str,
) -> AppResult<&'a str> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(invalid(format!("{option} requires a value")));
        }
        return Ok(value);
    }
    *cursor += 1;
    args.get(*cursor)
        .map(String::as_str)
        .ok_or_else(|| invalid(format!("{option} requires a value")))
}

fn parse_dimensions(value: &str) -> AppResult<(usize, usize)> {
    let (width, height) = value.split_once(['x', 'X', '×']).ok_or_else(|| {
        invalid(format!(
            "invalid benchmark size '{value}'; expected WIDTHxHEIGHT"
        ))
    })?;
    let width = width
        .parse::<usize>()
        .map_err(|_| invalid(format!("invalid benchmark width '{width}'")))?;
    let height = height
        .parse::<usize>()
        .map_err(|_| invalid(format!("invalid benchmark height '{height}'")))?;
    if width == 0 || height == 0 {
        return Err(invalid("benchmark dimensions must be greater than zero"));
    }
    let raw_len = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| invalid("benchmark raster size overflows usize"))?;
    const MAX_BENCH_RAW_BYTES: usize = 128 * 1024 * 1024;
    if raw_len > MAX_BENCH_RAW_BYTES {
        return Err(invalid(format!(
            "benchmark raster is {}; maximum is {}",
            human_bytes(raw_len as u64),
            human_bytes(MAX_BENCH_RAW_BYTES as u64)
        )));
    }
    Ok((width, height))
}

fn parse_bench_duration(value: &str) -> AppResult<Duration> {
    let seconds = value
        .parse::<f64>()
        .map_err(|_| invalid(format!("invalid benchmark duration '{value}'")))?;
    if !seconds.is_finite() || !(0.01..=300.0).contains(&seconds) {
        return Err(invalid(
            "benchmark duration must be a finite value from 0.01 to 300 seconds",
        ));
    }
    Ok(Duration::from_secs_f64(seconds))
}

fn parse_view_args(args: &[String]) -> AppResult<(Vec<String>, Option<usize>)> {
    let mut positionals = Vec::new();
    let mut width = None;
    let mut cursor = 0;
    while cursor < args.len() {
        match args[cursor].as_str() {
            "--width" => {
                let value = args
                    .get(cursor + 1)
                    .ok_or_else(|| invalid("--width requires a positive integer"))?;
                width = Some(parse_positive_width(value)?);
                cursor += 2;
            }
            arg if arg.starts_with("--width=") => {
                width = Some(parse_positive_width(&arg["--width=".len()..])?);
                cursor += 1;
            }
            arg if arg.starts_with('-') => {
                return Err(invalid(format!("unknown option '{arg}'")));
            }
            _ => {
                positionals.push(args[cursor].clone());
                cursor += 1;
            }
        }
    }
    Ok((positionals, width))
}

fn parse_positive_width(value: &str) -> AppResult<usize> {
    let width = value
        .parse::<usize>()
        .map_err(|_| invalid(format!("invalid viewer width '{value}'")))?;
    if width == 0 {
        return Err(invalid("viewer width must be greater than zero"));
    }
    Ok(width)
}

fn reject_options(args: &[String], allowed: &[&str]) -> AppResult {
    if let Some(arg) = args
        .iter()
        .find(|arg| arg.starts_with('-') && !allowed.contains(&arg.as_str()))
    {
        return Err(invalid(format!("unknown option '{arg}'")));
    }
    Ok(())
}

fn require_arity(command: &str, args: &[String], min: usize, max: usize) -> AppResult {
    if !(min..=max).contains(&args.len()) {
        return Err(invalid(format!(
            "command '{command}' expects {} argument{}",
            if min == max {
                min.to_string()
            } else {
                format!("{min} or {max}")
            },
            if max == 1 { "" } else { "s" }
        )));
    }
    Ok(())
}

fn ensure_distinct(input: &Path, output: &Path) -> AppResult {
    if input == output {
        return Err(invalid("input and output paths must be different"));
    }
    Ok(())
}

fn encode(input: &Path, output: &Path, log: Verbose) -> AppResult {
    let total_start = Instant::now();
    log.heading(
        "encode",
        format_args!("PRGB {VERSION}; compact byte-stuffed binary wire format"),
    );
    log.path("open", "input", input);
    let source_size = fs::metadata(input)?.len();
    log.size("open", "source file", source_size);

    let open_start = Instant::now();
    let reader = ImageReader::open(input)?.with_guessed_format()?;
    let guessed_format = reader.format();
    let image = reader.decode()?;
    let open_elapsed = open_start.elapsed();
    log.value(
        "open",
        "detected format",
        format_args!("{guessed_format:?}"),
    );
    log.value("open", "source color", format_args!("{:?}", image.color()));
    log.value(
        "open",
        "dimensions",
        format_args!("{} x {} px", image.width(), image.height()),
    );
    log.duration("open", "decode time", open_elapsed);
    log.throughput("open", "file throughput", source_size, open_elapsed);

    let convert_start = Instant::now();
    let rgb = image.into_rgb8();
    let convert_elapsed = convert_start.elapsed();
    let width = usize::try_from(rgb.width()).map_err(|_| invalid("image width is too large"))?;
    let height = usize::try_from(rgb.height()).map_err(|_| invalid("image height is too large"))?;
    let raw_size = u64::try_from(rgb.as_raw().len()).unwrap_or(u64::MAX);
    log.duration("convert", "RGB8 conversion", convert_elapsed);
    log.size("convert", "interleaved RGB8", raw_size);
    log.value(
        "convert",
        "alpha handling",
        format_args!("discarded by RGB8 conversion"),
    );

    log.path("encode", "output", output);
    let encode_start = Instant::now();
    let file = File::create(output)?;
    let mut sink = IoSink::new(BufWriter::new(file));
    encode_rgb8(width, height, rgb.as_raw(), &mut sink)?;
    sink.flush()?;
    let encoded_size = sink.written();
    let encode_elapsed = encode_start.elapsed();

    log.value(
        "encode",
        "layout",
        format_args!("{} RGB groups / {} channel rows", height, height * 3),
    );
    log.value(
        "encode",
        "terminators",
        format_args!("{} EOL (0xfe 0x01), 1 EOF (physical)", height * 3 - 1),
    );
    let eol_bytes = (height as u64 * 3 - 1) * 2;
    let escaped_values = encoded_size.saturating_sub(raw_size.saturating_add(eol_bytes));
    log.value(
        "encode",
        "byte stuffing",
        format_args!("{escaped_values} escaped value(s) 0xfe; marker 0xfe 0x00"),
    );
    log.size(
        "encode",
        "wire overhead",
        eol_bytes.saturating_add(escaped_values),
    );
    log.size("encode", "PRGB file", encoded_size);
    log.duration("encode", "encode + write", encode_elapsed);
    log.throughput("encode", "raw throughput", raw_size, encode_elapsed);
    log.pixel_rate("encode", width, height, encode_elapsed);
    log.ratio("encode", "PRGB / source", encoded_size, source_size);
    log.ratio("encode", "PRGB / raw RGB8", encoded_size, raw_size);
    log.duration("total", "wall time", total_start.elapsed());

    println!(
        "encoded {}x{} ({} pixels) -> {} ({})",
        width,
        height,
        width.saturating_mul(height),
        output.display(),
        human_bytes(encoded_size)
    );
    Ok(())
}

fn decode(input: &Path, output: &Path, log: Verbose) -> AppResult {
    let total_start = Instant::now();
    log.heading("decode", format_args!("PRGB {VERSION}; strict validation"));
    log.path("open", "input", input);

    let read_start = Instant::now();
    let encoded = fs::read(input)?;
    let read_elapsed = read_start.elapsed();
    let encoded_size = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
    log.size("open", "PRGB file", encoded_size);
    log.duration("open", "read time", read_elapsed);
    log.throughput("open", "read throughput", encoded_size, read_elapsed);

    let parse_start = Instant::now();
    let prgb = Prgb::parse(&encoded)?;
    let parse_elapsed = parse_start.elapsed();
    log.value(
        "parse",
        "dimensions",
        format_args!("{} x {} px", prgb.width(), prgb.height()),
    );
    log.value(
        "parse",
        "structure",
        format_args!(
            "{} pixels, {} channel rows, {} EOL",
            prgb.pixel_count(),
            prgb.height() * 3,
            prgb.height() * 3 - 1
        ),
    );
    let raw_size = u64::try_from(prgb.pixel_count().saturating_mul(3)).unwrap_or(u64::MAX);
    let eol_bytes = (prgb.height() as u64 * 3 - 1) * 2;
    let escaped_values = encoded_size.saturating_sub(raw_size.saturating_add(eol_bytes));
    log.size(
        "parse",
        "wire overhead",
        encoded_size.saturating_sub(raw_size),
    );
    log.value(
        "parse",
        "byte stuffing",
        format_args!("{escaped_values} escaped value(s) 0xfe, {eol_bytes} EOL bytes"),
    );
    log.value(
        "parse",
        "validation",
        format_args!("all channel rows valid and equal"),
    );
    log.value("parse", "input copy", format_args!("none (borrowed &[u8])"));
    log.duration("parse", "validation time", parse_elapsed);
    log.throughput(
        "parse",
        "validation throughput",
        encoded_size,
        parse_elapsed,
    );

    let raw_len = prgb
        .pixel_count()
        .checked_mul(3)
        .ok_or_else(|| invalid("decoded image size overflows usize"))?;
    let decode_start = Instant::now();
    let mut rgb = vec![0; raw_len];
    prgb.decode_into(&mut rgb)?;
    let decode_elapsed = decode_start.elapsed();
    let raw_size = u64::try_from(raw_len).unwrap_or(u64::MAX);
    log.size("decode", "RGB8 output buffer", raw_size);
    log.duration("decode", "planar decode", decode_elapsed);
    log.throughput("decode", "decode throughput", raw_size, decode_elapsed);
    log.pixel_rate("decode", prgb.width(), prgb.height(), decode_elapsed);

    let width = u32::try_from(prgb.width()).map_err(|_| invalid("width exceeds u32"))?;
    let height = u32::try_from(prgb.height()).map_err(|_| invalid("height exceeds u32"))?;
    log.path("save", "output", output);
    let save_start = Instant::now();
    image::save_buffer(output, &rgb, width, height, ColorType::Rgb8)?;
    let save_elapsed = save_start.elapsed();
    let output_size = fs::metadata(output)?.len();
    log.size("save", "output file", output_size);
    log.duration("save", "image encode + write", save_elapsed);
    log.throughput("save", "raw throughput", raw_size, save_elapsed);
    log.ratio("save", "output / PRGB", output_size, encoded_size);
    log.ratio("save", "output / raw RGB8", output_size, raw_size);
    log.duration("total", "wall time", total_start.elapsed());

    println!(
        "decoded {}x{} ({} pixels) -> {} ({})",
        width,
        height,
        u64::from(width) * u64::from(height),
        output.display(),
        human_bytes(output_size)
    );
    Ok(())
}

fn info(input: &Path, log: Verbose) -> AppResult {
    let total_start = Instant::now();
    log.heading("info", format_args!("strict PRGB inspection"));
    log.path("open", "input", input);

    let read_start = Instant::now();
    let data = fs::read(input)?;
    let read_elapsed = read_start.elapsed();
    let file_size = u64::try_from(data.len()).unwrap_or(u64::MAX);
    let parse_start = Instant::now();
    let image = Prgb::parse(&data)?;
    let parse_elapsed = parse_start.elapsed();

    let stats_start = Instant::now();
    let mut stats = [
        ChannelStats::new(),
        ChannelStats::new(),
        ChannelStats::new(),
    ];
    for pixel in image.pixels() {
        for (stat, value) in stats.iter_mut().zip(pixel.rgb) {
            stat.add(value);
        }
    }
    let stats_elapsed = stats_start.elapsed();
    let raw_size = image.pixel_count().saturating_mul(3) as u64;
    let eol_bytes = (image.height() as u64 * 3 - 1) * 2;
    let escaped_values = file_size.saturating_sub(raw_size.saturating_add(eol_bytes));

    println!("file:       {}", input.display());
    println!("format:     PRGB compact binary (RGB8 planar, byte-stuffed)");
    println!("dimensions: {} x {}", image.width(), image.height());
    println!("pixels:     {}", image.pixel_count());
    println!(
        "file size:  {} ({} bytes)",
        human_bytes(file_size),
        file_size
    );
    println!("raw RGB8:   {} ({} bytes)", human_bytes(raw_size), raw_size);
    println!("ratio:      {}", ratio_text(file_size, raw_size));
    println!(
        "overhead:   {}",
        human_bytes(file_size.saturating_sub(raw_size))
    );
    println!("escaped:    {escaped_values} value(s) 0xfe");
    println!("EOL bytes:  {eol_bytes}");
    for (name, stat) in ["R", "G", "B"].into_iter().zip(stats) {
        println!(
            "{name} channel: min {:3}, max {:3}, mean {:.3}",
            stat.min,
            stat.max,
            stat.mean(image.pixel_count())
        );
    }

    log.duration("open", "read time", read_elapsed);
    log.throughput("open", "read throughput", file_size, read_elapsed);
    log.duration("parse", "validation time", parse_elapsed);
    log.throughput("parse", "validation throughput", file_size, parse_elapsed);
    log.duration("stats", "statistics time", stats_elapsed);
    log.pixel_rate("stats", image.width(), image.height(), stats_elapsed);
    log.value(
        "memory",
        "encoded input",
        format_args!("{}", human_bytes(file_size)),
    );
    log.value(
        "memory",
        "pixel copy",
        format_args!("none; zero-copy iterator"),
    );
    log.duration("total", "wall time", total_start.elapsed());
    Ok(())
}

fn bench(config: BenchConfig, log: Verbose) -> AppResult {
    let total_start = Instant::now();
    let pixel_count = config
        .width
        .checked_mul(config.height)
        .ok_or_else(|| invalid("benchmark pixel count overflows usize"))?;
    let raw_len = pixel_count
        .checked_mul(3)
        .ok_or_else(|| invalid("benchmark RGB8 size overflows usize"))?;

    log.heading(
        "bench",
        format_args!("PRGB {VERSION}; single-threaded in-memory codec ceiling"),
    );
    log.value(
        "host",
        "platform",
        format_args!("{} / {}", env::consts::OS, env::consts::ARCH),
    );
    log.value(
        "host",
        "CPU",
        format_args!(
            "{}",
            host_cpu_name().unwrap_or_else(|| "unknown".to_owned())
        ),
    );
    log.value(
        "host",
        "logical CPUs",
        format_args!(
            "{} (benchmark uses one thread)",
            std::thread::available_parallelism().map_or(1, usize::from)
        ),
    );
    log.value(
        "host",
        "build",
        format_args!(
            "{}",
            if cfg!(debug_assertions) {
                "debug; use --release for meaningful maximums"
            } else {
                "release"
            }
        ),
    );
    log.value(
        "bench",
        "raster",
        format_args!("{} x {} px", config.width, config.height),
    );
    log.value(
        "bench",
        "time per stage",
        format_args!("{}", human_duration(config.stage_duration)),
    );
    log.value(
        "bench",
        "data pattern",
        format_args!("deterministic xorshift32; approximately uniform RGB8"),
    );

    let prepare_start = Instant::now();
    let mut rgb = allocate_zeroed(raw_len, "synthetic RGB8 benchmark raster")?;
    fill_benchmark_rgb(&mut rgb);
    let escaped_values = rgb.iter().filter(|&&value| value == prgb::ESCAPE).count();
    let eol_count = config
        .height
        .checked_mul(3)
        .and_then(|rows| rows.checked_sub(1))
        .ok_or_else(|| invalid("benchmark EOL count overflows usize"))?;
    let expected_encoded_len = raw_len
        .checked_add(escaped_values)
        .and_then(|size| size.checked_add(eol_count.checked_mul(2)?))
        .ok_or_else(|| invalid("benchmark PRGB size overflows usize"))?;
    let mut encoded_buffer = Vec::new();
    encoded_buffer
        .try_reserve_exact(expected_encoded_len)
        .map_err(|error| invalid(format!("cannot allocate encoded benchmark buffer: {error}")))?;
    let mut memory_sink = MemorySink(encoded_buffer);
    encode_rgb8(config.width, config.height, &rgb, &mut memory_sink)?;
    let encoded = memory_sink.0;
    if encoded.len() != expected_encoded_len {
        return Err(invalid("internal encoded-size calculation mismatch"));
    }
    let parsed = Prgb::parse(&encoded)?;
    let mut decoded = allocate_zeroed(raw_len, "decoded benchmark raster")?;
    parsed.decode_into(&mut decoded)?;
    if decoded != rgb {
        return Err(invalid("benchmark round-trip verification failed"));
    }
    let prepare_elapsed = prepare_start.elapsed();

    let raw_bytes = u64::try_from(raw_len).unwrap_or(u64::MAX);
    let encoded_bytes = u64::try_from(encoded.len()).unwrap_or(u64::MAX);
    log.size("bench", "raw RGB8", raw_bytes);
    log.size("bench", "encoded PRGB", encoded_bytes);
    log.ratio("bench", "PRGB / raw RGB8", encoded_bytes, raw_bytes);
    log.value(
        "bench",
        "byte stuffing",
        format_args!(
            "{escaped_values} escaped value(s) 0xfe, {} EOL bytes",
            eol_count * 2
        ),
    );
    log.size(
        "memory",
        "working set",
        raw_bytes.saturating_mul(2).saturating_add(encoded_bytes),
    );
    log.duration("bench", "prepare + verified round-trip", prepare_elapsed);

    log.heading("bench", format_args!("warming and measuring encode"));
    let encode_result = measure_benchmark(config.stage_duration, || {
        let mut sink = NullSink::default();
        encode_rgb8(config.width, config.height, black_box(&rgb), &mut sink)
            .expect("prevalidated benchmark encode must succeed");
        black_box(sink.written);
    });

    log.heading("bench", format_args!("warming and measuring validation"));
    let validate_result = measure_benchmark(config.stage_duration, || {
        let image = Prgb::parse(black_box(&encoded))
            .expect("prevalidated benchmark PRGB must remain valid");
        black_box(image);
    });

    log.heading("bench", format_args!("warming and measuring planar decode"));
    let decode_result = measure_benchmark(config.stage_duration, || {
        parsed
            .decode_into(black_box(&mut decoded))
            .expect("prevalidated benchmark decode must succeed");
        black_box(&decoded);
    });

    log.heading(
        "bench",
        format_args!("warming and measuring validate + decode"),
    );
    let full_decode_result = measure_benchmark(config.stage_duration, || {
        let image = Prgb::parse(black_box(&encoded))
            .expect("prevalidated benchmark PRGB must remain valid");
        image
            .decode_into(black_box(&mut decoded))
            .expect("prevalidated benchmark decode must succeed");
        black_box(&decoded);
    });

    println!("PRGB host benchmark (single thread, memory only)");
    println!(
        "raster: {}x{}, {} pixels, raw {}, encoded {}",
        config.width,
        config.height,
        pixel_count,
        human_bytes(raw_bytes),
        human_bytes(encoded_bytes)
    );
    println!(
        "{:<16} {:>14} {:>14} {:>14} {:>10}",
        "stage", "sustained", "peak", "sust. pixels", "runs"
    );
    print_benchmark_row("encode", encode_result, raw_bytes, pixel_count);
    print_benchmark_row("validate", validate_result, encoded_bytes, pixel_count);
    print_benchmark_row("decode", decode_result, raw_bytes, pixel_count);
    print_benchmark_row(
        "validate+decode",
        full_decode_result,
        raw_bytes,
        pixel_count,
    );
    println!("I/O and external image codecs are intentionally excluded.");

    log.duration("total", "wall time", total_start.elapsed());
    Ok(())
}

fn allocate_zeroed(len: usize, name: &str) -> AppResult<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|error| invalid(format!("cannot allocate {name} ({len} bytes): {error}")))?;
    buffer.resize(len, 0);
    Ok(buffer)
}

fn fill_benchmark_rgb(rgb: &mut [u8]) {
    let mut state = 0x6d2b_79f5_u32;
    for value in rgb {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *value = state as u8;
    }
}

#[derive(Clone, Copy, Debug)]
struct BenchmarkMeasurement {
    iterations: u64,
    elapsed: Duration,
    best: Duration,
}

fn measure_benchmark(mut target: Duration, mut operation: impl FnMut()) -> BenchmarkMeasurement {
    // Warm caches and branch predictors before starting the clock.
    operation();
    operation();

    if target.is_zero() {
        target = Duration::from_millis(10);
    }
    let started = Instant::now();
    let mut iterations = 0_u64;
    let mut best = Duration::MAX;
    loop {
        let iteration_started = Instant::now();
        operation();
        best = best.min(iteration_started.elapsed());
        iterations += 1;
        if started.elapsed() >= target {
            break;
        }
    }
    BenchmarkMeasurement {
        iterations,
        elapsed: started.elapsed(),
        best,
    }
}

fn print_benchmark_row(
    name: &str,
    measurement: BenchmarkMeasurement,
    bytes_per_iteration: u64,
    pixels_per_iteration: usize,
) {
    let sustained_mib = throughput_mib(
        bytes_per_iteration.saturating_mul(measurement.iterations),
        measurement.elapsed,
    );
    let peak_mib = throughput_mib(bytes_per_iteration, measurement.best);
    let sustained_mpix = rate_per_second(
        pixels_per_iteration as f64 * measurement.iterations as f64 / 1_000_000.0,
        measurement.elapsed,
    );
    println!(
        "{name:<16} {sustained_mib:>10.2} MiB/s {peak_mib:>10.2} MiB/s \
         {sustained_mpix:>10.2} MP/s {:>10}",
        measurement.iterations
    );
}

fn throughput_mib(bytes: u64, duration: Duration) -> f64 {
    rate_per_second(bytes as f64 / 1_048_576.0, duration)
}

fn rate_per_second(units: f64, duration: Duration) -> f64 {
    let seconds = duration.as_secs_f64();
    if seconds > 0.0 {
        units / seconds
    } else {
        f64::INFINITY
    }
}

fn host_cpu_name() -> Option<String> {
    let cpu_info = fs::read_to_string("/proc/cpuinfo").ok()?;
    cpu_info.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == "model name").then(|| value.trim().to_owned())
    })
}

fn view(input: &Path, requested_width: Option<usize>, log: Verbose) -> AppResult {
    let total_start = Instant::now();
    log.heading(
        "view",
        format_args!("24-bit ANSI terminal renderer with Lanczos3 resampling"),
    );
    log.path("open", "input", input);
    let stdout_is_terminal = io::stdout().is_terminal();
    log.value(
        "terminal",
        "stdout",
        format_args!(
            "{}",
            if stdout_is_terminal {
                "TTY"
            } else {
                "not a TTY"
            }
        ),
    );

    let read_start = Instant::now();
    let data = fs::read(input)?;
    let read_elapsed = read_start.elapsed();
    let file_size = u64::try_from(data.len()).unwrap_or(u64::MAX);
    let parse_start = Instant::now();
    let prgb = Prgb::parse(&data)?;
    let parse_elapsed = parse_start.elapsed();
    let raw_len = prgb
        .pixel_count()
        .checked_mul(3)
        .ok_or_else(|| invalid("decoded image size overflows usize"))?;
    let decode_start = Instant::now();
    let mut rgb = vec![0; raw_len];
    prgb.decode_into(&mut rgb)?;
    let decode_elapsed = decode_start.elapsed();

    let (cell_width, width_source) = viewer_width(requested_width, stdout_is_terminal);
    let scaled_pixel_height = scaled_height(prgb.width(), prgb.height(), cell_width)?;
    let cell_height = scaled_pixel_height.div_ceil(2);
    let source_width = u32::try_from(prgb.width()).map_err(|_| invalid("width exceeds u32"))?;
    let source_height = u32::try_from(prgb.height()).map_err(|_| invalid("height exceeds u32"))?;
    let target_width = u32::try_from(cell_width)
        .map_err(|_| invalid("terminal width exceeds the image backend limit"))?;
    let target_height = u32::try_from(scaled_pixel_height)
        .map_err(|_| invalid("scaled image height exceeds the image backend limit"))?;

    let source = RgbImage::from_raw(source_width, source_height, rgb)
        .ok_or_else(|| invalid("decoded RGB buffer has an invalid size"))?;
    let resize_start = Instant::now();
    let resized =
        image::imageops::resize(&source, target_width, target_height, FilterType::Lanczos3);
    let resize_elapsed = resize_start.elapsed();

    log.size("open", "PRGB file", file_size);
    log.duration("open", "read time", read_elapsed);
    log.duration("parse", "validation time", parse_elapsed);
    log.duration("decode", "RGB8 decode", decode_elapsed);
    log.throughput(
        "decode",
        "decode throughput",
        u64::try_from(raw_len).unwrap_or(u64::MAX),
        decode_elapsed,
    );
    log.value(
        "render",
        "source",
        format_args!("{} x {} px", prgb.width(), prgb.height()),
    );
    log.value(
        "terminal",
        "width",
        format_args!("{cell_width} columns ({width_source})"),
    );
    log.value(
        "render",
        "terminal image",
        format_args!(
            "{} x {} cells ({} sampled pixel rows)",
            cell_width, cell_height, scaled_pixel_height
        ),
    );
    log.value("render", "resampler", format_args!("Lanczos3"));
    log.duration("render", "resize time", resize_elapsed);
    log.size(
        "memory",
        "resampled RGB8",
        u64::from(target_width) * u64::from(target_height) * 3,
    );

    let render_start = Instant::now();
    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());
    let resized_rgb = resized.as_raw();
    for cell_y in 0..cell_height {
        let upper_y = (cell_y * 2).min(scaled_pixel_height - 1);
        let lower_y = (cell_y * 2 + 1).min(scaled_pixel_height - 1);

        for cell_x in 0..cell_width {
            let upper = rgb_at(resized_rgb, cell_width, cell_x, upper_y);
            let lower = rgb_at(resized_rgb, cell_width, cell_x, lower_y);
            write!(
                output,
                "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m▀",
                upper[0], upper[1], upper[2], lower[0], lower[1], lower[2]
            )?;
        }
        // CR cancels a pending auto-wrap after using the terminal's full width.
        output.write_all(b"\x1b[0m\r\n")?;
    }
    output.flush()?;
    let render_elapsed = render_start.elapsed();
    log.duration("render", "terminal render", render_elapsed);
    log.pixel_rate("render", cell_width, scaled_pixel_height, render_elapsed);
    log.duration("total", "wall time", total_start.elapsed());
    Ok(())
}

fn viewer_width(requested: Option<usize>, stdout_is_terminal: bool) -> (usize, &'static str) {
    if let Some(width) = requested {
        return (width.max(1), "--width");
    }
    if let Some(width) = env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&width| width != 0)
    {
        return (width, "$COLUMNS");
    }
    if stdout_is_terminal && let Some(width) = query_terminal_width() {
        return (width, "terminal query");
    }
    (80, "80-column fallback")
}

fn query_terminal_width() -> Option<usize> {
    let output = std::process::Command::new("tput")
        .arg("cols")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&width| width != 0)
}

fn scaled_height(width: usize, height: usize, target_width: usize) -> AppResult<usize> {
    let numerator = height
        .checked_mul(target_width)
        .ok_or_else(|| invalid("scaled image dimensions overflow usize"))?;
    Ok(numerator.div_ceil(width).max(1))
}

fn rgb_at(rgb: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
    let offset = (y * width + x) * 3;
    [rgb[offset], rgb[offset + 1], rgb[offset + 2]]
}

#[derive(Clone, Copy, Debug)]
struct Verbose(bool);

impl Verbose {
    fn heading(self, stage: &str, value: fmt::Arguments<'_>) {
        if self.0 {
            eprintln!("[prgb:{stage}] {value}");
        }
    }

    fn value(self, stage: &str, name: &str, value: fmt::Arguments<'_>) {
        if self.0 {
            eprintln!("[prgb:{stage}] {name}: {value}");
        }
    }

    fn path(self, stage: &str, name: &str, value: &Path) {
        self.value(stage, name, format_args!("{}", value.display()));
    }

    fn size(self, stage: &str, name: &str, bytes: u64) {
        self.value(
            stage,
            name,
            format_args!("{} ({bytes} bytes)", human_bytes(bytes)),
        );
    }

    fn duration(self, stage: &str, name: &str, duration: Duration) {
        self.value(stage, name, format_args!("{}", human_duration(duration)));
    }

    fn throughput(self, stage: &str, name: &str, bytes: u64, duration: Duration) {
        let seconds = duration.as_secs_f64();
        let mib_per_second = if seconds > 0.0 {
            bytes as f64 / 1_048_576.0 / seconds
        } else {
            f64::INFINITY
        };
        self.value(stage, name, format_args!("{mib_per_second:.2} MiB/s"));
    }

    fn pixel_rate(self, stage: &str, width: usize, height: usize, duration: Duration) {
        let pixels = width.saturating_mul(height);
        let seconds = duration.as_secs_f64();
        let megapixels_per_second = if seconds > 0.0 {
            pixels as f64 / 1_000_000.0 / seconds
        } else {
            f64::INFINITY
        };
        self.value(
            stage,
            "pixel rate",
            format_args!("{megapixels_per_second:.2} MPix/s"),
        );
    }

    fn ratio(self, stage: &str, name: &str, numerator: u64, denominator: u64) {
        self.value(
            stage,
            name,
            format_args!("{}", ratio_text(numerator, denominator)),
        );
    }
}

struct IoSink<W> {
    inner: W,
    written: u64,
}

struct MemorySink(Vec<u8>);

impl ByteSink for MemorySink {
    type Error = core::convert::Infallible;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

#[derive(Default)]
struct NullSink {
    written: u64,
}

impl ByteSink for NullSink {
    type Error = core::convert::Infallible;

    #[inline]
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.written = self.written.saturating_add(bytes.len() as u64);
        let _ = black_box(bytes);
        Ok(())
    }
}

impl<W> IoSink<W> {
    const fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    const fn written(&self) -> u64 {
        self.written
    }
}

impl<W: Write> IoSink<W> {
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Write> ByteSink for IoSink<W> {
    type Error = io::Error;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.inner.write_all(bytes)?;
        self.written = self.written.saturating_add(bytes.len() as u64);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ChannelStats {
    min: u8,
    max: u8,
    sum: u128,
}

impl ChannelStats {
    const fn new() -> Self {
        Self {
            min: u8::MAX,
            max: u8::MIN,
            sum: 0,
        }
    }

    fn add(&mut self, value: u8) {
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.sum += u128::from(value);
    }

    fn mean(self, count: usize) -> f64 {
        self.sum as f64 / count as f64
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

fn human_duration(duration: Duration) -> String {
    if duration.as_secs() > 0 {
        format!("{:.3} s", duration.as_secs_f64())
    } else if duration.as_millis() > 0 {
        format!("{:.3} ms", duration.as_secs_f64() * 1_000.0)
    } else {
        format!("{:.3} µs", duration.as_secs_f64() * 1_000_000.0)
    }
}

fn ratio_text(numerator: u64, denominator: u64) -> String {
    if denominator == 0 {
        return "n/a (zero-byte reference)".to_owned();
    }
    let ratio = numerator as f64 / denominator as f64;
    let change = (ratio - 1.0) * 100.0;
    format!("{ratio:.4}x ({change:+.2}%)")
}

fn invalid(message: impl Into<String>) -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::InvalidInput, message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verbose_anywhere() {
        let command = parse_args(strings(&["-v", "encode", "in.png", "out.prgb"])).unwrap();
        assert!(matches!(
            command,
            Command::Encode {
                log: Verbose(true),
                ..
            }
        ));
    }

    #[test]
    fn parses_view_width_forms() {
        let command = parse_args(strings(&["view", "in.prgb", "--width=42"])).unwrap();
        assert!(matches!(
            command,
            Command::View {
                width: Some(42),
                ..
            }
        ));

        let command = parse_args(strings(&["view", "--width", "7", "in.prgb"])).unwrap();
        assert!(matches!(command, Command::View { width: Some(7), .. }));
    }

    #[test]
    fn rejects_same_input_and_output() {
        assert!(parse_args(strings(&["encode", "same.png", "same.png"])).is_err());
    }

    #[test]
    fn bench_is_verbose_by_default_and_parses_options() {
        let command =
            parse_args(strings(&["bench", "--size=320x200", "--seconds", "0.25"])).unwrap();
        assert!(matches!(
            command,
            Command::Bench {
                config: BenchConfig {
                    width: 320,
                    height: 200,
                    stage_duration,
                },
                log: Verbose(true),
            } if stage_duration == Duration::from_millis(250)
        ));
    }

    #[test]
    fn rejects_invalid_benchmark_options() {
        assert!(parse_args(strings(&["bench", "--size", "0x1080"])).is_err());
        assert!(parse_args(strings(&["bench", "--seconds", "0"])).is_err());
        assert!(parse_args(strings(&["bench", "unexpected"])).is_err());
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }
}

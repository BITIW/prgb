#![cfg(feature = "cli")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const RGB: [u8; 12] = [
    255, 0, 0, // red
    0, 255, 0, // green
    0, 0, 255, // blue
    255, 255, 255, // white
];

#[test]
fn png_prgb_round_trip_info_and_view() {
    let temp = TempDirectory::new();
    let source = temp.path().join("source.png");
    let encoded = temp.path().join("image.prgb");
    let decoded = temp.path().join("decoded.png");
    image::save_buffer(&source, &RGB, 2, 2, image::ColorType::Rgb8).unwrap();

    let output = prgb(&["encode", path(&source), path(&encoded), "-v"]);
    assert_success(&output);
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("[prgb:encode]"));
    assert!(log.contains("PRGB / source"));
    assert!(log.contains("MPix/s"));

    let bytes = fs::read(&encoded).unwrap();
    assert_eq!(bytes.len(), RGB.len() + 10); // raw RGB8 + five two-byte EOLs
    assert!(!bytes.is_ascii());
    assert_eq!(
        bytes
            .windows(2)
            .filter(|pair| *pair == [0xfe, 0x01])
            .count(),
        5
    );
    let image = prgb::parse(&bytes).unwrap();
    assert_eq!((image.width(), image.height()), (2, 2));
    assert_eq!(
        image.pixels().map(|pixel| pixel.rgb).collect::<Vec<_>>(),
        RGB.chunks_exact(3)
            .map(|rgb| [rgb[0], rgb[1], rgb[2]])
            .collect::<Vec<_>>()
    );

    let output = prgb(&["info", path(&encoded), "-v"]);
    assert_success(&output);
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("dimensions: 2 x 2"));
    assert!(report.contains("R channel:"));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("zero-copy iterator")
    );

    let output = prgb(&["view", path(&encoded), "--width", "8", "-v"]);
    assert_success(&output);
    let rendered = String::from_utf8(output.stdout).unwrap();
    assert!(rendered.contains("\x1b[38;2;"));
    let rendered_rows = rendered.lines().collect::<Vec<_>>();
    assert_eq!(rendered_rows.len(), 4);
    assert!(
        rendered_rows
            .iter()
            .all(|row| row.matches('▀').count() == 8)
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("Lanczos3")
    );

    let output = prgb(&["decode", path(&encoded), path(&decoded), "-v"]);
    assert_success(&output);
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("output / PRGB")
    );
    assert_eq!(image::open(decoded).unwrap().into_rgb8().as_raw(), &RGB);
}

#[test]
fn host_benchmark_runs_verbose_by_default() {
    let output = prgb(&["bench", "--size", "32x16", "--seconds", "0.01"]);
    assert_success(&output);

    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("PRGB host benchmark"));
    assert!(report.contains("validate+decode"));
    assert!(report.contains("MiB/s"));

    let verbose = String::from_utf8(output.stderr).unwrap();
    assert!(verbose.contains("[prgb:host]"));
    assert!(verbose.contains("[prgb:bench]"));
    assert!(verbose.contains("time per stage"));
}

fn prgb(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_prgb"))
        .args(arguments)
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("prgb-test-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

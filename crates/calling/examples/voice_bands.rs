//! Compares the spectral shape of speech recordings (48 kHz mono 16-bit WAV). The first file is the
//! reference; every other column shows how far each band moved against it.
//! An Echo test call recording holds the bot's prompt, a pause while it records, then our speech
//! played back: `--part prompt` or `--part echo` measures only one side of the longest pause
//! between sounds (silence at the start and end does not count).
//! Usage: cargo run -p calling --release --example voice_bands -- [--part prompt|echo] <reference.wav> [other.wav ...]

use calling::audio::read_wav;
use calling::voice_bands::{BANDS_HZ, VoiceBands};

fn main() {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    let part = match arguments.iter().position(|argument| argument == "--part") {
        Some(index) => {
            arguments.remove(index);
            Some(arguments.remove(index))
        }
        None => None,
    };
    let paths = arguments;
    if paths.is_empty() {
        eprintln!("usage: voice_bands [--part prompt|echo] <reference.wav> [other.wav ...]");
        std::process::exit(2);
    }
    let measured: Vec<(String, VoiceBands)> = paths
        .iter()
        .map(|path| {
            let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{path}: {error}"));
            let samples =
                read_wav(&bytes).unwrap_or_else(|| panic!("{path}: not 48 kHz mono 16-bit"));
            let samples = match part.as_deref() {
                Some(name) => split_at_longest_pause(&samples, name == "echo"),
                None => &samples[..],
            };
            let bands = VoiceBands::measure(samples)
                .unwrap_or_else(|| panic!("{path}: no sound in the file"));
            (file_name(path), bands)
        })
        .collect();
    let reference = &measured[0].1;
    print!("| band |");
    for (name, _) in &measured {
        print!(" {name} |");
    }
    println!();
    println!("|---|{}", "---|".repeat(measured.len()));
    for (index, (low, high)) in BANDS_HZ.iter().enumerate() {
        print!("| {low:.0}-{high:.0} Hz |");
        for (column, (_, bands)) in measured.iter().enumerate() {
            let share = bands.share_db[index];
            if column == 0 {
                print!(" {share:.1} dB |");
            } else {
                print!(
                    " {share:.1} dB ({:+.1}) |",
                    share - reference.share_db[index]
                );
            }
        }
        println!();
    }
    print!("| 99 % below |");
    for (_, bands) in &measured {
        print!(" {:.0} Hz |", bands.rolloff_hz);
    }
    println!();
    print!("| speech level |");
    for (_, bands) in &measured {
        print!(" {:.1} dBFS |", bands.speech_dbfs);
    }
    println!();
    print!("| speech time |");
    for (_, bands) in &measured {
        print!(" {:.1} s |", bands.speech_seconds);
    }
    println!();
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(
        || path.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

const PAUSE_WINDOW: usize = 4_800;
const PAUSE_DBFS: f64 = -60.0;

fn split_at_longest_pause(samples: &[i16], after: bool) -> &[i16] {
    let quiet: Vec<bool> = samples
        .chunks(PAUSE_WINDOW)
        .map(|chunk| {
            let mean_square = chunk
                .iter()
                .map(|&sample| f64::from(sample).powi(2))
                .sum::<f64>()
                / chunk.len() as f64;
            10.0 * (mean_square / 32768f64.powi(2) + 1e-12).log10() < PAUSE_DBFS
        })
        .collect();
    let (mut best_start, mut best_length, mut run_start) = (0, 0, None);
    let mut heard_sound = false;
    for (index, &is_quiet) in quiet.iter().enumerate() {
        match (is_quiet, run_start) {
            (true, None) if heard_sound => run_start = Some(index),
            (false, None) => heard_sound = true,
            (false, Some(start)) => {
                if index - start > best_length {
                    (best_start, best_length) = (start, index - start);
                }
                run_start = None;
            }
            _ => {}
        }
    }
    if best_length == 0 {
        eprintln!("no pause to split at: --part needs an Echo test call recording");
        std::process::exit(1);
    }
    if after {
        &samples[((best_start + best_length) * PAUSE_WINDOW).min(samples.len())..]
    } else {
        &samples[..best_start * PAUSE_WINDOW]
    }
}

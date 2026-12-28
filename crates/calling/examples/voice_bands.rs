//! Compares the spectral shape of speech recordings (48 kHz mono 16-bit WAV). The first file is the
//! reference; every other column shows how far each band moved against it.
//! An Echo test call recording holds the bot's prompt, a pause while it records, then our speech
//! played back: `--part prompt` or `--part echo` measures only one side of the longest pause
//! between sounds (silence at the start and end does not count).
//! Usage: cargo run -p calling --release --example voice_bands -- [--part prompt|echo] <reference.wav> [other.wav ...]

use calling::audio::read_wav;
use calling::voice_bands::{BANDS_HZ, VoiceBands, split_at_longest_pause};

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
                Some(name) => {
                    split_at_longest_pause(&samples, name == "echo").unwrap_or_else(|| {
                        eprintln!("no pause to split at: --part needs an Echo test call recording");
                        std::process::exit(1);
                    })
                }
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

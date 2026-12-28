//! Scores speech recordings (48 kHz mono 16-bit WAV) from 1 (bad) to 5 (excellent) as listeners
//! would, with Microsoft's DNSMOS model. The first file is the reference; every other column shows
//! the difference to it. `--part prompt|echo` measures one side of an Echo test call, as in
//! `voice_bands`. `scripts/voice-measure.sh` downloads the model.
//! Usage: cargo run -p calling --release --example voice_score -- [--part prompt|echo] <model.onnx> <reference.wav> [other.wav ...]

use std::path::Path;

use calling::audio::read_wav;
use calling::voice_bands::split_at_longest_pause;
use calling::voice_score::{VoiceScore, VoiceScorer};

const USAGE: &str =
    "usage: voice_score [--part prompt|echo] <model.onnx> <reference.wav> [other.wav ...]";

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

fn main() {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    let part = match arguments.iter().position(|argument| argument == "--part") {
        Some(index) if index + 1 < arguments.len() => arguments.drain(index..index + 2).next_back(),
        Some(_) => fail(USAGE),
        None => None,
    };
    if !matches!(part.as_deref(), None | Some("prompt" | "echo")) || arguments.len() < 2 {
        fail(USAGE);
    }
    let model = arguments.remove(0);
    let paths = arguments;
    let scorer = VoiceScorer::load(Path::new(&model))
        .unwrap_or_else(|error| fail(&format!("{model}: {error}")));
    let scores: Vec<VoiceScore> = paths
        .iter()
        .map(|path| {
            let bytes =
                std::fs::read(path).unwrap_or_else(|error| fail(&format!("{path}: {error}")));
            let samples = read_wav(&bytes)
                .unwrap_or_else(|| fail(&format!("{path}: not 48 kHz mono 16-bit")));
            let samples = match part.as_deref() {
                Some(part) => {
                    split_at_longest_pause(&samples, part == "echo").unwrap_or_else(|| {
                        fail(&format!(
                            "{path}: no pause to split at, not an Echo test call"
                        ))
                    })
                }
                None => &samples[..],
            };
            scorer
                .score(samples)
                .unwrap_or_else(|error| fail(&format!("{path}: {error}")))
                .unwrap_or_else(|| fail(&format!("{path}: less than a second of sound")))
        })
        .collect();

    print!("| score, 1 to 5 |");
    for path in &paths {
        let name = Path::new(path).file_name().unwrap_or_default();
        print!(" {} |", name.to_string_lossy());
    }
    println!("\n|---|{}", "---|".repeat(paths.len()));
    let rows: [(&str, fn(&VoiceScore) -> f64); 3] = [
        ("overall", |score| score.overall),
        ("voice", |score| score.signal),
        ("background", |score| score.background),
    ];
    for (name, value) in rows {
        print!("| {name} |");
        let reference = value(&scores[0]);
        for (column, score) in scores.iter().enumerate() {
            let score = value(score);
            if column == 0 {
                print!(" {score:.2} |");
            } else {
                print!(" {score:.2} ({:+.2}) |", score - reference);
            }
        }
        println!();
    }
}

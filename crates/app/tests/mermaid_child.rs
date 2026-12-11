//! The Mermaid child process, run as the real binary.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const REGULAR: &[u8] = include_bytes!("../assets/fonts/GoogleSansFlex-Regular.ttf");
const SEMI_BOLD: &[u8] = include_bytes!("../assets/fonts/GoogleSansFlex-SemiBold.ttf");

/// Runs `teams --render-mermaid` with `write` feeding stdin; gives the exit code (`None`: a signal or
/// a kill) and stdout. A hang fails the test instead of waiting.
fn run_child(
    cache_home: Option<&Path>,
    write: impl FnOnce(&mut std::process::ChildStdin) + Send + 'static,
) -> (Option<i32>, Vec<u8>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_teams"));
    command
        .arg("--render-mermaid")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(cache_home) = cache_home {
        command.env("XDG_CACHE_HOME", cache_home);
    }
    let mut child = command.spawn().expect("starts");
    let mut stdin = child.stdin.take().unwrap();
    std::thread::spawn(move || write(&mut stdin));
    let mut stdout = child.stdout.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code();
        }
        assert!(Instant::now() < deadline, "the child hangs");
        std::thread::sleep(Duration::from_millis(20));
    };
    (code, out.join().unwrap())
}

#[test]
fn a_child_over_its_memory_limit_aborts_instead_of_hanging() {
    // 300 MB of source: reading it takes the child past its 256 MB limit.
    let (code, _) = run_child(None, |stdin| {
        let chunk = vec![b'a'; 1 << 20];
        for _ in 0..300 {
            if stdin.write_all(&chunk).is_err() {
                break;
            }
        }
    });
    // `None` is the abort signal on Unix; 3 would be read as a refused diagram.
    assert_ne!(code, Some(0));
    assert_ne!(code, Some(3));
}

#[test]
fn the_child_measures_text_with_the_bundled_font() {
    let svg = |cache: &Path| {
        let (code, out) = run_child(Some(cache), |stdin| {
            let _ = stdin.write_all(b"flowchart LR\n  A[Start] --> B[Finish]\n");
        });
        assert_eq!(code, Some(0));
        out
    };
    let cache = tempfile::tempdir().unwrap();
    let seeded = svg(cache.path());
    let folder = cache.path().join("mmdr").join("font-cache");
    let font = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "font"))
        .expect("the child seeds the font");
    assert_eq!(std::fs::read(&font).unwrap(), REGULAR);
    // The renderer reads that file: other glyph widths in it change the diagram.
    std::fs::write(&font, SEMI_BOLD).unwrap();
    assert_ne!(svg(cache.path()), seeded);
}

//! `teams.com`: the app's name for shells on Windows (#1236, ADR 0096). A shell waits for a console
//! program and reads its output, which it does not do for the windowed `teams.exe` beside it.
//! `teams` in a shell finds `teams.com` first. `build.rs` compiles this file by itself.

#[path = "../../command-line/src/words.rs"]
mod words;

use std::process::{Command, exit};

/// As `NOT_RUNNING` of the command: the app is not there.
const NO_APP: i32 = 3;

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let words: Vec<String> = arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let app = std::env::current_exe().map(|starter| starter.with_extension("exe"));
    let started = app.and_then(|app| Command::new(app).args(&arguments).spawn());
    let mut app = match started {
        Ok(app) => app,
        Err(error) => {
            eprintln!("teams: teams.exe did not start: {error}");
            exit(NO_APP);
        }
    };
    // The app itself runs on without the shell.
    if words::is_command(&words) {
        exit(
            app.wait()
                .ok()
                .and_then(|status| status.code())
                .unwrap_or(1),
        );
    }
}

//! Keeps `teams.com` beside `teams.exe`, so `teams` works in a shell like any console program.

use std::path::Path;

const STARTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/teams.com"));

/// Only beside an exe that is called `teams.exe`: a download under another name leaves its folder
/// as it is.
pub fn keep_beside_app() {
    let Ok(app) = std::env::current_exe() else {
        return;
    };
    if !app
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("teams.exe"))
    {
        return;
    }
    std::thread::spawn(move || {
        if let Err(error) = write_starter(&app.with_extension("com")) {
            log::info!("console starter not written: {error}");
        }
    });
}

fn write_starter(path: &Path) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|bytes| bytes == STARTER) {
        return Ok(());
    }
    let partial = path.with_extension("com.partial");
    std::fs::write(&partial, STARTER)?;
    std::fs::rename(&partial, path)
}

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use app_base::support::{self, ClientInfo};
use app_call_model::report::report_directory;
use app_call_model::report::scrub::Scrubber;
use chrono::Utc;

const KEEP_CALL_REPORTS: usize = 3;
const DIAGNOSTICS_NAME: &str = "diagnostics.log";
const CRASH_NAME: &str = "crash.log";
const TIMELINE_NAME: &str = "last-call-timeline.log";
const DIAGNOSTICS_MERGE_CAP: u64 = 1024 * 1024;
const CRASH_MERGE_CAP: u64 = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportBundle {
    pub directory: PathBuf,
    pub folder_name: String,
}

pub fn write_support_bundle(
    data_dir: &Path,
    client: &ClientInfo,
    names: &[String],
) -> io::Result<SupportBundle> {
    write_support_bundle_from(data_dir, client, names, &report_directory())
}

fn write_support_bundle_from(
    data_dir: &Path,
    client: &ClientInfo,
    names: &[String],
    call_reports: &Path,
) -> io::Result<SupportBundle> {
    let folder_name = support::bundle_folder_name(Utc::now());
    let directory = support::support_bundles_directory(data_dir).join(&folder_name);
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("client.md"), client.markdown())?;
    fs::write(directory.join("README.md"), support::readme_text())?;
    write_scrubbed_text(
        &app_base::diagnostics::read_merged(DIAGNOSTICS_MERGE_CAP),
        names,
        &directory.join(DIAGNOSTICS_NAME),
    )?;
    write_scrubbed_text(
        &app_base::crash_log::read_merged(CRASH_MERGE_CAP),
        names,
        &directory.join(CRASH_NAME),
    )?;
    copy_recent_call_reports(&directory, call_reports)?;
    copy_latest_call_timeline(&directory, names)?;
    Ok(SupportBundle {
        directory,
        folder_name,
    })
}

fn write_scrubbed_text(raw: &str, names: &[String], destination: &Path) -> io::Result<()> {
    if raw.trim().is_empty() {
        return Ok(());
    }
    let mut scrubber = Scrubber::default();
    for name in names_in(raw, names) {
        scrubber.register_person("", name);
    }
    let scrubbed = crate::caldav_credentials::redact_secret_text(&scrubber.scrub(raw));
    fs::write(destination, scrubbed)
}

/// The names whose words are all in the text. A cache knows thousands, a log names a few.
fn names_in<'a>(text: &str, names: &'a [String]) -> Vec<&'a String> {
    let words = |text: &str| -> HashSet<String> {
        text.split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let known = words(text);
    names
        .iter()
        .filter(|name| {
            let parts = words(name);
            // A single word can be any word of the log, except in a script without spaces.
            (parts.len() > 1 && parts.is_subset(&known))
                || (!name.is_ascii() && text.contains(name.trim()) && !name.trim().is_empty())
        })
        .collect()
}

fn copy_recent_call_reports(bundle: &Path, reports: &Path) -> io::Result<()> {
    if !reports.is_dir() {
        return Ok(());
    }
    let mut markdown: Vec<PathBuf> = fs::read_dir(reports)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    markdown.sort();
    let start = markdown.len().saturating_sub(KEEP_CALL_REPORTS);
    for path in &markdown[start..] {
        let Some(name) = path.file_name() else {
            continue;
        };
        fs::copy(path, bundle.join(name))?;
        let json = path.with_extension("json");
        if json.is_file() {
            if let Some(json_name) = json.file_name() {
                fs::copy(&json, bundle.join(json_name))?;
            }
        }
    }
    Ok(())
}

fn copy_latest_call_timeline(bundle: &Path, names: &[String]) -> io::Result<()> {
    let Some(dumps) = support::call_dumps_dir() else {
        return Ok(());
    };
    if !dumps.is_dir() {
        return Ok(());
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&dumps)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    let Some(latest) = dirs.last() else {
        return Ok(());
    };
    let timeline = latest.join("timeline.txt");
    if !timeline.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(timeline)?;
    write_scrubbed_text(&raw, names, &bundle.join(TIMELINE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_client() -> ClientInfo {
        ClientInfo {
            version: "0.1.0".into(),
            build: "test".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            desktop: None,
            session: "wayland".into(),
            ui_locale: "en".into(),
            timezone: "UTC+0".into(),
            signed_in: true,
            call_reports: true,
            debug_logging: true,
            audio_input: "Default device".into(),
            audio_output: "Default device".into(),
            camera: "none".into(),
            logs_root: "/tmp/data".into(),
            support_bundles_root: "/tmp/data/support-bundles".into(),
        }
    }

    #[test]
    fn support_bundle_scrubs_secrets_and_skips_store() {
        let root = tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let diagnostics = data.join(DIAGNOSTICS_NAME);
        fs::write(
            &diagnostics,
            "ok line\nbearer eyJhbGciOiJIUzI1NiJ9.aaa.bbb\nemail user@example.com\n",
        )
        .unwrap();
        fs::write(data.join("store.db"), "secret-store").unwrap();

        app_base::diagnostics::install(diagnostics.clone());
        app_base::diagnostics::set_enabled(true);
        if let Some(live) = app_base::diagnostics::path() {
            let _ = fs::write(
                &live,
                "ok line\nbearer eyJhbGciOiJIUzI1NiJ9.aaa.bbb\nemail user@example.com\n",
            );
        }

        let reports = root.path().join("call-reports");
        fs::create_dir_all(&reports).unwrap();
        let bundle = write_support_bundle_from(&data, &sample_client(), &[], &reports).unwrap();
        let client = fs::read_to_string(bundle.directory.join("client.md")).unwrap();
        assert!(client.contains("### Client"));
        assert!(client.contains("Debug logging:"));
        let log_path = bundle.directory.join(DIAGNOSTICS_NAME);
        if log_path.is_file() {
            let log = fs::read_to_string(&log_path).unwrap();
            assert!(!log.contains("eyJhbGciOiJIUzI1NiJ9"));
            assert!(!log.contains("user@example.com"));
        }
        assert!(!bundle.directory.join("store.db").exists());
        assert!(bundle.directory.join("README.md").is_file());
    }

    #[test]
    fn known_people_are_not_named() {
        let root = tempdir().unwrap();
        let log = root.path().join("log");
        let names = ["Ana Example", "Bo Other", "Live", "王小明"].map(str::to_owned);
        let raw = "live: connected\nroom of Ana Example not found\nroom of 王小明 not found\n";
        write_scrubbed_text(raw, &names, &log).unwrap();
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(
            text,
            "live: connected\nroom of person-1 not found\nroom of person-2 not found\n"
        );
    }

    #[test]
    fn support_bundle_copies_matching_call_report_json() {
        let root = tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let reports = root.path().join("call-reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(reports.join("20260101T000000Z-echo.md"), "# report\n").unwrap();
        fs::write(
            reports.join("20260101T000000Z-echo.json"),
            "{\"schema\":1}\n",
        )
        .unwrap();

        let bundle = write_support_bundle_from(&data, &sample_client(), &[], &reports).unwrap();
        assert!(bundle.directory.join("20260101T000000Z-echo.md").is_file());
        assert!(
            bundle
                .directory
                .join("20260101T000000Z-echo.json")
                .is_file()
        );
    }
}

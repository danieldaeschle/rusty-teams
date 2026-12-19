use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use app_base::diagnostics::SessionDiagnostics;
use app_base::support::{self, ClientInfo};
use app_call_model::report::scrub::Scrubber;
use chrono::Utc;

const KEEP_CALL_REPORTS: usize = 3;
const DIAGNOSTICS_NAME: &str = app_base::diagnostics::DIAGNOSTICS_FILE;
const CRASH_NAME: &str = "crash.log";
const TIMELINE_NAME: &str = "last-call-timeline.log";
const DIAGNOSTICS_MERGE_CAP: u64 = 1024 * 1024;
const CRASH_MERGE_CAP: u64 = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportBundle {
    pub directory: PathBuf,
    pub folder_name: String,
}

/// A bundle of one account: its own log, call reports and last call timeline, with the crash log.
/// The process-wide log is left out: it mixes the loaded accounts' lines and says which is whose
/// nowhere, so any of it could be another account's.
pub fn write_support_bundle(
    session: &SessionDiagnostics,
    client: &ClientInfo,
    call_reports: &Path,
) -> io::Result<SupportBundle> {
    let bundles = session
        .support_bundles_dir()
        .ok_or_else(|| io::Error::other("data directory unavailable"))?;
    let folder_name = support::bundle_folder_name(Utc::now());
    let directory = bundles.join(&folder_name);
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("client.md"), client.markdown())?;
    fs::write(directory.join("README.md"), support::readme_text())?;
    write_scrubbed_text(
        &session.read_merged(DIAGNOSTICS_MERGE_CAP),
        &directory.join(DIAGNOSTICS_NAME),
    )?;
    write_scrubbed_text(
        &app_base::crash_log::read_merged(CRASH_MERGE_CAP),
        &directory.join(CRASH_NAME),
    )?;
    copy_recent_call_reports(&directory, call_reports)?;
    copy_latest_call_timeline(&directory, session)?;
    Ok(SupportBundle {
        directory,
        folder_name,
    })
}

fn write_scrubbed_text(raw: &str, destination: &Path) -> io::Result<()> {
    if raw.trim().is_empty() {
        return Ok(());
    }
    let mut scrubber = Scrubber::default();
    let scrubbed = crate::caldav_credentials::redact_secret_text(&scrubber.scrub(raw));
    fs::write(destination, scrubbed)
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

fn copy_latest_call_timeline(bundle: &Path, session: &SessionDiagnostics) -> io::Result<()> {
    let Some(dumps) = session.call_dumps_dir() else {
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
    write_scrubbed_text(&raw, &bundle.join(TIMELINE_NAME))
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

        let reports = root.path().join("call-reports");
        fs::create_dir_all(&reports).unwrap();
        let bundle = write_support_bundle(
            &SessionDiagnostics::in_folder(data.clone()),
            &sample_client(),
            &reports,
        )
        .unwrap();
        let client = fs::read_to_string(bundle.directory.join("client.md")).unwrap();
        assert!(client.contains("### Client"));
        assert!(client.contains("Debug logging:"));
        let log = fs::read_to_string(bundle.directory.join(DIAGNOSTICS_NAME)).unwrap();
        assert!(log.contains("ok line"));
        assert!(!log.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!log.contains("user@example.com"));
        assert!(
            bundle
                .directory
                .starts_with(data.join(support::SUPPORT_BUNDLES_DIR))
        );
        assert!(!bundle.directory.join("store.db").exists());
        assert!(bundle.directory.join("README.md").is_file());
    }

    #[test]
    fn support_bundle_leaves_out_the_process_log_of_every_account() {
        let root = tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join(DIAGNOSTICS_NAME), "line of the Contoso account\n").unwrap();
        let process = app_base::diagnostics::PROCESS_FILE;
        fs::write(data.join(process), "line of the Fabrikam account\n").unwrap();
        let reports = root.path().join("call-reports");

        let bundle = write_support_bundle(
            &SessionDiagnostics::in_folder(data.clone()),
            &sample_client(),
            &reports,
        )
        .unwrap();

        assert!(!bundle.directory.join(process).exists());
        let bundled: String = fs::read_dir(&bundle.directory)
            .unwrap()
            .flatten()
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .collect();
        assert!(bundled.contains("Contoso"));
        assert!(!bundled.contains("Fabrikam"));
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

        let bundle = write_support_bundle(
            &SessionDiagnostics::in_folder(data.clone()),
            &sample_client(),
            &reports,
        )
        .unwrap();
        assert!(bundle.directory.join("20260101T000000Z-echo.md").is_file());
        assert!(
            bundle
                .directory
                .join("20260101T000000Z-echo.json")
                .is_file()
        );
    }
}

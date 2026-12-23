//! The report of one call until its files are final, and what a quit does with it.
//!
//! The writer task books every write in [`ReportFiles`] and runs it later on a
//! background thread. A quit ends the process, so tasks and queued writes die with it.
//! [`PendingReport::write_on_quit`] writes what is still owed at once, with the data
//! at hand. The files sit behind one lock: a write that is already running finishes
//! first, and a write the quit covered is skipped, so no report is written twice.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use calling::CallUpdate;

use super::finish::{ReportFinish, ReportStep, quit_notice};
use super::storage::{SavedReport, rewrite_report, save_report};
use super::{Document, SharedRecorder};

pub type SharedFiles = Arc<Mutex<ReportFiles>>;

/// The two files of one report and the writes booked for them.
#[derive(Debug)]
pub struct ReportFiles {
    directory: PathBuf,
    saved: Option<SavedReport>,
    booked: u64,
    done: u64,
}

impl ReportFiles {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            saved: None,
            booked: 0,
            done: 0,
        }
    }

    pub fn shared(directory: PathBuf) -> SharedFiles {
        Arc::new(Mutex::new(Self::new(directory)))
    }

    pub fn lock(files: &SharedFiles) -> MutexGuard<'_, Self> {
        files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Books one write and returns its number for [`Self::write`].
    pub fn book(&mut self) -> u64 {
        self.booked += 1;
        self.booked
    }

    /// Runs booked write `job`. `None` when a later write already covered it.
    /// The first write saves new files, every later one rewrites them.
    pub fn write(&mut self, job: u64, document: &Document) -> Option<io::Result<()>> {
        if job <= self.done {
            return None;
        }
        self.done = job;
        Some(self.put(document))
    }

    /// A booked write has not run yet.
    pub fn owed(&self) -> bool {
        self.booked > self.done
    }

    fn catch_up(&mut self, document: &Document) -> io::Result<()> {
        self.done = self.booked;
        self.put(document)
    }

    fn put(&mut self, document: &Document) -> io::Result<()> {
        match &self.saved {
            Some(saved) => rewrite_report(saved, document),
            None => {
                self.saved = Some(save_report(&self.directory, document)?);
                Ok(())
            }
        }
    }
}

/// One call's report while its files may still change.
#[derive(Clone)]
pub struct PendingReport {
    pub recorder: SharedRecorder,
    pub finish: std::rc::Rc<std::cell::RefCell<ReportFinish>>,
    pub files: SharedFiles,
}

impl PendingReport {
    pub fn new(recorder: SharedRecorder, directory: PathBuf) -> Self {
        Self {
            recorder,
            finish: Default::default(),
            files: ReportFiles::shared(directory),
        }
    }

    /// Nothing more will be written: the report is final and no write is owed.
    pub fn settled(&self) -> bool {
        self.finish.borrow().settled() && !ReportFiles::lock(&self.files).owed()
    }

    /// The report still waits for the engine's diagnostics: its call runs, or it
    /// ended and neither the diagnostics, the fallback nor a closed channel wrote it.
    pub fn awaits_diagnostics(&self) -> bool {
        !self.finish.borrow().written()
    }

    /// The app quits: writes now what the writer task would write later.
    /// `None` when the files are already up to date.
    pub fn write_on_quit(&self) -> Option<io::Result<()>> {
        let mut files = ReportFiles::lock(&self.files);
        let mut recorder = self.recorder.borrow_mut();
        let quit = self.finish.borrow_mut().quit();
        if quit == ReportStep::Write {
            // The quit itself causes this write: the call ends with the quit.
            recorder.observe(&CallUpdate::Notice(quit_notice()));
            recorder.end_on_quit();
        } else if files.owed() {
            // The engine already decided this write (diagnostics without an end, or a
            // closed channel); the quit only runs it early, as the writer would.
            recorder.end_if_open();
        } else {
            return None;
        }
        Some(files.catch_up(&recorder.document()))
    }
}

#[cfg(test)]
mod tests {
    use calling::{CallDiagnostics, CallState, EndReason};
    use tempfile::TempDir;

    use super::super::{CallRecorder, OwnIdentity, shared};
    use super::*;
    use crate::model::CallKind;

    fn pending(directory: &TempDir) -> PendingReport {
        let me = OwnIdentity {
            mri: "8:orgid:11111111-2222-3333-4444-555555555555".to_owned(),
            display_name: "Daniel Daeschle".to_owned(),
            email: "daniel@example.com".to_owned(),
        };
        let recorder = CallRecorder::begin(CallKind::Direct, false, true, me, Vec::new());
        PendingReport::new(shared(recorder), directory.path().to_path_buf())
    }

    fn observe(report: &PendingReport, update: CallUpdate) -> ReportStep {
        report.recorder.borrow_mut().observe(&update);
        report.finish.borrow_mut().observe(&update)
    }

    fn ended() -> CallUpdate {
        CallUpdate::State(CallState::Ended {
            reason: EndReason::LocalHangup,
        })
    }

    fn diagnostics() -> CallUpdate {
        CallUpdate::Diagnostics(Box::new(CallDiagnostics {
            tls_version: "TLS-diagnostics".to_owned(),
            ..CallDiagnostics::default()
        }))
    }

    fn reports(directory: &TempDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory.path())
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".json"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn read(directory: &TempDir, name: &str) -> String {
        std::fs::read_to_string(directory.path().join(name)).unwrap()
    }

    /// What the writer task does for one booked job.
    fn run_job(report: &PendingReport, job: u64) -> Option<io::Result<()>> {
        let document = report.recorder.borrow().document();
        ReportFiles::lock(&report.files).write(job, &document)
    }

    #[test]
    fn a_quit_before_the_diagnostics_writes_the_report_once() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        assert_eq!(observe(&report, ended()), ReportStep::StartFallback);
        assert!(report.write_on_quit().unwrap().is_ok());
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        assert!(read(&directory, &written[0]).contains("the app quit before they arrived"));
        assert!(report.write_on_quit().is_none());
        assert!(report.settled());
        assert_eq!(
            report.finish.borrow_mut().fallback_elapsed(),
            ReportStep::Wait
        );
        assert_eq!(reports(&directory), written);
    }

    #[test]
    fn a_quit_during_the_call_writes_the_report_with_an_end() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        assert!(report.write_on_quit().unwrap().is_ok());
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = read(&directory, &written[0]);
        assert!(json.contains("\"end_reason\": \"app quit during the call\""));
        assert!(!json.contains("The call stopped unexpectedly"));
        assert!(!json.contains("Ended abnormally"));
    }

    #[test]
    fn a_quit_before_a_booked_write_does_not_blame_the_quit() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        assert_eq!(observe(&report, diagnostics()), ReportStep::Write);
        ReportFiles::lock(&report.files).book();
        assert!(report.write_on_quit().unwrap().is_ok());
        let written = reports(&directory);
        let json = read(&directory, &written[0]);
        assert!(json.contains("The call stopped unexpectedly"));
        assert!(!json.contains("app quit during the call"));

        let closed = TempDir::new().unwrap();
        let report = pending(&closed);
        assert_eq!(
            report.finish.borrow_mut().channel_closed(),
            ReportStep::Write
        );
        ReportFiles::lock(&report.files).book();
        assert!(report.write_on_quit().unwrap().is_ok());
        let json = read(&closed, &reports(&closed)[0]);
        assert!(json.contains("The call stopped unexpectedly"));
        assert!(!json.contains("app quit during the call"));
    }

    #[test]
    fn a_quit_after_the_written_report_writes_nothing() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        observe(&report, ended());
        assert_eq!(observe(&report, diagnostics()), ReportStep::Write);
        let job = ReportFiles::lock(&report.files).book();
        assert!(run_job(&report, job).unwrap().is_ok());
        assert!(report.settled());
        assert!(report.write_on_quit().is_none());
        assert_eq!(reports(&directory).len(), 1);
    }

    #[test]
    fn a_quit_after_the_fallback_keeps_its_report() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        observe(&report, ended());
        assert_eq!(
            report.finish.borrow_mut().fallback_elapsed(),
            ReportStep::Write
        );
        let job = ReportFiles::lock(&report.files).book();
        assert!(run_job(&report, job).unwrap().is_ok());
        let written = reports(&directory);
        let before = read(&directory, &written[0]);
        assert!(!report.settled());
        assert!(report.write_on_quit().is_none());
        assert_eq!(reports(&directory), written);
        assert_eq!(read(&directory, &written[0]), before);
    }

    #[test]
    fn a_quit_runs_a_queued_write_and_the_late_job_is_skipped() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        observe(&report, ended());
        assert_eq!(observe(&report, diagnostics()), ReportStep::Write);
        let job = ReportFiles::lock(&report.files).book();
        assert!(!report.settled());
        assert!(report.write_on_quit().unwrap().is_ok());
        let written = reports(&directory);
        assert_eq!(written.len(), 1);
        let json = read(&directory, &written[0]);
        assert!(json.contains("TLS-diagnostics"));
        assert!(!json.contains("without engine diagnostics"));
        assert!(run_job(&report, job).is_none());
        assert!(report.settled());
        assert_eq!(reports(&directory), written);
    }

    #[test]
    fn a_queued_rewrite_on_quit_lands_on_the_same_files() {
        let directory = TempDir::new().unwrap();
        let report = pending(&directory);
        observe(&report, ended());
        report.finish.borrow_mut().fallback_elapsed();
        let first = ReportFiles::lock(&report.files).book();
        run_job(&report, first).unwrap().unwrap();
        let written = reports(&directory);
        assert_eq!(observe(&report, diagnostics()), ReportStep::Rewrite);
        let second = ReportFiles::lock(&report.files).book();
        assert!(report.write_on_quit().unwrap().is_ok());
        assert_eq!(reports(&directory), written);
        assert!(read(&directory, &written[0]).contains("TLS-diagnostics"));
        assert!(run_job(&report, second).is_none());
    }
}

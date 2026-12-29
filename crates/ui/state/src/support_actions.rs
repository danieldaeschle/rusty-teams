use std::path::PathBuf;

use gpui_kit::Context;

use crate::app_state::AppState;
use crate::notice::NoticeAction;
use crate::support::{self, ClientInfo, SupportBundlePaths};
use crate::support_bundle::{self, SupportBundle};
use app_base::diagnostics::SessionDiagnostics;
use calling::DeviceChoice;

impl AppState {
    /// Sends the account's log, call reports and call dumps to its own folder.
    pub fn use_diagnostics(&mut self, diagnostics: SessionDiagnostics) {
        if let Some(reports) = diagnostics.call_reports_dir() {
            self.call_report_dir = reports;
        }
        self.diagnostics = diagnostics;
    }

    pub fn client_info(&self) -> ClientInfo {
        let locale = app_base::ui_locale::effective_locale(app_base::ui_locale::load(&self.store));
        ClientInfo::capture(
            &self.diagnostics,
            env!("CARGO_PKG_VERSION"),
            locale,
            self.directory.me.is_some(),
            self.call_report_enabled,
            device_label(&self.call_input),
            device_label(&self.call_output),
            device_label(&self.call_camera),
        )
    }

    pub fn create_support_bundle(&self) -> Result<SupportBundle, String> {
        let names = self
            .store
            .known_names()
            .map_err(|error| error.to_string())?;
        support_bundle::write_support_bundle(
            &self.diagnostics,
            &self.client_info(),
            &names,
            &self.call_report_dir,
        )
        .map_err(|error| error.to_string())
    }

    pub fn github_issue_url_for_bundle(&self, bundle: &SupportBundle) -> String {
        support::issue_url(
            &self.client_info(),
            &SupportBundlePaths {
                directory: bundle.directory.clone(),
                folder_name: bundle.folder_name.clone(),
            },
        )
    }

    pub fn reveal_support_bundle(bundle: &SupportBundle) {
        crate::downloads::reveal_in_file_manager(&bundle.directory);
    }

    pub fn open_logs_folder(&mut self, cx: &mut Context<Self>) {
        self.open_local_folder(self.diagnostics.folder(), cx);
    }

    pub fn open_local_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        match support::available_folder(folder) {
            Some(folder) => cx.open_with_system(&folder),
            None => self.raise_notice(
                app_base::ui_locale::tr("settings.help.open_folder_failed"),
                None,
                cx,
            ),
        }
    }

    pub fn open_github_issue_with_bundle(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let bundle = self.create_support_bundle()?;
        let url = self.github_issue_url_for_bundle(&bundle);
        let folder = bundle.directory.clone();
        crate::external_browser::open_url(cx, &self.store, &url);
        let action = NoticeAction::new(
            &app_base::ui_locale::tr("state.support.open_folder"),
            move |_, _| {
                crate::downloads::reveal_in_file_manager(&folder);
            },
        );
        self.raise_notice(
            app_base::ui_locale::tr_with(
                "state.support.package_ready",
                &[("folder", &bundle.folder_name)],
            ),
            Some(action),
            cx,
        );
        Ok(())
    }

    pub fn diagnostics_enabled(&self) -> bool {
        app_base::diagnostics::is_enabled()
    }

    pub fn set_diagnostics_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        app_base::diagnostics::set_enabled(on);
        let _ = self.store.set_meta(
            app_base::diagnostics::DIAGNOSTICS_SETTING_KEY,
            if on { "1" } else { "0" },
        );
        if on {
            app_base::support::record_startup_client_line(
                env!("CARGO_PKG_VERSION"),
                app_base::ui_locale::effective_locale(app_base::ui_locale::load(&self.store)),
                self.directory.me.is_some(),
                self.call_report_enabled,
            );
        }
        self.changed(cx);
    }

    pub fn clear_diagnostic_logs(&mut self, cx: &mut Context<Self>) {
        app_base::diagnostics::clear_logs();
        if let Err(error) = self.diagnostics.clear() {
            self.diagnostics.record(format!("clear logs: {error}"));
        }
        self.changed(cx);
    }
}

fn device_label(choice: &DeviceChoice) -> String {
    match choice {
        DeviceChoice::SystemDefault => "default".to_owned(),
        DeviceChoice::Device(key) if key.is_empty() => "none".to_owned(),
        DeviceChoice::Device(_) => "selected".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn an_unavailable_folder_raises_a_notice(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "").unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let notices = state.notice_count;
                state.open_local_folder(None, cx);
                assert_eq!(state.notice_count, notices + 1);
                state.open_local_folder(Some(file.join("data")), cx);
                assert_eq!(state.notice_count, notices + 2);
            })
        });
    }
}

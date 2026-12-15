use gpui_kit::Context;

use crate::app_state::AppState;
use crate::notice::NoticeAction;
use crate::support::{self, ClientInfo, SupportBundlePaths};
use crate::support_bundle::{self, SupportBundle};
use calling::DeviceChoice;

impl AppState {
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
        support_bundle::write_support_bundle(
            &self.diagnostics,
            &self.client_info(),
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

    pub fn reveal_logs_folder(&self) {
        if let Some(directory) = self.diagnostics.folder() {
            crate::downloads::reveal_in_file_manager(&directory);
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
        for cleared in [
            app_base::diagnostics::clear_logs(),
            self.diagnostics.clear(),
        ] {
            if let Err(error) = cleared {
                self.diagnostics.record(format!("clear logs: {error}"));
            }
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

//! Teams' Settings > Privacy.

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use teams_core::ChatSettingChange;

use super::blocked_contacts::BlockedContactsView;
use super::people_list::{PeopleKind, PeopleList};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::views::settings_rows::{control_row, text_button, toggle_row};

pub struct PrivacyView {
    app: Entity<AppState>,
    vips: Entity<PeopleList>,
    blocked: Entity<BlockedContactsView>,
    _app_changed: Subscription,
}

impl PrivacyView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        PrivacyView {
            vips: cx.new(|cx| PeopleList::new(app.clone(), PeopleKind::Vips, window, cx)),
            blocked: cx.new(|cx| BlockedContactsView::new(app.clone(), cx)),
            _app_changed: cx.observe(&app, |_, _, cx| cx.notify()),
            app,
        }
    }
}

impl Render for PrivacyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let read_receipts = state.account_chat_settings().read_receipts;
        let toggle =
            |id: &'static str, title: &str, detail: &str, on, change: ChatSettingChange| {
                let app = self.app.clone();
                toggle_row(id, tr(title), tr(detail), theme::text_muted(), on).on_click(
                    move |_, _, cx| {
                        let change = change.clone();
                        app.update(cx, |state, cx| state.save_chat_setting(change, cx))
                    },
                )
            };
        let receipts = toggle(
            "settings-read-receipts",
            "settings.chats.read_receipts",
            "settings.chats.read_receipts_detail",
            read_receipts,
            ChatSettingChange::ReadReceipts(!read_receipts),
        );
        let reports = state.in_attendance_reports().map(|named| {
            toggle(
                "settings-in-reports",
                "settings.privacy.in_reports",
                "settings.privacy.in_reports_detail",
                named,
                ChatSettingChange::InAttendanceReports(!named),
            )
        });
        let location = state.updates_work_location().map(|on| {
            toggle(
                "settings-work-location",
                "settings.privacy.location",
                "settings.privacy.location_detail",
                on,
                ChatSettingChange::UpdateLocation(!on),
            )
        });
        let hidden = (state.workplace.wifi_hidden && state.updates_work_location() == Some(true))
            .then(|| {
                control_row(
                    tr("settings.privacy.location_hidden"),
                    "",
                    text_button(
                        "settings-open-location",
                        tr("settings.privacy.location_open"),
                    )
                    .button_named(tr("settings.privacy.location_open"))
                    .on_press(|_, _, cx| app_base::open_link::open_location_settings(cx)),
                )
            });
        v_flex()
            .w_full()
            .child(self.vips.clone())
            .child(receipts)
            .children(reports)
            .children(location)
            .children(hidden)
            .child(self.blocked.clone())
    }
}

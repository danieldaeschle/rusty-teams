//! Teams' Settings > Privacy.

use chatsvc::emotions::user_id_from_mri;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use teams_core::ChatSettingChange;

use super::blocked_contacts::BlockedContactsView;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::runtime;
use crate::theme;
use crate::views::new_chat::NewChatDraft;
use crate::views::settings_rows::{control_row, stacked_field, text_button, toggle_row};

#[derive(Clone, Debug, PartialEq)]
struct Vip {
    mri: String,
    name: String,
}

pub struct PrivacyView {
    app: Entity<AppState>,
    /// `None` until the account's list is read; nothing can be added before.
    vips: Option<Vec<Vip>>,
    vips_failed: bool,
    picker: Entity<NewChatDraft>,
    blocked: Entity<BlockedContactsView>,
    _subscriptions: [Subscription; 2],
}

impl PrivacyView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picker = cx.new(|cx| {
            NewChatDraft::new(app.clone(), window, cx)
                .compact()
                .floating()
                .people_only()
                .without_to_label()
        });
        let subscriptions = [
            cx.observe(&picker, Self::take_picked),
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        let blocked = cx.new(|cx| BlockedContactsView::new(app.clone(), cx));
        let mut view = PrivacyView {
            app,
            vips: None,
            vips_failed: false,
            picker,
            blocked,
            _subscriptions: subscriptions,
        };
        view.load(cx);
        view
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let Some(engine) = state.engine.clone() else {
            self.vips = state.mode.demo.then(Vec::new);
            self.vips_failed = self.vips.is_none();
            return;
        };
        let read = runtime::spawn(async move {
            let mut vips = Vec::new();
            for mri in engine.priority_contacts().await? {
                let user_id = user_id_from_mri(&mri).to_owned();
                let profile = engine.person_profile(&user_id).await.ok();
                let name = profile.and_then(|profile| profile.display_name);
                vips.push(Vip {
                    name: name.unwrap_or(user_id),
                    mri,
                });
            }
            Ok::<_, teams_core::Error>(vips)
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |view, cx| match read {
                Ok(Ok(vips)) => view.set_vips(vips, cx),
                _ => {
                    view.vips_failed = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_vips(&mut self, mut vips: Vec<Vip>, cx: &mut Context<Self>) {
        vips.sort_by_key(|vip| vip.name.to_lowercase());
        let excluded = vips
            .iter()
            .map(|vip| user_id_from_mri(&vip.mri).to_owned())
            .collect();
        self.vips = Some(vips);
        self.picker
            .update(cx, |picker, cx| picker.set_excluded(excluded, cx));
        cx.notify();
    }

    /// A person is added as soon as they are picked, as in Teams.
    fn take_picked(&mut self, picker: Entity<NewChatDraft>, cx: &mut Context<Self>) {
        let picked = picker.read(cx).chips().to_vec();
        if picked.is_empty() {
            return;
        }
        picker.update(cx, |picker, cx| picker.set_chips(Vec::new(), cx));
        for pick in picked {
            let vip = Vip {
                mri: pick.user_id,
                name: pick.name,
            };
            self.change(vip, true, cx);
        }
    }

    fn change(&mut self, vip: Vip, priority: bool, cx: &mut Context<Self>) {
        let saved = self.app.update(cx, |state, cx| {
            state.set_priority_contact(&vip.mri, priority, cx)
        });
        cx.spawn(async move |this, cx| {
            if !saved.await {
                return;
            }
            this.update(cx, |view, cx| {
                let mut vips = view.vips.clone().unwrap_or_default();
                let changed = user_id_from_mri(&vip.mri).to_owned();
                vips.retain(|other| user_id_from_mri(&other.mri) != changed);
                if priority {
                    vips.push(vip);
                }
                view.set_vips(vips, cx);
            })
            .ok();
        })
        .detach();
    }

    fn vip_row(&self, index: usize, vip: &Vip, cx: &mut Context<Self>) -> Div {
        let person = vip.clone();
        let button = text_button(("settings-remove-vip", index), tr("common.remove"))
            .on_click(cx.listener(move |view, _, _, cx| view.change(person.clone(), false, cx)));
        control_row(vip.name.clone(), "", button)
    }
}

impl Render for PrivacyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vips: Vec<Div> = self
            .vips
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, vip)| self.vip_row(index, vip, cx))
            .collect();
        let state = self.app.read(cx);
        let read_receipts = state.account_chat_settings().read_receipts;
        let toggle = |id: &'static str, title: &str, detail: &str, on, change| {
            let app = self.app.clone();
            toggle_row(id, tr(title), tr(detail), theme::text_muted(), on).on_click(
                move |_, _, cx| app.update(cx, |state, cx| state.save_chat_setting(change, cx)),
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
        let picker = self.vips.is_some().then(|| {
            div()
                .debug_selector(|| "settings/privacy/vip-picker".into())
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .child(self.picker.clone())
        });
        let vips_detail = match self.vips_failed {
            true => "settings.calls.identify_me_unavailable",
            false => "settings.privacy.manage_vips_detail",
        };
        v_flex()
            .w_full()
            .child(stacked_field(
                tr("settings.privacy.manage_vips"),
                tr(vips_detail),
                div().children(picker),
            ))
            .children(vips)
            .child(receipts)
            .children(reports)
            .child(self.blocked.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

    use super::PrivacyView;
    use crate::app_state::{AppState, Mode};
    use crate::views::new_chat::Pick;

    #[gpui_kit::test]
    fn a_picked_person_becomes_a_vip_and_can_be_removed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        let view = cx.update(|cx| {
            let app = app.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| PrivacyView::new(app, window, cx))
            })
            .unwrap()
            .1
        });
        let ann = Pick {
            user_id: "ann".into(),
            name: "Ann".into(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        };
        let picker = view.read_with(cx, |view, _| view.picker.clone());
        picker.update(cx, |picker, cx| picker.set_chips(vec![ann], cx));
        cx.run_until_parked();
        let vip = view.read_with(cx, |view, _| view.vips.clone().unwrap()[0].clone());
        assert_eq!(vip.name, "Ann");
        assert!(picker.read_with(cx, |picker, _| picker.chips().is_empty()));
        assert!(app.read_with(cx, |app, _| app.priority_contacts.contains("ann")));

        view.update(cx, |view, cx| view.change(vip, false, cx));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.vips.clone()),
            Some(vec![])
        );
        assert!(app.read_with(cx, |app, _| app.priority_contacts.is_empty()));
    }
}

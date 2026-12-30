//! A list of people kept on the account, with a search field to add somebody.

use app_ui_kit::spoken::SpokenControl as _;
use std::collections::HashMap;

use chatsvc::emotions::user_id_from_mri;
use gpui_kit::component::v_flex;

use gpui_kit::*;
use teams_core::ChatSettingChange;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::runtime;
use crate::theme;
use crate::views::new_chat::NewChatDraft;
use crate::views::settings_rows::{Detail, control_row, listed_row, stacked_field, text_button};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeopleKind {
    /// Their messages come through "Do not disturb".
    Vips,
    /// They stay large in meetings while the sign language mode is on.
    SignInterpreters,
}

pub struct PeopleList {
    app: Entity<AppState>,
    kind: PeopleKind,
    /// The names of those already on the list are read; nothing can be added before.
    loaded: bool,
    vips: Vec<String>,
    failed: bool,
    /// By user id.
    names: HashMap<String, String>,
    picker: Entity<NewChatDraft>,
    _subscriptions: [Subscription; 2],
}

impl PeopleList {
    pub fn new(
        app: Entity<AppState>,
        kind: PeopleKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let picker = cx.new(|cx| {
            NewChatDraft::new(app.clone(), window, cx)
                .compact()
                .floating()
                .people_only()
                .without_to_label()
        });
        let subscriptions = [
            cx.observe(&picker, Self::take_picked),
            cx.observe(&app, |list, _, cx| list.exclude_listed(cx)),
        ];
        let mut list = PeopleList {
            app,
            kind,
            loaded: false,
            vips: Vec::new(),
            failed: false,
            names: HashMap::new(),
            picker,
            _subscriptions: subscriptions,
        };
        list.load(cx);
        list.exclude_listed(cx);
        list
    }

    /// The MRIs on the list, once they are known.
    fn listed(&self, cx: &App) -> Option<Vec<String>> {
        self.loaded.then(|| match self.kind {
            PeopleKind::Vips => self.vips.clone(),
            PeopleKind::SignInterpreters => self.app.read(cx).sign_language().interpreters,
        })
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let Some(engine) = state.engine.clone() else {
            self.loaded = state.mode.demo;
            self.failed = !self.loaded;
            return;
        };
        let known = match self.kind {
            PeopleKind::Vips => None,
            PeopleKind::SignInterpreters => Some(state.sign_language().interpreters),
        };
        let read = runtime::spawn(async move {
            let people = match known {
                Some(people) => people,
                None => engine.priority_contacts().await?,
            };
            let mut names = HashMap::new();
            for mri in &people {
                let user_id = user_id_from_mri(mri).to_owned();
                let profile = engine.person_profile(&user_id).await.ok();
                if let Some(name) = profile.and_then(|profile| profile.display_name) {
                    names.insert(user_id, name);
                }
            }
            Ok::<_, teams_core::Error>((people, names))
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |list, cx| {
                match read {
                    Ok(Ok((people, names))) => {
                        list.names.extend(names);
                        list.vips = people;
                        list.loaded = true;
                    }
                    _ => list.failed = true,
                }
                list.exclude_listed(cx);
            })
            .ok();
        })
        .detach();
    }

    fn exclude_listed(&mut self, cx: &mut Context<Self>) {
        let listed = self.listed(cx).unwrap_or_default();
        let user_ids = listed
            .iter()
            .map(|mri| user_id_from_mri(mri).to_owned())
            .collect();
        self.picker
            .update(cx, |picker, cx| picker.set_excluded(user_ids, cx));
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
            let mri = chatsvc::members::user_mri(&pick.user_id);
            self.names
                .insert(user_id_from_mri(&mri).to_owned(), pick.name);
            self.change(mri, true, cx);
        }
    }

    fn change(&mut self, mri: String, listed: bool, cx: &mut Context<Self>) {
        if self.kind == PeopleKind::SignInterpreters {
            let chosen = listed;
            let change = ChatSettingChange::SignInterpreter { mri, chosen };
            self.app
                .update(cx, |state, cx| state.save_chat_setting(change, cx));
            return;
        }
        let saved = self
            .app
            .update(cx, |state, cx| state.set_priority_contact(&mri, listed, cx));
        cx.spawn(async move |this, cx| {
            if !saved.await {
                return;
            }
            this.update(cx, |list, cx| {
                list.vips.retain(|other| *other != mri);
                if listed {
                    list.vips.push(mri);
                }
                list.exclude_listed(cx);
            })
            .ok();
        })
        .detach();
    }

    fn title(&self) -> String {
        match self.kind {
            PeopleKind::Vips => tr("settings.privacy.manage_vips"),
            PeopleKind::SignInterpreters => tr("settings.appearance.interpreters"),
        }
    }

    fn detail(&self) -> Detail {
        match self.kind {
            _ if self.failed => Detail::news(tr("settings.calls.identify_me_unavailable")),
            PeopleKind::Vips => tr("settings.privacy.manage_vips_detail").into(),
            PeopleKind::SignInterpreters => tr("settings.appearance.interpreters_detail").into(),
        }
    }
}

impl Render for PeopleList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let listed = self.listed(cx);
        let picker = listed.is_some().then(|| {
            div()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .child(self.picker.clone())
        });
        let mut people: Vec<(String, String)> = listed
            .unwrap_or_default()
            .into_iter()
            .map(|mri| {
                let user_id = user_id_from_mri(&mri);
                let name = self.names.get(user_id).cloned();
                (name.unwrap_or_else(|| user_id.to_owned()), mri)
            })
            .collect();
        people.sort_by_key(|(name, _)| name.to_lowercase());
        let rows = people.into_iter().enumerate().map(|(index, (name, mri))| {
            let button = text_button(("settings-remove-person", index), tr("common.remove"))
                .on_press(cx.listener(move |list, _, _, cx| list.change(mri.clone(), false, cx)));
            listed_row(("settings-person", index), control_row(name, "", button))
        });
        v_flex()
            .w_full()
            .child(stacked_field(
                self.title(),
                self.detail(),
                div().children(picker),
            ))
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

    use super::{PeopleKind, PeopleList};
    use crate::app_state::{AppState, Mode};
    use crate::views::new_chat::Pick;

    #[gpui_kit::test]
    fn a_picked_person_is_listed_and_can_be_removed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for kind in [PeopleKind::Vips, PeopleKind::SignInterpreters] {
            let store = Arc::new(store::Store::open_in_memory().unwrap());
            let mode = Mode {
                demo: true,
                ..Mode::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            let list = cx.update(|cx| {
                let app = app.clone();
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| PeopleList::new(app, kind, window, cx))
                })
                .unwrap()
                .1
            });
            let saved = |cx: &mut TestAppContext| {
                app.read_with(cx, |app, _| match kind {
                    PeopleKind::Vips => app.priority_contacts.contains("ann"),
                    PeopleKind::SignInterpreters => {
                        app.sign_language().interpreters == ["8:orgid:ann"]
                    }
                })
            };
            let ann = Pick {
                user_id: "ann".into(),
                name: "Ann".into(),
                mail: None,
                aliases: Vec::new(),
                organization: None,
            };
            let picker = list.read_with(cx, |list, _| list.picker.clone());
            picker.update(cx, |picker, cx| picker.set_chips(vec![ann], cx));
            cx.run_until_parked();
            let listed = |cx: &mut TestAppContext| list.read_with(cx, |list, cx| list.listed(cx));
            assert_eq!(listed(cx), Some(vec!["8:orgid:ann".to_owned()]));
            assert!(saved(cx));
            assert!(picker.read_with(cx, |picker, _| picker.chips().is_empty()));

            list.update(cx, |list, cx| list.change("8:orgid:ann".into(), false, cx));
            cx.run_until_parked();
            assert_eq!(listed(cx), Some(Vec::new()));
            assert!(!saved(cx));
        }
    }
}

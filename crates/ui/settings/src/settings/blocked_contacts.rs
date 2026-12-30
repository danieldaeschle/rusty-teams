//! Teams' "Manage blocked contacts".

use app_ui_kit::spoken::SpokenControl as _;
use chatsvc::emotions::user_id_from_mri;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::runtime;
use crate::views::settings_rows::{caption, control_row, listed_row, note_row, text_button};

#[derive(Clone, Debug, PartialEq)]
struct BlockedContact {
    mri: String,
    name: String,
}

enum Contacts {
    Loading,
    Failed,
    Ready(Vec<BlockedContact>),
}

pub struct BlockedContactsView {
    app: Entity<AppState>,
    contacts: Contacts,
    unblock_failed: bool,
    tries: usize,
}

impl BlockedContactsView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut view = BlockedContactsView {
            app,
            contacts: Contacts::Loading,
            unblock_failed: false,
            tries: 0,
        };
        view.load(cx);
        view
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.app.read(cx).engine.clone() else {
            self.contacts = if self.app.read(cx).mode.demo {
                Contacts::Ready(Vec::new())
            } else {
                Contacts::Failed
            };
            return;
        };
        let read = runtime::spawn(async move {
            let mut contacts = Vec::new();
            for mri in engine.blocked_people().await? {
                let user_id = user_id_from_mri(&mri).to_owned();
                let profile = engine.person_profile(&user_id).await.ok();
                contacts.push(BlockedContact {
                    name: profile
                        .and_then(|profile| profile.display_name)
                        .unwrap_or(user_id),
                    mri,
                });
            }
            contacts.sort_by_key(|contact| contact.name.to_lowercase());
            Ok::<_, teams_core::Error>(contacts)
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |view, cx| {
                view.contacts = match read {
                    Ok(Ok(contacts)) => Contacts::Ready(contacts),
                    _ => Contacts::Failed,
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn unblock(&mut self, mri: String, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let Some(engine) = state.engine.clone().filter(|_| !state.mode.read_only) else {
            return;
        };

        let person = mri.clone();
        let sent = runtime::spawn(async move { engine.unblock_person(&person).await });
        cx.spawn(async move |this, cx| {
            let unblocked = matches!(sent.await, Ok(Ok(())));
            this.update(cx, |view, cx| {
                view.unblock_failed = !unblocked;
                view.tries += 1;
                if let Contacts::Ready(contacts) = &mut view.contacts
                    && unblocked
                {
                    contacts.retain(|contact| contact.mri != mri);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn contact_row(
        &self,
        index: usize,
        contact: &BlockedContact,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mri = contact.mri.clone();
        let button = text_button(("settings-unblock", index), tr("settings.chats.unblock"))
            .on_press(cx.listener(move |this, _, _, cx| this.unblock(mri.clone(), cx)));
        let row = control_row(contact.name.clone(), "", button);
        listed_row(("settings-blocked-contact", index), row).into_any_element()
    }
}

impl Render for BlockedContactsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |key: &str| note_row(tr(key), "").aria_live_polite();
        let rows = match &self.contacts {
            Contacts::Loading => vec![note("settings.chats.blocked_loading").into_any_element()],
            Contacts::Failed => vec![note("settings.chats.blocked_failed").into_any_element()],
            Contacts::Ready(contacts) if contacts.is_empty() => {
                vec![note("settings.chats.no_blocked").into_any_element()]
            }
            Contacts::Ready(contacts) => contacts
                .iter()
                .enumerate()
                .map(|(index, contact)| self.contact_row(index, contact, cx))
                .collect(),
        };
        v_flex()
            .w_full()
            .child(caption(tr("settings.caption.blocked_contacts")))
            .children(rows)
            .when(self.unblock_failed, |list| {
                // The same words are said again after another try.
                list.child(listed_row(
                    ("settings-unblock-failed", self.tries),
                    note("settings.chats.unblock_failed"),
                ))
            })
    }
}

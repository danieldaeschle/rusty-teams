use app_base::orgs::{OPEN_CONVERSATION_FLAG, OPEN_LINK_FLAG, Org, Orgs, REFUSED_ORG_FLAG};
use gpui_kit::Context;

use crate::app_state::AppState;

impl AppState {
    pub(crate) fn take_org_list(&mut self, list: Vec<Org>) -> bool {
        if self.orgs.list == list {
            return false;
        }
        self.orgs.replace_list(list);
        self.save_orgs(&self.orgs);
        true
    }

    /// A guest org has no calendar for the account, like in Teams.
    pub fn calendar_available(&self) -> bool {
        self.orgs.active_guest().is_none() && self.mode.capabilities().calendar()
    }

    /// Orgs to offer in the account menu; a single org needs no switcher, like Teams.
    pub fn switchable_orgs(&self) -> &[Org] {
        if self.orgs.list.len() > 1 {
            &self.orgs.list
        } else {
            &[]
        }
    }

    /// Chats with new messages in `org` since this window opened; zero for the open org.
    pub fn org_unread_count(&self, org: &Org) -> usize {
        self.org_unread.get(&org.id).map_or(0, |chats| chats.len())
    }

    /// Teams marks an org that needs the user to sign in again with a warning sign.
    pub fn org_needs_sign_in(&self, org: &Org) -> bool {
        !self.orgs.is_active(org)
            && (self.org_sign_in.contains(&org.id) || self.refused_org.as_deref() == Some(&org.id))
    }

    /// Whether any org in the switcher needs the user to sign in again.
    pub fn any_org_needs_sign_in(&self) -> bool {
        self.switchable_orgs()
            .iter()
            .any(|org| self.org_needs_sign_in(org))
    }

    /// Restarts the app on `org`: its own cache opens at once and the backend signs in to its tenant.
    /// `open_conversation` opens that chat once the org has loaded.
    pub fn switch_org(
        &mut self,
        org: &Org,
        open_conversation: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.orgs.is_active(org) {
            return;
        }
        // A switch the user asks for reports its own failure.
        self.org_restart_failure_shown = false;
        let mut next = self.orgs.clone();
        next.activate(org);
        let added =
            open_conversation.map(|conversation_id| (OPEN_CONVERSATION_FLAG, conversation_id));
        self.restart_on(next, added, cx);
    }

    /// The banner's way out of a guest org that cannot connect, e.g. a sign-in the user cannot finish.
    pub fn leave_guest_org(&mut self, cx: &mut Context<Self>) {
        if self.orgs.active_guest().is_none() {
            return;
        }
        self.org_restart_failure_shown = false;
        let mut next = self.orgs.clone();
        next.active = None;
        self.restart_on(next, None, cx);
    }

    /// Microsoft refused the open guest org's tokens (e.g. MFA there) and its sign-in did not bring new ones,
    /// or cannot be shown, so the window goes back to the home org and says so.
    /// A running call is not cut: the backend repeats the event, and the restart waits for the call to end.
    pub(crate) fn leave_refused_guest_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        if self.call.is_some() {
            return;
        }
        let mut next = self.orgs.clone();
        next.active = None;
        self.restart_on(next, Some((REFUSED_ORG_FLAG, tenant_id)), cx);
    }

    /// Shown after the restart from [`AppState::leave_refused_guest_org`].
    /// `false` while the org list does not know the org yet.
    pub(crate) fn announce_refused_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(org) = self.orgs.list.iter().find(|org| org.id == tenant_id) else {
            return false;
        };
        // Only Linux and macOS open the guest org's own sign-in before leaving it.
        let key = if cfg!(any(target_os = "linux", target_os = "macos")) {
            "notice.refused_org"
        } else {
            "notice.refused_org_no_sign_in"
        };
        let text = app_base::ui_locale::tr(key).replace("%{name}", &org.name);
        self.raise_notice(text, None, cx);
        true
    }

    fn restart_on(&mut self, next: Orgs, added: Option<(&str, &str)>, cx: &mut Context<Self>) {
        if !self.save_orgs(&next) {
            if !self.mode.demo {
                self.raise_restart_failure(&format!("{} not saved", app_base::orgs::ORGS_FILE), cx);
            }
            return;
        }
        // A message link still waiting for its chat may be in the org the next process opens.
        let link = self
            .pending_link_to_keep()
            .map(|link| (OPEN_LINK_FLAG, link));
        let arguments =
            app_base::start_flags::current_restart_arguments(added.into_iter().chain(link));
        match std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(arguments)
                .env(
                    app_base::updater::RELAUNCH_ENV,
                    std::process::id().to_string(),
                )
                .spawn()
        }) {
            Ok(_) => {
                self.orgs = next;
                cx.quit()
            }
            // The window still shows the old org, so the in-memory state keeps it too.
            Err(error) => {
                crate::diagnostics::record(format!("orgs: restart for the switch failed: {error}"));
                self.raise_restart_failure(&crate::notice::short_error(&error), cx);
            }
        }
    }

    fn raise_restart_failure(&mut self, detail: &str, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.org_restart_failure_shown, true) {
            return;
        }
        let text = app_base::ui_locale::tr("notice.generic_detail").replace("%{detail}", detail);
        self.raise_notice(text, None, cx);
    }

    fn save_orgs(&self, orgs: &Orgs) -> bool {
        if self.mode.demo {
            return false;
        }
        let saved = Orgs::path().map(|path| orgs.save(&path));
        if let Some(Err(error)) = &saved {
            crate::diagnostics::record(format!(
                "orgs: {} not saved: {error}",
                app_base::orgs::ORGS_FILE
            ));
        }
        matches!(saved, Some(Ok(())))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};
    use crate::backend::BackendEvent;
    use crate::backend::ConnectionState;

    const GUEST: &str = "11111111-2222-3333-4444-555555555555";

    #[gpui_kit::test]
    fn an_org_that_refuses_its_session_is_marked_until_it_works_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let org = |id: &str, guest| app_base::orgs::Org {
                    id: id.into(),
                    name: id.into(),
                    guest,
                };
                state.orgs.list = vec![org("home", false), org(GUEST, true)];
                let guest = state.orgs.list[1].clone();
                assert!(!state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: true,
                    },
                    cx,
                );
                assert!(state.org_needs_sign_in(&guest));
                assert!(state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: false,
                    },
                    cx,
                );
                assert!(!state.any_org_needs_sign_in());
                // The guest org this start left because its sign-in was refused counts too,
                // and still does once the notice about it has been shown.
                state.refused_org = Some(GUEST.into());
                assert!(state.org_needs_sign_in(&guest));
                state.apply(BackendEvent::Connection(ConnectionState::Online), cx);
                assert!(state.refused_org.is_none());
                assert!(state.org_needs_sign_in(&guest));
                // The open org is never marked.
                state.orgs.active = Some(GUEST.into());
                assert!(!state.org_needs_sign_in(&guest));
            })
        });
    }
}

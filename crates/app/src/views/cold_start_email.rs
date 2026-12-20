//! Cold-start email prompt (ADR 0031).
//!
//! Shown instead of the splash when neither a persisted account context nor a migrated Work
//! Chrome profile exists yet (see [`app_base::account_context::load_or_detect_existing`]). The
//! email is used to ask Microsoft's `GetUserRealm.srf` whether it is a work/school or a
//! consumer account (`session::user_realm::lookup_realm`); the app then relaunches onto the
//! right path with no browser/backend ever started for the wrong one. On Linux and macOS a work
//! or school email also names the first sign-in, as the `login_hint` of the Teams start URL.
//!
//! With other accounts loaded the prompt gets a Cancel button beside Continue: it closes that
//! account, takes it off the list and shows the one shown before it. This holds for an account
//! added while the app runs ("Add another account") and for one still at its prompt after a
//! restart, which would otherwise stay listed with no way to remove it.
//!
//! An email another loaded account of the same kind is known by is refused, with a button that
//! goes to that account. A work or school account and a personal account may share an address,
//! so a match on one kind only is checked against the realm first.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_base::account_context::TeamsContext;
use app_base::accounts::Slot;
use session::RealmKind;

use super::title_bar::{TITLE_BAR_HEIGHT, app_icon_image};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const LOGO_SIZE: f32 = 64.;
const FORM_WIDTH: f32 = 320.;
const GAP: f32 = 12.;

pub struct ColdStartEmailPrompt {
    app: Entity<AppState>,
    input: Entity<InputState>,
    checking: bool,
    /// The loaded account the typed email belongs to already.
    duplicate: Option<Slot>,
    lookup: fn(String, &mut App) -> Task<RealmKind>,
    hand_over: fn(&Entity<AppState>, String, &mut App),
    _subscription: Subscription,
}

/// What the typed email is, among the loaded accounts it matches.
#[derive(Debug, PartialEq, Eq)]
enum Match {
    /// No loaded account of its kind.
    Free,
    /// The loaded account of its kind.
    Added(Slot),
    /// Its kind decides: the realm lookup tells.
    Ask,
}

/// `realm` is `None` before the lookup. A lookup that cannot tell is no match: the sign-in
/// itself shows who it is, and a second sign-in of the same person closes then.
fn match_of(matches: &[(Slot, TeamsContext)], realm: Option<RealmKind>) -> Match {
    let of_kind = |kind: TeamsContext| {
        matches
            .iter()
            .find(|(_, context)| *context == kind)
            .map(|(slot, _)| slot.clone())
    };
    let (work, personal) = (of_kind(TeamsContext::Work), of_kind(TeamsContext::Personal));
    match (&work, &personal) {
        (None, None) => return Match::Free,
        (Some(work), Some(_)) => return Match::Added(work.clone()),
        _ => {}
    }
    let found = match realm {
        None => return Match::Ask,
        Some(RealmKind::Work) => work,
        Some(RealmKind::Personal) => personal,
        Some(RealmKind::Unknown) => None,
    };
    found.map_or(Match::Free, Match::Added)
}

fn lookup_realm(email: String, cx: &mut App) -> Task<RealmKind> {
    cx.background_spawn(async move {
        // reqwest needs a Tokio runtime; the executor only waits for the result.
        match app_base::runtime::spawn(
            async move { session::user_realm::lookup_realm(&email).await },
        )
        .await
        {
            Ok(Ok(realm)) => realm,
            Ok(Err(_)) | Err(_) => RealmKind::Unknown,
        }
    })
}

fn submit_email(app: &Entity<AppState>, email: String, cx: &mut App) {
    app.update(cx, |state, cx| state.submit_cold_start_email(email, cx));
}

impl ColdStartEmailPrompt {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("auth.email_prompt.placeholder")));
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        ColdStartEmailPrompt {
            app,
            input,
            checking: false,
            duplicate: None,
            lookup: lookup_realm,
            hand_over: submit_email,
            _subscription: subscription,
        }
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.duplicate = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            _ => {}
        }
    }

    fn email(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let email = self.email(cx);
        self.submit_email(email, cx);
    }

    fn submit_email(&mut self, email: String, cx: &mut Context<Self>) {
        if self.checking || email.is_empty() {
            return;
        }
        self.duplicate = None;
        let own = crate::loaded_accounts::slot_of(&self.app, cx);
        let matches = crate::loaded_accounts::accounts_with_email(&email, &own, cx);
        match match_of(&matches, None) {
            Match::Free => self.hand_over(email, cx),
            Match::Added(slot) => {
                self.duplicate = Some(slot);
                cx.notify();
            }
            Match::Ask => {
                self.checking = true;
                cx.notify();
                let lookup = (self.lookup)(email.clone(), cx);
                cx.spawn(async move |this, cx| {
                    let realm = lookup.await;
                    this.update(cx, |this, cx| {
                        this.checking = false;
                        match match_of(&matches, Some(realm)) {
                            Match::Added(slot) => {
                                this.duplicate = Some(slot);
                                cx.notify();
                            }
                            Match::Free | Match::Ask => this.hand_over(email, cx),
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn hand_over(&mut self, email: String, cx: &mut Context<Self>) {
        self.checking = true;
        cx.notify();
        (self.hand_over)(&self.app, email, cx);
        // The app relaunches once the realm lookup finishes; nothing more to drive here.
    }

    /// Closes this account and shows the one the email belongs to.
    fn go_to_duplicate(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.duplicate.clone() else {
            return;
        };
        let own = crate::loaded_accounts::slot_of(&self.app, cx);
        crate::loaded_accounts::close_account(own, cx);
        crate::loaded_accounts::show_account(found, cx);
    }

    /// A first run has no other account to go back to.
    fn cancellable(&self, cx: &App) -> bool {
        let own = crate::loaded_accounts::slot_of(&self.app, cx);
        crate::loaded_accounts::others_loaded(&own, cx)
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.checking || !self.cancellable(cx) {
            return;
        }
        let slot = crate::loaded_accounts::slot_of(&self.app, cx);
        crate::loaded_accounts::close_account(slot, cx);
    }
}

impl Render for ColdStartEmailPrompt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let checking = self.checking;
        let app_icon = crate::active_appearance::current(cx).app_icon;
        v_flex()
            .id("cold-start-email-prompt")
            .debug_selector(|| "shell/email-prompt".into())
            .occlude()
            .absolute()
            .top(px(TITLE_BAR_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .items_center()
            .justify_center()
            .gap(px(GAP))
            .bg(theme::background())
            .child(img(app_icon_image(app_icon)).size(px(LOGO_SIZE)))
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(theme::text())
                    .child(tr("auth.email_prompt.title")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::text_muted())
                    .max_w(px(FORM_WIDTH))
                    .child(tr("auth.email_prompt.hint")),
            )
            .child(
                div()
                    .w(px(FORM_WIDTH))
                    .child(Input::new(&self.input).disabled(checking)),
            )
            .when(self.duplicate.is_some(), |prompt| {
                prompt.child(
                    h_flex()
                        .w(px(FORM_WIDTH))
                        .gap(px(GAP / 2.))
                        .justify_between()
                        .child(
                            div()
                                .debug_selector(|| "shell/email-prompt-duplicate".into())
                                .text_size(px(13.))
                                .text_color(theme::text())
                                .child(tr("account_duplicate.already_added")),
                        )
                        .child(
                            Button::new("cold-start-email-duplicate")
                                .label(tr("account_duplicate.go_to_account"))
                                .on_click(cx.listener(|this, _, _, cx| this.go_to_duplicate(cx))),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap(px(GAP / 2.))
                    .when(self.cancellable(cx), |buttons| {
                        buttons.child(
                            Button::new("cold-start-email-cancel")
                                .label(tr("common.cancel"))
                                .disabled(checking)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                    })
                    .child(
                        Button::new("cold-start-email-submit")
                            .primary()
                            .label(if checking {
                                tr("auth.email_prompt.checking")
                            } else {
                                tr("auth.email_prompt.continue")
                            })
                            .disabled(checking)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use app_base::account_context::TeamsContext;
    use app_base::accounts::Accounts;
    use gpui_kit::{App, AppContext as _, Entity, Global, Task, TestAppContext};
    use session::RealmKind;

    use super::{ColdStartEmailPrompt, Match, match_of};
    use crate::app_state::AppState;
    use crate::loaded_accounts::tests::{FIRST, SECOND, slot, two_listed_accounts};

    fn prompt(state: &Entity<AppState>, cx: &mut TestAppContext) -> Entity<ColdStartEmailPrompt> {
        let prompt = cx.update(|cx| {
            crate::theme::apply(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ColdStartEmailPrompt::new(state.clone(), window, cx))
            })
            .expect("open the prompt")
            .1
        });
        cx.run_until_parked();
        prompt
    }

    #[gpui_kit::test]
    fn the_only_account_has_no_cancel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| {
            crate::loaded_accounts::install(crate::loaded_accounts::OnExit::default(), cx)
        });
        let only = crate::loaded_accounts::tests::open(&accounts, FIRST, cx);
        let prompt = prompt(&only, cx);
        prompt.read_with(cx, |prompt, cx| assert!(!prompt.cancellable(cx)));
        cx.update(|cx| prompt.update(cx, |prompt, cx| prompt.cancel(cx)));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).homes(cx), vec![only.clone()]));
    }

    #[gpui_kit::test]
    fn an_account_still_at_its_prompt_after_a_restart_can_be_cancelled(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        // Opened at start, not added while this process runs.
        assert!(!cx.update(|cx| second.read(cx).added_while_running));
        let prompt = prompt(&second, cx);
        prompt.read_with(cx, |prompt, cx| assert!(prompt.cancellable(cx)));
        cx.update(|cx| prompt.update(cx, |prompt, cx| prompt.cancel(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx), vec![first.clone()]);
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
        });
        let saved = Accounts::load(&path).unwrap();
        assert_eq!((saved.slots, saved.shown), (vec![slot(FIRST)], slot(FIRST)));
    }

    #[gpui_kit::test]
    fn cancel_closes_an_account_added_while_running_and_shows_the_one_before(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
        cx.run_until_parked();

        let added = "cold-start-added";
        cx.update(|cx| crate::loaded_accounts::open_account(added, cx));
        cx.run_until_parked();
        let state = cx.update(|cx| accounts.read(cx).shown(cx).unwrap());
        assert!(cx.update(|cx| state.read(cx).added_while_running));
        assert_eq!(
            Accounts::load(&path).unwrap().slots,
            [slot(FIRST), slot(SECOND), slot(added)]
        );
        let prompt = prompt(&state, cx);
        prompt.read_with(cx, |prompt, cx| assert!(prompt.cancellable(cx)));

        cx.update(|cx| prompt.update(cx, |prompt, cx| prompt.cancel(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            );
        });
        let saved = Accounts::load(&path).unwrap();
        assert_eq!(saved.slots, [slot(FIRST), slot(SECOND)]);
        assert_eq!(saved.shown, slot(SECOND));
    }

    #[test]
    fn an_email_of_one_kind_only_is_a_match_once_the_realm_names_that_kind() {
        let work = (slot(FIRST), TeamsContext::Work);
        let personal = (slot(SECOND), TeamsContext::Personal);
        assert_eq!(match_of(&[], None), Match::Free);
        assert_eq!(match_of(&[work.clone()], None), Match::Ask);
        assert_eq!(
            match_of(&[work.clone()], Some(RealmKind::Work)),
            Match::Added(slot(FIRST))
        );
        assert_eq!(
            match_of(&[work.clone()], Some(RealmKind::Personal)),
            Match::Free
        );
        assert_eq!(
            match_of(&[work.clone()], Some(RealmKind::Unknown)),
            Match::Free
        );
        assert_eq!(
            match_of(&[personal.clone()], Some(RealmKind::Personal)),
            Match::Added(slot(SECOND))
        );
        assert_eq!(
            match_of(&[personal.clone()], Some(RealmKind::Work)),
            Match::Free
        );
        // Taken on both kinds: whatever the realm says, it is added already.
        assert_eq!(match_of(&[personal, work], None), Match::Added(slot(FIRST)));
    }

    struct HandedOver(String);

    impl Global for HandedOver {}

    fn record_hand_over(_: &Entity<AppState>, email: String, cx: &mut App) {
        cx.set_global(HandedOver(email));
    }

    fn handed_over(cx: &mut TestAppContext) -> Option<String> {
        cx.update(|cx| cx.try_global::<HandedOver>().map(|handed| handed.0.clone()))
    }

    /// [`two_listed_accounts`] with [`SECOND`] shown and an added account at its email prompt.
    fn prompt_beside_two_accounts(
        realm: fn(String, &mut App) -> Task<RealmKind>,
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<crate::loaded_accounts::LoadedAccounts>,
        Entity<AppState>,
        Entity<AppState>,
        Entity<ColdStartEmailPrompt>,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, _path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| crate::loaded_accounts::open_account("cold-start-duplicate", cx));
        cx.run_until_parked();
        let state = cx.update(|cx| accounts.read(cx).shown(cx).unwrap());
        let prompt = prompt(&state, cx);
        prompt.update(cx, |prompt, _| {
            prompt.lookup = realm;
            prompt.hand_over = record_hand_over;
        });
        (folder, accounts, first, second, prompt)
    }

    #[gpui_kit::test]
    fn the_email_of_an_added_account_of_the_same_kind_is_refused_with_a_way_to_it(
        cx: &mut TestAppContext,
    ) {
        let (_folder, accounts, _first, second, prompt) =
            prompt_beside_two_accounts(|_, _| Task::ready(RealmKind::Work), cx);
        let email = format!("  {}  ", crate::demo::account_email(SECOND).to_uppercase());
        prompt.update(cx, |prompt, cx| prompt.submit_email(email, cx));
        cx.run_until_parked();
        prompt.read_with(cx, |prompt, _| {
            assert_eq!(prompt.duplicate, Some(slot(SECOND)));
            assert!(!prompt.checking);
        });
        assert_eq!(handed_over(cx), None, "no relaunch");

        prompt.update(cx, |prompt, cx| prompt.go_to_duplicate(cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            let slots: Vec<_> = crate::loaded_accounts::rows(cx)
                .into_iter()
                .map(|row| row.slot)
                .collect();
            assert_eq!(slots, [slot(FIRST), slot(SECOND)], "the new account closed");
        });
    }

    #[gpui_kit::test]
    fn a_work_email_goes_on_when_the_same_address_is_added_as_a_personal_account(
        cx: &mut TestAppContext,
    ) {
        let (_folder, _accounts, _first, second, prompt) =
            prompt_beside_two_accounts(|_, _| Task::ready(RealmKind::Work), cx);
        cx.update(|cx| second.update(cx, |state, _| state.mode.context = TeamsContext::Personal));
        let email = crate::demo::account_email(SECOND);
        prompt.update(cx, |prompt, cx| prompt.submit_email(email.clone(), cx));
        cx.run_until_parked();
        prompt.read_with(cx, |prompt, _| assert_eq!(prompt.duplicate, None));
        assert_eq!(handed_over(cx), Some(email));
    }

    #[gpui_kit::test]
    fn an_address_added_as_both_kinds_is_refused_without_a_lookup(cx: &mut TestAppContext) {
        let (_folder, _accounts, first, second, prompt) =
            prompt_beside_two_accounts(|_, _| panic!("no realm lookup"), cx);
        let email = crate::demo::account_email(SECOND);
        cx.update(|cx| {
            second.update(cx, |state, _| state.mode.context = TeamsContext::Personal);
            first.update(cx, |state, _| state.own_email = email.clone());
        });
        prompt.update(cx, |prompt, cx| prompt.submit_email(email, cx));
        cx.run_until_parked();
        prompt.read_with(cx, |prompt, _| {
            assert_eq!(prompt.duplicate, Some(slot(FIRST)))
        });
        assert_eq!(handed_over(cx), None);
    }

    #[gpui_kit::test]
    fn an_email_no_loaded_account_has_goes_on_at_once(cx: &mut TestAppContext) {
        let (_folder, _accounts, _first, _second, prompt) =
            prompt_beside_two_accounts(|_, _| panic!("no realm lookup"), cx);
        let email = "megan@fabrikam.example".to_owned();
        prompt.update(cx, |prompt, cx| prompt.submit_email(email.clone(), cx));
        cx.run_until_parked();
        assert_eq!(handed_over(cx), Some(email));
    }
}

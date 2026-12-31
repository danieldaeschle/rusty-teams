use app_base::ui_locale::{tr, tr_args};

use crate::notice::errors::describe_store;
use chrono::Utc;
use gpui_kit::Context;
use store::{
    CalendarAccounts, CalendarRef, GoogleAccount, GoogleCalendarInfo, GoogleTokenSet,
    load_calendar_accounts,
};
use uuid::Uuid;

use chatsvc::{
    GoogleCalendar, GoogleOAuth, allocate_redirect_uri, exchange_code, parse_calendar_list,
    wait_for_code,
};

use crate::CalendarState;
use crate::runtime;

fn own_calendars_shown(accounts: &CalendarAccounts) -> bool {
    accounts.outlook_selected
        || accounts.outlook_calendars.iter().any(|c| c.selected)
        || accounts
            .google_accounts
            .iter()
            .any(|account| account.calendars.iter().any(|c| c.selected))
        || accounts
            .caldav_accounts
            .iter()
            .any(|account| account.calendars.iter().any(|c| c.selected))
        || accounts.ics_subscriptions.iter().any(|c| c.selected)
}

fn turn_own_calendars_off(accounts: &mut CalendarAccounts) {
    accounts.outlook_selected = false;
    for calendar in &mut accounts.outlook_calendars {
        calendar.selected = false;
    }
    for account in &mut accounts.google_accounts {
        for calendar in &mut account.calendars {
            calendar.selected = false;
        }
    }
    for account in &mut accounts.caldav_accounts {
        for calendar in &mut account.calendars {
            calendar.selected = false;
        }
    }
    for subscription in &mut accounts.ics_subscriptions {
        subscription.selected = false;
    }
}

impl CalendarState {
    /// The accounts as the calendar shows them: hidden own calendars are not ticked.
    pub fn calendar_accounts(&self) -> CalendarAccounts {
        let mut accounts = load_calendar_accounts(&self.store);
        if self.calendar_prefs.own_hidden {
            turn_own_calendars_off(&mut accounts);
        }
        accounts
    }

    fn change_accounts(&self, change: impl FnOnce(&mut CalendarAccounts)) -> store::Result<()> {
        store::update_calendar_accounts(&self.store, |mut accounts| {
            change(&mut accounts);
            Some(accounts)
        })
    }

    /// Before the change of a tick: whether the own calendars were hidden.
    /// The change shows them again with the ticks they had, so none drops out of the agenda and
    /// the reminders unasked. A hidden calendar looks unticked: a click on it means on.
    fn show_own_to_tick(&mut self) -> bool {
        let hidden = self.calendar_prefs.own_hidden;
        self.set_own_hidden(false);
        hidden
    }

    fn set_own_hidden(&mut self, hidden: bool) {
        // The newest choice counts: a "Show this only" that fails later leaves it alone.
        self.people_calendars.hidden_by_only = None;
        if self.calendar_prefs.own_hidden != hidden {
            self.calendar_prefs.own_hidden = hidden;
            self.save_prefs();
        }
    }

    pub fn google_connect_pending(&self) -> Option<&str> {
        self.google_connect_pending.as_deref()
    }

    pub fn disconnect_google_account(&mut self, account_id: &str, cx: &mut Context<Self>) {
        let removed = self.change_accounts(|accounts| accounts.disconnect_google(account_id));
        if let Err(error) = removed {
            self.raise_notice(describe_store(&error), cx);
            return;
        }
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn connect_caldav_account(
        &mut self,
        url: String,
        username: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let connecting = runtime::spawn(async move {
            let account = crate::caldav_sync::connect_caldav(&url, &username, &password).await?;
            store::update_calendar_accounts(&store, |mut accounts| {
                accounts.caldav_accounts.push(account);
                Some(accounts)
            })
            .map_err(|error| describe_store(&error))
        });
        cx.spawn(async move |this, cx| match connecting.await {
            Ok(Ok(_)) => {
                this.update(cx, |state, cx| {
                    state.set_own_hidden(false);
                    state.raise_notice(tr("settings.calendar.caldav_connected"), cx);
                    state.refresh_calendar(cx);
                    state.forget_calendar_cache();
                    state.load_calendar_week(cx);
                    cx.notify();
                })
                .ok();
            }
            Ok(Err(error)) => {
                this.update(cx, |state, cx| {
                    state.raise_notice(crate::caldav_credentials::redact_secret_text(&error), cx);
                })
                .ok();
            }
            Err(_) => {
                this.update(cx, |state, cx| {
                    state.raise_notice(tr("settings.calendar.caldav_connect_failed"), cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn disconnect_caldav_account(&mut self, account_id: &str, cx: &mut Context<Self>) {
        if let Err(error) = crate::caldav_credentials::delete_password(account_id) {
            self.raise_notice(error, cx);
            return;
        }
        let _ = self.change_accounts(|accounts| accounts.disconnect_caldav(account_id));
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn toggle_caldav_calendar_selected(
        &mut self,
        account_id: &str,
        calendar_id: &str,
        cx: &mut Context<Self>,
    ) {
        let hidden = self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            if let Some(calendar) = accounts.caldav_account_mut(account_id).and_then(|account| {
                account
                    .calendars
                    .iter_mut()
                    .find(|calendar| calendar.id == calendar_id)
            }) {
                calendar.selected = hidden || !calendar.selected;
            }
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn connect_ics_subscription(
        &mut self,
        url: String,
        summary: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let connecting = runtime::spawn(async move {
            let subscription = crate::ics_sync::new_ics_subscription(&url, &summary).await?;
            store::update_calendar_accounts(&store, |mut accounts| {
                accounts.ics_subscriptions.push(subscription);
                Some(accounts)
            })
            .map_err(|error| describe_store(&error))
        });
        cx.spawn(async move |this, cx| match connecting.await {
            Ok(Ok(_)) => {
                this.update(cx, |state, cx| {
                    state.set_own_hidden(false);
                    state.raise_notice(tr("settings.calendar.ics_connected"), cx);
                    state.refresh_calendar(cx);
                    state.forget_calendar_cache();
                    state.load_calendar_week(cx);
                    cx.notify();
                })
                .ok();
            }
            Ok(Err(error)) => {
                this.update(cx, |state, cx| state.raise_notice(error, cx))
                    .ok();
            }
            Err(_) => {
                this.update(cx, |state, cx| {
                    state.raise_notice(tr("settings.calendar.ics_connect_failed"), cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn disconnect_ics_subscription(&mut self, subscription_id: &str, cx: &mut Context<Self>) {
        let _ = self.change_accounts(|accounts| accounts.disconnect_ics(subscription_id));
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn toggle_ics_subscription_selected(
        &mut self,
        subscription_id: &str,
        cx: &mut Context<Self>,
    ) {
        let hidden = self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            if let Some(subscription) = accounts
                .ics_subscriptions
                .iter_mut()
                .find(|subscription| subscription.id == subscription_id)
            {
                subscription.selected = hidden || !subscription.selected;
            }
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn set_home_calendar(&mut self, home: CalendarRef, cx: &mut Context<Self>) {
        let _ = self.change_accounts(|accounts| accounts.home = home);
        cx.notify();
    }

    pub fn toggle_write_target(&mut self, target: CalendarRef, cx: &mut Context<Self>) {
        let _ = self.change_accounts(|accounts| {
            if let Some(index) = accounts
                .write_targets
                .iter()
                .position(|existing| existing.key() == target.key())
            {
                accounts.write_targets.remove(index);
            } else if accounts.home.key() != target.key() {
                accounts.write_targets.push(target);
            }
        });
        cx.notify();
    }

    pub fn toggle_google_calendar_selected(
        &mut self,
        account_id: &str,
        calendar_id: &str,
        cx: &mut Context<Self>,
    ) {
        let hidden = self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            if let Some(calendar) = accounts.google_account_mut(account_id).and_then(|account| {
                account
                    .calendars
                    .iter_mut()
                    .find(|calendar| calendar.id == calendar_id)
            }) {
                calendar.selected = hidden || !calendar.selected;
            }
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    /// Group check box: turn every calendar of one Google account on or off.
    pub fn set_google_account_selected(
        &mut self,
        account_id: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            if let Some(account) = accounts.google_account_mut(account_id) {
                for calendar in &mut account.calendars {
                    calendar.selected = on;
                }
            }
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn set_caldav_account_selected(
        &mut self,
        account_id: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            if let Some(account) = accounts.caldav_account_mut(account_id) {
                for calendar in &mut account.calendars {
                    calendar.selected = on;
                }
            }
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn toggle_outlook_calendar_selected(&mut self, cx: &mut Context<Self>) {
        let hidden = self.show_own_to_tick();
        let _ = self.change_accounts(|accounts| {
            accounts.outlook_selected = hidden || !accounts.outlook_selected;
        });
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    /// One of the mailbox's other calendars, or a group calendar.
    pub fn toggle_other_outlook_calendar(
        &mut self,
        calendar_id: &str,
        group: bool,
        cx: &mut Context<Self>,
    ) {
        let hidden = self.show_own_to_tick();
        self.change_outlook_selection(
            |accounts| {
                if let Some(calendar) = accounts
                    .outlook_calendars
                    .iter_mut()
                    .find(|calendar| calendar.id == calendar_id && calendar.group == group)
                {
                    calendar.selected = hidden || !calendar.selected;
                }
            },
            cx,
        );
    }

    pub(crate) fn show_other_outlook_calendar(
        &mut self,
        calendar_id: &str,
        shown: bool,
        cx: &mut Context<Self>,
    ) {
        let accounts = self.calendar_accounts();
        let mut calendars = accounts.outlook_calendars.iter();
        if let Some(calendar) = calendars.find(|calendar| calendar.id == calendar_id)
            && calendar.selected != shown
        {
            self.toggle_other_outlook_calendar(calendar_id, calendar.group, cx);
        }
    }

    /// The calendars shared into the mailbox, which stand under "People's calendars".
    pub fn set_shared_calendars_selected(&mut self, selected: bool, cx: &mut Context<Self>) {
        self.show_own_to_tick();
        self.change_outlook_selection(
            |accounts| {
                for calendar in &mut accounts.outlook_calendars {
                    if calendar.shared {
                        calendar.selected = selected;
                    }
                }
            },
            cx,
        );
    }

    /// Group check box: "My calendars" turns the default calendar and the mailbox's own other
    /// calendars on or off; "Groups" turns every group calendar on or off.
    pub fn set_outlook_calendars_selected(
        &mut self,
        group: bool,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_own_to_tick();
        self.change_outlook_selection(
            |accounts| {
                if !group {
                    accounts.outlook_selected = selected;
                }
                for calendar in &mut accounts.outlook_calendars {
                    if calendar.group == group && !calendar.shared {
                        calendar.selected = selected;
                    }
                }
            },
            cx,
        );
    }

    /// Whether any calendar besides the people's calendars is on.
    pub fn own_calendars_shown(&self) -> bool {
        own_calendars_shown(&self.calendar_accounts())
    }

    /// Leaves only the people's calendars in the grid. The own ones stay on for the agenda and
    /// the reminders.
    pub fn hide_own_calendars(&mut self, cx: &mut Context<Self>) {
        if self.own_calendars_shown() {
            self.set_own_hidden(true);
            cx.notify();
        }
    }

    pub(crate) fn show_own_calendars(&mut self, cx: &mut Context<Self>) {
        self.set_own_hidden(false);
        cx.notify();
    }

    fn change_outlook_selection(
        &mut self,
        change: impl FnOnce(&mut CalendarAccounts),
        cx: &mut Context<Self>,
    ) {
        let _ = self.change_accounts(change);
        self.refresh_calendar(cx);
        self.forget_calendar_cache();
        self.load_calendar_week(cx);
        cx.notify();
    }

    pub fn reopen_google_connect(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.google_connect_pending.clone() {
            crate::external_browser::open_url(cx, &self.store, &url);
        }
    }

    pub fn cancel_google_connect(&mut self, cx: &mut Context<Self>) {
        self.google_connect_generation = self.google_connect_generation.wrapping_add(1);
        self.google_connect_pending = None;
        self.raise_notice(tr("settings.calendar.sign_in_cancelled"), cx);
        cx.notify();
    }

    pub fn connect_google_calendar(&mut self, cx: &mut Context<Self>) {
        if self.google_connect_pending.is_some() {
            self.reopen_google_connect(cx);
            return;
        }
        let teams_account = self.account.clone();
        let store = self.store.clone();
        self.google_connect_generation = self.google_connect_generation.wrapping_add(1);
        let generation = self.google_connect_generation;
        cx.spawn(async move |this, cx| {
            let prepared = runtime::spawn({
                let store = store.clone();
                let teams_account = teams_account.clone();
                async move {
                    let oauth = crate::google_oauth_client::resolve(&teams_account, &store)
                        .await
                        .ok_or_else(|| tr("settings.calendar.not_in_build"))?;
                    let (redirect_uri, listener) = allocate_redirect_uri()
                        .await
                        .map_err(|error| error.to_string())?;
                    let pending = oauth.begin(&redirect_uri);
                    let authorize_url = pending.authorize_url.clone();
                    Ok::<_, String>((authorize_url, pending, listener, oauth))
                }
            });
            let (authorize_url, pending, listener, oauth) = match prepared.await {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => {
                    this.update(cx, |state, cx| {
                        clear_google_connect_if(state, generation);
                        state.raise_notice(error, cx);
                    })
                    .ok();
                    return;
                }
                Err(_) => {
                    this.update(cx, |state, cx| {
                        clear_google_connect_if(state, generation);
                        state.raise_notice(tr("settings.calendar.sign_in_start_failed"), cx);
                    })
                    .ok();
                    return;
                }
            };
            let still_current = this
                .update(cx, |state, cx| {
                    if state.google_connect_generation != generation {
                        return false;
                    }
                    state.google_connect_pending = Some(authorize_url.clone());
                    crate::external_browser::open_url(cx, &state.store, &authorize_url);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let finished = runtime::spawn(async move {
                finish_google_connect(oauth, pending, listener, store).await
            });
            match finished.await {
                Ok(Ok(email)) => {
                    this.update(cx, |state, cx| {
                        if state.google_connect_generation != generation {
                            return;
                        }
                        state.google_connect_pending = None;
                        let mut args = std::collections::HashMap::new();
                        args.insert("email".to_owned(), email);
                        state.set_own_hidden(false);
                        state.raise_notice(tr_args("settings.calendar.connected", &args), cx);
                        state.refresh_calendar(cx);
                        cx.notify();
                    })
                    .ok();
                }
                Ok(Err(error)) => {
                    this.update(cx, |state, cx| {
                        if state.google_connect_generation != generation {
                            return;
                        }
                        state.google_connect_pending = None;
                        state.raise_notice(error, cx);
                        cx.notify();
                    })
                    .ok();
                }
                Err(_) => {
                    this.update(cx, |state, cx| {
                        if state.google_connect_generation != generation {
                            return;
                        }
                        state.google_connect_pending = None;
                        state.raise_notice(tr("settings.calendar.sign_in_cancelled"), cx);
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }
}

fn clear_google_connect_if(state: &mut CalendarState, generation: u64) {
    if state.google_connect_generation == generation {
        state.google_connect_pending = None;
    }
}

async fn finish_google_connect(
    oauth: GoogleOAuth,
    pending: chatsvc::AuthPending,
    listener: tokio::net::TcpListener,
    store: std::sync::Arc<store::Store>,
) -> Result<String, String> {
    let code = wait_for_code(&pending, listener)
        .await
        .map_err(|error| error.to_string())?;
    let bundle = exchange_code(&oauth, &pending, &code)
        .await
        .map_err(|error| error.to_string())?;
    let client = GoogleCalendar::new(bundle.access_token.clone());
    let list = client
        .list_calendars()
        .await
        .map_err(|error| error.to_string())?;
    let mut calendars = parse_calendar_list(&list)
        .into_iter()
        .map(|(id, summary, primary)| GoogleCalendarInfo {
            id,
            summary,
            selected: true,
            primary,
        })
        .collect::<Vec<_>>();
    if calendars.is_empty() {
        calendars.push(GoogleCalendarInfo {
            id: "primary".into(),
            summary: tr("settings.calendar.primary"),
            selected: true,
            primary: true,
        });
    }
    let email = calendars
        .iter()
        .find(|calendar| calendar.primary)
        .map(|calendar| calendar.summary.clone())
        .unwrap_or_else(|| "Google".into());
    let account = GoogleAccount {
        id: Uuid::new_v4().to_string(),
        email: email.clone(),
        calendars,
        tokens: GoogleTokenSet {
            access_token: bundle.access_token,
            refresh_token: bundle.refresh_token,
            expires_at: Utc::now().timestamp() + bundle.expires_in.max(60),
        },
    };
    store::update_calendar_accounts(&store, |mut accounts| {
        accounts.connect_google(account);
        Some(accounts)
    })
    .map_err(|error| describe_store(&error))?;
    Ok(email)
}

#[cfg(test)]
mod own_calendar_tests {
    use super::*;

    #[test]
    fn turning_the_own_calendars_off_reaches_every_source() {
        let mut accounts = CalendarAccounts {
            outlook_calendars: vec![store::OutlookCalendarInfo::new(
                "holidays", "Holidays", false,
            )],
            ics_subscriptions: vec![store::IcsSubscription {
                id: "ics".into(),
                url: "https://example.com/a.ics".into(),
                summary: "Feed".into(),
                selected: true,
            }],
            ..CalendarAccounts::default()
        };
        assert!(own_calendars_shown(&accounts));
        turn_own_calendars_off(&mut accounts);
        assert!(!own_calendars_shown(&accounts));
    }

    #[gpui_kit::test]
    fn my_calendars_leaves_the_shared_ones_alone(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let mut accounts = store::load_calendar_accounts(&store);
        let mut shared = store::OutlookCalendarInfo::new("support", "Support", false);
        shared.shared = true;
        shared.selected = false;
        accounts.outlook_calendars = vec![
            store::OutlookCalendarInfo::new("holidays", "Holidays", false),
            shared,
        ];
        store::save_calendar_accounts(&store, &accounts).unwrap();
        let mode = crate::app_state::Mode::default();
        let (_app, calendar) = crate::test_support::calendar_with(store, mode, cx);
        let ticked = |cx: &mut gpui_kit::TestAppContext| -> Vec<bool> {
            calendar.read_with(cx, |state, _| {
                let calendars = state.calendar_accounts().outlook_calendars;
                calendars.iter().map(|it| it.selected).collect()
            })
        };
        calendar.update(cx, |state, cx| {
            state.set_outlook_calendars_selected(false, true, cx)
        });
        assert_eq!(ticked(cx), [true, false]);
        calendar.update(cx, |state, cx| {
            state.set_shared_calendars_selected(true, cx)
        });
        assert_eq!(ticked(cx), [true, true]);
        calendar.update(cx, |state, cx| {
            state.set_outlook_calendars_selected(false, false, cx)
        });
        assert_eq!(ticked(cx), [false, true]);
    }

    #[gpui_kit::test]
    fn the_box_of_a_caldav_account_ticks_all_its_calendars(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let calendar = |id: &str, selected| store::CalDavCalendarInfo {
            id: id.into(),
            summary: id.into(),
            selected,
            writable: true,
            color: None,
        };
        let account = |id: &str| store::CalDavAccount {
            id: id.into(),
            url: "https://example.com".into(),
            username: "dana".into(),
            display_name: String::new(),
            calendars: vec![calendar("home", true), calendar("club", false)],
            user_addresses: Vec::new(),
            schedule_outbox: None,
        };
        let mut accounts = store::load_calendar_accounts(&store);
        accounts.caldav_accounts = vec![account("first"), account("second")];
        store::save_calendar_accounts(&store, &accounts).unwrap();
        let mode = crate::app_state::Mode::default();
        let (_app, state) = crate::test_support::calendar_with(store, mode, cx);
        for on in [true, false] {
            state.update(cx, |state, cx| {
                state.set_caldav_account_selected("first", on, cx)
            });
            let ticked = state.read_with(cx, |state, _| {
                let accounts = state.calendar_accounts().caldav_accounts;
                let calendars = accounts.into_iter().flat_map(|account| account.calendars);
                calendars.map(|it| it.selected).collect::<Vec<_>>()
            });
            assert_eq!(ticked, [on, on, true, false]);
        }
    }

    #[gpui_kit::test]
    fn the_command_ticks_a_calendar_only_when_it_is_not(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::{AppEvent, Mode};
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let mut accounts = store::load_calendar_accounts(&store);
        accounts.outlook_calendars = vec![store::OutlookCalendarInfo {
            id: "team".into(),
            name: "Team".into(),
            group: true,
            selected: false,
            shared: false,
            no_access: false,
        }];
        store::save_calendar_accounts(&store, &accounts).unwrap();
        let (app, calendar) =
            crate::test_support::calendar_with(store.clone(), Mode::default(), cx);
        let ticked = |cx: &mut gpui_kit::TestAppContext, shown: bool| {
            app.update(cx, |_, cx| {
                let calendar_id = "team".to_owned();
                cx.emit(AppEvent::ShowCalendar { calendar_id, shown })
            });
            calendar.read_with(cx, |state, _| {
                let accounts = state.calendar_accounts();
                let mut calendars = accounts.outlook_calendars.into_iter();
                calendars.find(|it| it.id == "team").unwrap().selected
            })
        };
        for shown in [true, true, false, false, true] {
            assert_eq!(ticked(cx, shown), shown);
        }
    }
}

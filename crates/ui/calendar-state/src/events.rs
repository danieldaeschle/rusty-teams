//! Changes to single events: reply, delete, details and the card.

use chatsvc::{CalendarEvent, Reply, ResponseType};
use gpui_kit::Context;

use crate::call::calendar::same_source_event;
use crate::call::schedule::response_for;
use crate::runtime;
use crate::{CalendarState, OpenEventCard};

const AGENDA_KEYS: [&str; 4] = ["body", "bodyContent", "bodyContentType", "bodyPreview"];

impl CalendarState {
    fn apply_calendar_event_details(
        &mut self,
        event_key: &str,
        details: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        // A change on its way to Outlook is newer than these details.
        let own = self
            .calendar_changes_in_flight
            .contains(event_key)
            .then(|| self.event(event_key, cx))
            .flatten();
        let week = &mut self.calendar_week;
        for event in week
            .events
            .iter_mut()
            .chain(week.source_events.iter_mut())
            .chain(week.restored_events.iter_mut())
            .filter(|event| event.object_id == event_key)
        {
            chatsvc::apply_event_details(event, details);
        }
        self.update_app(cx, |state, cx| {
            state.apply_agenda_details(event_key, details, cx)
        });
        if let Some(own) = own {
            self.edit_calendar_event(
                event_key,
                |event| {
                    event.show_as = own.show_as;
                    event.reminder = own.reminder;
                    event.categories = own.categories.clone();
                },
                cx,
            );
        }
        self.report_grid(cx);
        cx.notify();
    }

    fn set_event_response(
        &mut self,
        selected: &CalendarEvent,
        response: ResponseType,
        cx: &mut Context<Self>,
    ) {
        let week = &mut self.calendar_week;
        for event in week
            .events
            .iter_mut()
            .chain(week.source_events.iter_mut())
            .chain(week.restored_events.iter_mut())
            .filter(|event| same_source_event(event, selected))
        {
            event.response = response;
        }
        self.save_calendar_cache();
        self.update_app(cx, |state, cx| {
            state.set_agenda_response(selected, response, cx)
        });
        self.report_grid(cx);
        cx.notify();
    }

    fn remove_calendar_event(&mut self, selected: &CalendarEvent, cx: &mut Context<Self>) {
        let week = &mut self.calendar_week;
        for events in [
            &mut week.events,
            &mut week.source_events,
            &mut week.restored_events,
        ] {
            events.retain(|event| !same_source_event(event, selected));
        }
        self.save_calendar_cache();
        self.update_app(cx, |state, cx| state.remove_agenda_event(selected, cx));
        self.report_grid(cx);
        cx.notify();
    }

    fn restore_calendar_event(&mut self, event: CalendarEvent, cx: &mut Context<Self>) {
        let week = &mut self.calendar_week;
        if !week
            .events
            .iter()
            .any(|existing| same_source_event(existing, &event))
        {
            week.events.push(event.clone());
            if !week
                .source_events
                .iter()
                .chain(week.restored_events.iter())
                .any(|existing| same_source_event(existing, &event))
            {
                week.source_events.push(event.clone());
            }
            week.events.sort_by_key(|item| (item.start, item.end));
            self.save_calendar_cache();
        }
        self.update_app(cx, |state, cx| state.restore_agenda_event(event, cx));
        self.report_grid(cx);
        cx.notify();
    }

    pub fn toggle_rsvp_send_response(&mut self, cx: &mut Context<Self>) {
        self.rsvp_send_response = !self.rsvp_send_response;
        cx.notify();
    }

    pub fn delete_calendar_event(&mut self, event_key: &str, cx: &mut Context<Self>) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.read_only"), cx);
            return;
        }
        let Some(event) = self.event(event_key, cx) else {
            return;
        };
        let snapshot = event.clone();
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        let series = event.series;
        let occurrence_start = event.start;
        self.remove_calendar_event(&snapshot, cx);
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            return;
        };
        let send_updates = self.rsvp_send_response;
        let store = self.store.clone();
        let teams_account = self.account.clone();
        let deleted = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => {
                        launcher
                            .delete_calendar_event(&event_id, ical_uid.as_deref())
                            .await
                    }
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::delete_google_event(
                            &teams_account,
                            &store,
                            &mut accounts,
                            &account,
                            &calendar,
                            &event_id,
                            send_updates,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result.map_err(|error| crate::google_calendar_sync::localize_error(&error))
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let result = crate::caldav_sync::delete_caldav_event(
                            &mut accounts,
                            &account,
                            &event_id,
                            series,
                            occurrence_start,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result
                    }
                    chatsvc::CalendarSource::Ics => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_delete"))
                    }
                    chatsvc::CalendarSource::OutlookOther => Err(app_base::ui_locale::tr(
                        "calls.meeting.err_other_outlook_delete",
                    )),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let ok = deleted.await.is_ok_and(|result| result.is_ok());
            this.update(cx, |state, cx| {
                if ok {
                    // refresh_calendar nudges agenda poll + reloads the week grid.
                    state.refresh_calendar(cx);
                    return;
                }
                state.restore_calendar_event(snapshot, cx);
                state.raise_notice(app_base::ui_locale::tr("calls.notice.delete_failed"), cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn request_calendar_event_peek(&mut self, event: CalendarEvent, cx: &mut Context<Self>) {
        // A card the user opens wins over one still waiting from Activity.
        self.calendar_week.drop_peek_target();
        self.calendar_event_peek_request = Some(event);
        cx.emit(OpenEventCard);
        cx.notify();
    }

    pub fn take_calendar_event_peek_request(&mut self) -> Option<CalendarEvent> {
        self.calendar_event_peek_request.take()
    }

    pub fn enrich_calendar_event(&mut self, event_key: &str, cx: &mut Context<Self>) {
        let Some(event) = self.event(event_key, cx) else {
            return;
        };
        if event.source != chatsvc::CalendarSource::Outlook {
            return;
        }
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            return;
        };
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let fetched = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                launcher
                    .calendar_event_details(&event_id, ical_uid.as_deref())
                    .await
            }
        });
        cx.spawn(async move |this, cx| {
            let details = match fetched.await {
                Ok(Ok(details)) => details,
                Ok(Err(error)) => {
                    crate::diagnostics::record(format!(
                        "calendar peek: details failed for {event_id}: {error}"
                    ));
                    return;
                }
                Err(_) => {
                    crate::diagnostics::record(format!(
                        "calendar peek: details task join failed for {event_id}"
                    ));
                    return;
                }
            };
            let preview_chars = details
                .get("bodyPreview")
                .and_then(|value| value.as_str())
                .map(str::len)
                .or_else(|| {
                    details
                        .pointer("/body/content")
                        .and_then(|value| value.as_str())
                        .map(str::len)
                })
                .or_else(|| {
                    details
                        .get("bodyContent")
                        .and_then(|value| value.as_str())
                        .map(str::len)
                })
                .unwrap_or(0);
            crate::diagnostics::record(format!(
                "calendar peek: details ok for {event_id}, preview_chars={preview_chars}"
            ));
            this.update(cx, |state, cx| {
                state.apply_calendar_event_details(&event_id, &details, cx);
            })
            .ok();
            // Series occurrences often ship empty body/bodyPreview; pull the master agenda.
            let master_id = this
                .update(cx, |state, cx| {
                    let shown = state
                        .calendar_week
                        .events
                        .iter()
                        .find(|event| event.object_id == event_id)
                        .cloned();
                    let event = shown.or_else(|| state.event(&event_id, cx))?;
                    event
                        .body_html
                        .is_none()
                        .then_some(event.series_master_id)?
                })
                .ok()
                .flatten();
            let Some(master_id) = master_id else {
                return;
            };
            let Some(launcher) = this
                .update(cx, |state, cx| state.launcher(cx))
                .ok()
                .flatten()
            else {
                return;
            };
            let master =
                runtime::spawn(
                    async move { launcher.calendar_event_details(&master_id, None).await },
                );
            let Ok(Ok(master_details)) = master.await else {
                return;
            };
            let master_agenda: serde_json::Value = AGENDA_KEYS
                .iter()
                .filter_map(|key| Some(((*key).to_owned(), master_details.get(*key)?.clone())))
                .collect::<serde_json::Map<_, _>>()
                .into();
            this.update(cx, |state, cx| {
                state.apply_calendar_event_details(&event_id, &master_agenda, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn respond_to_event(
        &mut self,
        event_key: &str,
        reply: Reply,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.response_failed"), cx);
            return;
        }
        let Some(event) = self.event(event_key, cx) else {
            return;
        };
        let previous = event.response;
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        self.set_event_response(&event, response_for(reply), cx);
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            return;
        };
        let send_response = self.rsvp_send_response;
        let comment = comment.to_owned();
        let store = self.store.clone();
        let teams_account = self.account.clone();
        let answered = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => {
                        launcher
                            .respond_to_event(
                                &event_id,
                                ical_uid.as_deref(),
                                reply,
                                send_response,
                                &comment,
                            )
                            .await
                    }
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::respond_google_event(
                            &teams_account,
                            &store,
                            &mut accounts,
                            &account,
                            &calendar,
                            &event_id,
                            reply,
                            send_response,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result.map_err(|error| crate::google_calendar_sync::localize_error(&error))
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let href = chatsvc::href_from_object_id(&event_id).to_owned();
                        let result = crate::caldav_sync::respond_caldav_event(
                            &mut accounts,
                            &account,
                            &href,
                            reply,
                        )
                        .await
                        .map(|_| ());
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result
                    }
                    chatsvc::CalendarSource::Ics => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_rsvp"))
                    }
                    chatsvc::CalendarSource::OutlookOther => Err(app_base::ui_locale::tr(
                        "calls.meeting.err_other_outlook_rsvp",
                    )),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let sent = answered.await.is_ok_and(|result| result.is_ok());
            this.update(cx, |state, cx| {
                if sent {
                    state.refresh_calendar(cx);
                    return;
                }
                state.set_event_response(&event, previous, cx);
                state.raise_notice(app_base::ui_locale::tr("calls.notice.response_failed"), cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::{CalendarEvent, CalendarSource, Reply, ResponseType};
    use chrono::{TimeZone as _, Utc};
    use gpui_kit::{Entity, TestAppContext};
    use store::Store;

    use crate::CalendarState;
    use crate::app_state::{AppState, Mode};
    use crate::test_support::calendar_with;

    fn event(id: &str, account: &str) -> CalendarEvent {
        let start = Utc.with_ymd_and_hms(2026, 11, 16, 10, 0, 0).unwrap();
        CalendarEvent {
            object_id: id.into(),
            source: CalendarSource::Google,
            account_id: Some(account.into()),
            calendar_id: Some("calendar".into()),
            start,
            end: start + chrono::Duration::minutes(30),
            response: ResponseType::NotResponded,
            ..Default::default()
        }
    }

    fn in_agenda_and_grid(
        agenda: &[CalendarEvent],
        grid: &[CalendarEvent],
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, Entity<CalendarState>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (app, calendar) = calendar_with(store, Mode::default(), cx);
        app.update(cx, |state, _| state.calendar_events = agenda.to_vec());
        calendar.update(cx, |state, cx| {
            state.calendar_week.events = grid.to_vec();
            state.calendar_week.source_events = grid.to_vec();
            state.report_grid(cx);
        });
        (app, calendar)
    }

    #[gpui_kit::test]
    fn optimistic_calendar_edits_match_the_selected_provider_occurrence(cx: &mut TestAppContext) {
        let selected = event("same-id", "account-a");
        let other = event("same-id", "account-b");
        let (app, calendar) = in_agenda_and_grid(
            std::slice::from_ref(&selected),
            &[selected.clone(), other.clone()],
            cx,
        );
        let agenda =
            |cx: &mut TestAppContext| app.read_with(cx, |state, _| state.calendar_events.clone());

        calendar.update(cx, |state, cx| {
            state.set_event_response(&selected, ResponseType::Accepted, cx);
            assert_eq!(
                state.calendar_week.events[0].response,
                ResponseType::Accepted
            );
            assert_eq!(state.calendar_week.events[1], other);
            assert_eq!(state.calendar_week.source_events[1], other);
        });
        assert_eq!(agenda(cx)[0].response, ResponseType::Accepted);

        calendar.update(cx, |state, cx| {
            state.remove_calendar_event(&selected, cx);
            assert_eq!(state.calendar_week.events, [other.clone()]);
            assert_eq!(state.calendar_week.source_events, [other.clone()]);
        });
        assert!(agenda(cx).is_empty());

        calendar.update(cx, |state, cx| {
            state.restore_calendar_event(selected.clone(), cx);
            assert!(state.calendar_week.events.contains(&other));
            assert!(state.calendar_week.source_events.contains(&selected));
            assert!(state.calendar_week.source_events.contains(&other));
        });
        assert_eq!(agenda(cx), [selected]);
    }

    #[gpui_kit::test]
    fn reminders_see_the_grid_after_every_change(cx: &mut TestAppContext) {
        let only_in_grid = event("grid", "account-a");
        let (app, calendar) = in_agenda_and_grid(&[], std::slice::from_ref(&only_in_grid), cx);
        let grid = |cx: &mut TestAppContext| {
            app.read_with(cx, |state, _| state.grid_events.events.clone())
        };
        assert_eq!(grid(cx), std::slice::from_ref(&only_in_grid));
        calendar.update(cx, |state, cx| {
            state.respond_to_event("grid", Reply::Accept, "", cx)
        });
        assert_eq!(grid(cx)[0].response, ResponseType::Accepted);
        calendar.update(cx, |state, cx| state.delete_calendar_event("grid", cx));
        assert!(grid(cx).is_empty());
    }
}

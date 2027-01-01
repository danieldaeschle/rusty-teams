//! Changes to single events: reply, delete, details and the card.

use chatsvc::{CalendarEvent, Reply, ResponseType};
use gpui_kit::{Context, Task};

use crate::caldav_sync::WriteFailure;
use crate::call::calendar::same_source_event;
use crate::call::schedule::response_for;
use crate::runtime;
use crate::{CalendarState, OpenEventCard};

const AGENDA_KEYS: [&str; 4] = ["body", "bodyContent", "bodyContentType", "bodyPreview"];

impl CalendarState {
    /// Applies details Outlook returned for `event_key`: only Outlook copies take them, as
    /// another provider's event can carry the same raw id. `asked_after` is the number of changes
    /// to the event that had ended when the details were asked for.
    fn apply_calendar_event_details(
        &mut self,
        event_key: &str,
        details: &serde_json::Value,
        asked_after: u64,
        cx: &mut Context<Self>,
    ) {
        // A change on its way to Outlook, or saved since they were asked for, is newer than these
        // details.
        let changed = self.calendar_changes_in_flight.contains(event_key)
            || self.calendar_changes_ended(event_key) != asked_after;
        let own = changed.then(|| self.event(event_key, cx)).flatten();
        let week = &mut self.calendar_week;
        for event in week
            .events
            .iter_mut()
            .chain(week.source_events.iter_mut())
            .chain(week.restored_events.iter_mut())
            .filter(|event| {
                event.object_id == event_key && event.source == chatsvc::CalendarSource::Outlook
            })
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

    /// Sets answers on the loaded copies: `week_changes` on the grid's lists, `agenda_changes` on
    /// the agenda. With `only_from`, only on the copies that still show that answer. Nothing is
    /// saved: an answer under way stays out of the week cache until the server confirms it.
    fn set_event_responses(
        &mut self,
        week_changes: &[(CalendarEvent, ResponseType)],
        agenda_changes: &[(CalendarEvent, ResponseType)],
        only_from: Option<ResponseType>,
        cx: &mut Context<Self>,
    ) {
        let week = &mut self.calendar_week;
        for (selected, response) in week_changes {
            for event in week
                .events
                .iter_mut()
                .chain(week.source_events.iter_mut())
                .chain(week.restored_events.iter_mut())
                .filter(|event| {
                    same_source_event(event, selected)
                        && only_from.is_none_or(|from| event.response == from)
                })
            {
                event.response = *response;
            }
        }
        self.update_app(cx, |state, cx| {
            state.set_agenda_responses(agenda_changes, only_from, cx)
        });
        self.report_grid(cx);
        cx.notify();
    }

    /// Takes `event` out of the agenda and the grid for a delete under way, and returns the
    /// delete's number.
    fn delete_started(&mut self, event: CalendarEvent, cx: &mut Context<Self>) -> u64 {
        let agenda_loads = self.agenda_loads(cx);
        let grid = self.grid_copy(&event);
        let agenda_held = self.app.upgrade().is_some_and(|app| {
            app.read(cx)
                .calendar_events
                .iter()
                .any(|existing| same_source_event(existing, &event))
        });
        self.remove_calendar_event(&event, cx);
        self.deletes_started += 1;
        let number = self.deletes_started;
        // The copies take along what they go back to when replies under way on them fail, where
        // a load has not replaced them.
        let pending = self.pending_replies.get(&copy_key(&event));
        let grid_back = pending
            .and_then(|pending| pending.grid_back)
            .filter(|_| grid.is_some());
        // Without an agenda copy, `event` is the grid's, and goes back as the grid's does.
        let agenda_back = if agenda_held {
            pending
                .and_then(|pending| pending.agenda_back)
                .filter(|(_, loads)| *loads == agenda_loads)
                .map(|(back, _)| back)
        } else {
            grid_back
        };
        self.deletes_under_way.push(DeleteUnderWay {
            number,
            event,
            grid,
            agenda_back,
            grid_back,
        });
        number
    }

    /// Delete `number` is over: what it took out, as replies since left it.
    fn delete_ended(&mut self, number: u64) -> Option<DeleteUnderWay> {
        let at = self
            .deletes_under_way
            .iter()
            .position(|delete| delete.number == number)?;
        Some(self.deletes_under_way.remove(at))
    }

    /// Delete `number` failed: the meeting comes back with the answers replies since left it.
    fn delete_failed(&mut self, number: u64, cx: &mut Context<Self>) {
        if let Some(delete) = self.delete_ended(number) {
            self.restore_calendar_event(delete, cx);
        }
        self.raise_notice(app_base::ui_locale::tr("calls.notice.delete_failed"), cx);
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

    /// The grid's copy of `event`, if it holds one: its own answer and series.
    fn grid_copy(&self, event: &CalendarEvent) -> Option<CalendarEvent> {
        let week = &self.calendar_week;
        week.source_events
            .iter()
            .chain(&week.restored_events)
            .chain(&week.events)
            .find(|copy| same_source_event(copy, event))
            .cloned()
    }

    /// Puts back a meeting a failed delete took out: the agenda gets the deleted copy, the grid its
    /// own copy, or the agenda's when it held none. Each takes along what it goes back to when a
    /// reply still under way on it fails.
    fn restore_calendar_event(&mut self, delete: DeleteUnderWay, cx: &mut Context<Self>) {
        let agenda_loads = self.agenda_loads(cx);
        let agenda_holds = self.app.upgrade().is_some_and(|app| {
            app.read(cx)
                .calendar_events
                .iter()
                .any(|existing| same_source_event(existing, &delete.event))
        });
        let (in_grid, grid_back) = match delete.grid {
            Some(copy) => (copy, delete.grid_back),
            None => (delete.event.clone(), delete.agenda_back),
        };
        let week = &mut self.calendar_week;
        if !week
            .events
            .iter()
            .any(|existing| same_source_event(existing, &in_grid))
        {
            if let Some(pending) = self.pending_replies.get_mut(&copy_key(&in_grid))
                && let Some(back) = grid_back
            {
                pending.grid_back = Some(back);
            }
            week.events.push(in_grid.clone());
            if !week
                .source_events
                .iter()
                .chain(week.restored_events.iter())
                .any(|existing| same_source_event(existing, &in_grid))
            {
                week.source_events.push(in_grid);
            }
            week.events.sort_by_key(|item| (item.start, item.end));
            self.save_calendar_cache();
        }
        if !agenda_holds
            && let Some(pending) = self.pending_replies.get_mut(&copy_key(&delete.event))
            && let Some(back) = delete.agenda_back
        {
            pending.agenda_back = Some((back, agenda_loads));
        }
        self.update_app(cx, |state, cx| state.restore_agenda_event(delete.event, cx));
        self.report_grid(cx);
        cx.notify();
    }

    pub fn toggle_rsvp_send_response(&mut self, cx: &mut Context<Self>) {
        self.rsvp_send_response = !self.rsvp_send_response;
        cx.notify();
    }

    /// Deletes the event, or calls the meeting off with a note to everybody invited. `series` ends
    /// every occurrence of it.
    pub fn delete_calendar_event(
        &mut self,
        event_key: &str,
        series: bool,
        cancel_note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.read_only"), cx);
            return;
        }
        let Some(event) = self.event(event_key, cx) else {
            return;
        };
        let snapshot = event.clone();
        let (event_id, ical_uid) = match event.series_master_id.clone().filter(|_| series) {
            Some(master) => (master, None),
            None => (
                event.object_id.clone(),
                crate::event_change::lookup_uid(&event),
            ),
        };
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            // Only the demo deletes with nothing to send, as it replies.
            if self.mode.demo {
                self.remove_calendar_event(&snapshot, cx);
            } else {
                self.raise_notice(app_base::ui_locale::tr("calls.notice.delete_failed"), cx);
            }
            return;
        };
        let number = self.delete_started(snapshot, cx);
        let send_updates = self.rsvp_send_response;
        let store = self.store.clone();
        let log = self.diagnostics.clone();
        let teams_account = self.account.clone();
        let deleted = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => launcher
                        .delete_calendar_event(
                            &event_id,
                            ical_uid.as_deref(),
                            cancel_note.as_deref(),
                        )
                        .await
                        .map_err(WriteFailure::from),
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let before = accounts.clone();
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::delete_google_event(
                            &log,
                            &teams_account,
                            &store,
                            &mut accounts,
                            &account,
                            &calendar,
                            &event_id,
                            send_updates,
                        )
                        .await;
                        save_written_account(&store, &before, &accounts, &account);
                        result.map_err(|error| {
                            crate::google_calendar_sync::localize_error(&error).into()
                        })
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let before = accounts.clone();
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let result = crate::caldav_sync::delete_caldav_event(
                            &mut accounts,
                            &account,
                            &event_id,
                        )
                        .await;
                        save_written_account(&store, &before, &accounts, &account);
                        result
                    }
                    chatsvc::CalendarSource::Ics | chatsvc::CalendarSource::Personal => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_delete").into())
                    }
                    chatsvc::CalendarSource::OutlookOther => Err(app_base::ui_locale::tr(
                        "calls.meeting.err_other_outlook_delete",
                    )
                    .into()),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let deleted = deleted.await;
            this.update(cx, |state, cx| {
                if let Ok(Ok(())) = deleted {
                    state.delete_ended(number);
                    // refresh_calendar nudges agenda poll + reloads the week grid.
                    state.refresh_calendar(cx);
                    return;
                }
                state.delete_failed(number, cx);
                if let Ok(Err(failure)) = deleted {
                    state.explain_failure("delete", source, failure, cx);
                }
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

    pub fn enrich_calendar_event(&mut self, event_key: &str, cx: &mut Context<Self>) -> Task<()> {
        let Some(event) = self.event(event_key, cx) else {
            return Task::ready(());
        };
        if event.source != chatsvc::CalendarSource::Outlook {
            return Task::ready(());
        }
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            return Task::ready(());
        };
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let asked_after = self.calendar_changes_ended(&event_id);
        let fetched = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                launcher
                    .calendar_event_details(&event_id, ical_uid.as_deref())
                    .await
            }
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let details = match fetched.await {
                Ok(Ok(details)) => details,
                Ok(Err(error)) => {
                    log.record(format!(
                        "calendar peek: details failed for {event_id}: {error}"
                    ));
                    return;
                }
                Err(_) => {
                    log.record(format!(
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
            log.record(format!(
                "calendar peek: details ok for {event_id}, preview_chars={preview_chars}"
            ));
            this.update(cx, |state, cx| {
                state.apply_calendar_event_details(&event_id, &details, asked_after, cx);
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
                state.apply_calendar_event_details(&event_id, &master_agenda, asked_after, cx);
            })
            .ok();
        })
    }

    pub fn respond_to_event(
        &mut self,
        event_key: &str,
        reply: Reply,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        let event = self.event(event_key, cx);
        self.reply_to_event(event, None, reply, comment, cx);
    }

    /// Answers the whole series of `occurrence`, the copy the user opened: its master and the
    /// calendar it lives in say where the answer goes. The lists hold occurrences, rarely the
    /// master.
    pub fn respond_to_series(
        &mut self,
        occurrence: &CalendarEvent,
        reply: Reply,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        // The peek can still hold an occurrence a refresh has removed: the reply then fails, as
        // one for an event no longer loaded does.
        let loaded = self.is_loaded(occurrence, cx);
        let master = answerable_series(occurrence);
        let occurrence = (master.is_some() && loaded).then(|| occurrence.clone());
        self.reply_to_event(occurrence, master, reply, comment, cx);
    }

    /// Whether the agenda or the grid still holds `event`, also as a copy a merged meeting
    /// stands for.
    fn is_loaded(&self, event: &CalendarEvent, cx: &gpui_kit::App) -> bool {
        let week = &self.calendar_week;
        let in_grid = week
            .events
            .iter()
            .chain(&week.source_events)
            .chain(&week.restored_events)
            .any(|other| same_source_event(other, event));
        in_grid
            || self.app.upgrade().is_some_and(|app| {
                app.read(cx)
                    .calendar_events
                    .iter()
                    .any(|other| same_source_event(other, event))
            })
    }

    /// Shows `answer` on every loaded copy that `answered` picks, and returns what puts them back.
    fn show_reply(
        &mut self,
        answered: impl Fn(&CalendarEvent) -> bool,
        answer: ResponseType,
        cx: &mut Context<Self>,
    ) -> ReplyShown {
        let agenda_loads = self.agenda_loads(cx);
        let agenda: Vec<CalendarEvent> = self
            .app
            .upgrade()
            .map(|app| app.read(cx).calendar_events.clone())
            .unwrap_or_default();
        let week = &self.calendar_week;
        let grid = || {
            week.events
                .iter()
                .chain(&week.source_events)
                .chain(&week.restored_events)
        };
        // A meeting a delete under way took out is answered too, for when the delete fails.
        let deleted = || {
            self.deletes_under_way
                .iter()
                .flat_map(|delete| std::iter::once(&delete.event).chain(delete.grid.as_ref()))
        };
        // The answer shows on every copy of a picked event, also one `answered` passed over (an
        // agenda copy that lacks the series master): each side keeps all of its copies' answers.
        let picked: Vec<&CalendarEvent> = agenda
            .iter()
            .chain(grid())
            .chain(deleted())
            .filter(|other| answered(other))
            .collect();
        let is_picked =
            |other: &CalendarEvent| picked.iter().any(|event| same_source_event(event, other));
        let in_agenda: Answers = agenda
            .iter()
            .filter(|other| is_picked(other))
            .map(|other| (other.clone(), other.response))
            .collect();
        let in_grid: Answers = grid()
            .filter(|other| is_picked(other))
            .map(|other| (other.clone(), other.response))
            .collect();
        let in_deletes: Vec<usize> = self
            .deletes_under_way
            .iter()
            .enumerate()
            .filter(|(_, delete)| is_picked(&delete.event))
            .map(|(at, _)| at)
            .collect();
        let changes: Answers = in_agenda
            .iter()
            .chain(&in_grid)
            .map(|(other, _)| (other.clone(), answer))
            .collect();
        self.set_event_responses(&changes, &changes, None, cx);
        let (grid_back, agenda_back) = earlier_answers(&in_agenda, &in_grid);
        self.replies_started += 1;
        let number = self.replies_started;
        // The first reply under way on a copy says what it goes back to; one after a load that
        // replaced the copy, too.
        // Replies before this one that are still under way came before the answer it found.
        let back = |earlier: ResponseType| Back {
            answer: earlier,
            settled: number - 1,
        };
        for (copy, earlier) in &grid_back {
            let pending = self.pending_copy(copy, number, answer);
            if pending.grid_back.is_none() {
                pending.grid_back = Some(back(*earlier));
            }
        }
        for (copy, earlier) in &agenda_back {
            let pending = self.pending_copy(copy, number, answer);
            if pending
                .agenda_back
                .is_none_or(|(_, loads)| loads != agenda_loads)
            {
                pending.agenda_back = Some((back(*earlier), agenda_loads));
            }
        }
        // A deleted meeting keeps what it goes back to with its copies, which no load replaces.
        for at in in_deletes {
            let event = self.deletes_under_way[at].event.clone();
            let first = !self.pending_replies.contains_key(&copy_key(&event));
            let delete = &mut self.deletes_under_way[at];
            if first || delete.agenda_back.is_none() {
                delete.agenda_back = Some(back(delete.event.response));
            }
            if let Some(copy) = &mut delete.grid {
                if first || delete.grid_back.is_none() {
                    delete.grid_back = Some(back(copy.response));
                }
                copy.response = answer;
            }
            delete.event.response = answer;
            self.pending_copy(&event, number, answer);
        }
        ReplyShown { number, answer }
    }

    /// The entry of `copy` among the copies replies under way answered, with reply `number` on it.
    fn pending_copy(
        &mut self,
        copy: &CalendarEvent,
        number: u64,
        answer: ResponseType,
    ) -> &mut PendingCopy {
        let pending = self
            .pending_replies
            .entry(copy_key(copy))
            .or_insert_with(|| PendingCopy {
                event: copy.clone(),
                replies: Vec::new(),
                grid_back: None,
                agenda_back: None,
            });
        if pending
            .replies
            .last()
            .is_none_or(|(last, _)| *last != number)
        {
            pending.replies.push((number, answer));
        }
        pending
    }

    fn agenda_loads(&self, cx: &gpui_kit::App) -> u64 {
        self.app
            .upgrade()
            .map_or(0, |app| app.read(cx).calendar_loads)
    }

    /// A reply failed. On each copy it answered last, the grid's lists and the agenda each show
    /// the answer of the reply still under way before it, or else their own answer from before
    /// those replies, or the last one that went through. A copy a later reply answered keeps that
    /// answer, and one a load replaced since keeps the server's.
    fn reply_failed(&mut self, shown: ReplyShown, cx: &mut Context<Self>) {
        let agenda_loads = self.agenda_loads(cx);
        let mut grid_changes = Answers::new();
        let mut agenda_changes = Answers::new();
        let deletes = &mut self.deletes_under_way;
        self.pending_replies.retain(|_, pending| {
            let Some(at) = pending
                .replies
                .iter()
                .position(|(number, _)| *number == shown.number)
            else {
                return true;
            };
            pending.replies.remove(at);
            if at < pending.replies.len() {
                return true;
            }
            // The newest reply still under way that came after the answer to go back to.
            let now = |back: Back| {
                pending
                    .replies
                    .iter()
                    .rev()
                    .find(|(number, _)| *number > back.settled)
                    .map_or(back.answer, |(_, answer)| *answer)
            };
            if let Some(back) = pending.grid_back {
                grid_changes.push((pending.event.clone(), now(back)));
            }
            if let Some((back, _)) = pending
                .agenda_back
                .filter(|(_, loads)| *loads == agenda_loads)
            {
                agenda_changes.push((pending.event.clone(), now(back)));
            }
            for delete in deletes
                .iter_mut()
                .filter(|delete| same_source_event(&delete.event, &pending.event))
            {
                if let Some(back) = delete.agenda_back
                    && delete.event.response == shown.answer
                {
                    delete.event.response = now(back);
                }
                if let (Some(back), Some(copy)) = (delete.grid_back, &mut delete.grid)
                    && copy.response == shown.answer
                {
                    copy.response = now(back);
                }
            }
            !pending.replies.is_empty()
        });
        self.set_event_responses(&grid_changes, &agenda_changes, Some(shown.answer), cx);
        // The shown answer was never saved; what it put back is the saved one.
        self.save_calendar_cache();
        self.raise_notice(app_base::ui_locale::tr("calls.notice.response_failed"), cx);
    }

    /// Reply `number` went through: its answer is what a later one that fails goes back to.
    fn reply_went_through(&mut self, number: u64, answer: ResponseType) {
        let deletes = &mut self.deletes_under_way;
        self.pending_replies.retain(|_, pending| {
            let Some(at) = pending
                .replies
                .iter()
                .position(|(started, _)| *started == number)
            else {
                return true;
            };
            pending.replies.remove(at);
            // Its answer is the one to go back to, unless a later reply or load came after it.
            let settle = |back: Back| {
                if number > back.settled {
                    Back {
                        answer,
                        settled: number,
                    }
                } else {
                    back
                }
            };
            pending.grid_back = pending.grid_back.map(settle);
            pending.agenda_back = pending
                .agenda_back
                .map(|(back, loads)| (settle(back), loads));
            for delete in deletes
                .iter_mut()
                .filter(|delete| same_source_event(&delete.event, &pending.event))
            {
                delete.agenda_back = delete.agenda_back.map(settle);
                delete.grid_back = delete.grid_back.map(settle);
            }
            !pending.replies.is_empty()
        });
        // The cache kept the answer from before the reply; it is the confirmed one now, also if
        // the app closes before the reload.
        self.save_calendar_cache();
    }

    /// The grid's answer from before the replies under way on `event`, which is what the cache
    /// keeps until one goes through.
    pub(crate) fn confirmed_answer(&self, event: &CalendarEvent) -> Option<ResponseType> {
        let pending = self.pending_replies.get(&copy_key(event))?;
        pending.grid_back.map(|back| back.answer)
    }

    /// A load replaced the grid's copies in `fresh` with the server's: a failed reply leaves them.
    pub(crate) fn forget_grid_answers(&mut self, fresh: &[CalendarEvent]) {
        for pending in self.pending_replies.values_mut() {
            if fresh
                .iter()
                .any(|event| same_source_event(event, &pending.event))
            {
                pending.grid_back = None;
            }
        }
    }

    /// Sends `reply` for `event`, or for its series when `master` names it. No event says the
    /// reply failed.
    fn reply_to_event(
        &mut self,
        event: Option<CalendarEvent>,
        master: Option<String>,
        reply: Reply,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.response_failed"), cx);
            return;
        }
        let Some(event) = event else {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.response_failed"), cx);
            return;
        };
        let whole_series = master.is_some();
        let event_id = master.clone().unwrap_or_else(|| event.object_id.clone());
        let ical_uid = retry_uid(&event, master.as_deref());
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        // A series reply answers its master and every occurrence loaded from the same calendar;
        // the same series in another account's calendar is that account's to answer.
        let answered = |other: &CalendarEvent| match &master {
            Some(master) => {
                other.source == source
                    && other.account_id == account_id
                    && other.calendar_id == calendar_id
                    && (other.object_id == *master
                        || answerable_series(other).as_ref() == Some(master))
            }
            None => same_source_event(other, &event),
        };
        let shown = self.show_reply(answered, response_for(reply), cx);
        let launcher = self.launcher(cx);
        let Some(launcher) = launcher else {
            if self.mode.demo {
                // The answer stays, with nothing to send.
                self.reply_went_through(shown.number, shown.answer);
            } else {
                // No connection yet, as before the session is ready: nothing was sent.
                self.reply_failed(shown, cx);
            }
            return;
        };
        let send_response = self.rsvp_send_response;
        let comment = comment.to_owned();
        let store = self.store.clone();
        let log = self.diagnostics.clone();
        let teams_account = self.account.clone();
        let answered = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => launcher
                        .respond_to_event(
                            &event_id,
                            ical_uid.as_deref(),
                            reply,
                            send_response,
                            &comment,
                        )
                        .await
                        .map_err(WriteFailure::from),
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let before = accounts.clone();
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::respond_google_event(
                            &log,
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
                        save_written_account(&store, &before, &accounts, &account);
                        result.map_err(|error| {
                            crate::google_calendar_sync::localize_error(&error).into()
                        })
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let before = accounts.clone();
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let result = crate::caldav_sync::respond_caldav_event(
                            &mut accounts,
                            &account,
                            &event_id,
                            whole_series,
                            reply,
                        )
                        .await
                        .map(|_| ());
                        save_written_account(&store, &before, &accounts, &account);
                        result
                    }
                    chatsvc::CalendarSource::Ics | chatsvc::CalendarSource::Personal => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_rsvp").into())
                    }
                    chatsvc::CalendarSource::OutlookOther => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_other_outlook_rsvp").into())
                    }
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let answered = answered.await;
            this.update(cx, |state, cx| {
                if let Ok(Ok(())) = answered {
                    state.reply_went_through(shown.number, shown.answer);
                    state.refresh_calendar(cx);
                    return;
                }
                state.reply_failed(shown, cx);
                if let Ok(Err(failure)) = answered {
                    state.explain_failure("answer", source, failure, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Logs why a change did not go through, and says it where the notice for every failure would
    /// have the user try again in vain. The reasons of the other providers can name an event or a
    /// person, so those stay out of the log.
    fn explain_failure(
        &mut self,
        change: &str,
        source: chatsvc::CalendarSource,
        failure: WriteFailure,
        cx: &mut Context<Self>,
    ) {
        if source == chatsvc::CalendarSource::CalDav {
            let reason = failure.reason;
            self.diagnostics
                .record(format!("calendar: CalDAV {change} failed: {reason}"));
        }
        if let Some(notice) = failure.notice {
            self.raise_notice(notice, cx);
        }
    }
}

/// What an answer for the whole series of `event` is sent to. A CalDAV occurrence has no
/// `series_master_id`, which also stands for what only Outlook's series can do.
pub fn answerable_series(event: &CalendarEvent) -> Option<String> {
    if event.source == chatsvc::CalendarSource::CalDav {
        return chatsvc::series_from_object_id(&event.object_id).map(str::to_owned);
    }
    event.series_master_id.clone()
}

type Answers = Vec<(CalendarEvent, ResponseType)>;

/// Saves what a provider write changed on account `id` (a refreshed token) into the accounts as
/// they are now. The list read before the write would put back accounts, feeds and settings that
/// changed while it was under way, and older tokens over newer ones.
fn save_written_account(
    store: &store::Store,
    before: &store::CalendarAccounts,
    written: &store::CalendarAccounts,
    id: &str,
) {
    let saved =
        store::update_calendar_accounts(store, |now| written_accounts(now, before, written, id));
    if let Err(error) = saved {
        log::warn!("calendar account not saved after a write: {error}");
    }
}

/// The accounts as they are `now` with account `id` as the write left it, if the write changed it
/// and nothing else changed it meanwhile; `None` leaves them as they are.
fn written_accounts(
    mut now: store::CalendarAccounts,
    before: &store::CalendarAccounts,
    written: &store::CalendarAccounts,
    id: &str,
) -> Option<store::CalendarAccounts> {
    fn swap<T: PartialEq + Clone>(
        now: &mut [T],
        before: &[T],
        written: &[T],
        is_it: impl Fn(&T) -> bool,
    ) -> bool {
        let found = (
            now.iter_mut().find(|account| is_it(account)),
            before.iter().find(|account| is_it(account)),
            written.iter().find(|account| is_it(account)),
        );
        let (Some(now), Some(before), Some(written)) = found else {
            return false;
        };
        if now != before || written == before {
            return false;
        }
        *now = written.clone();
        true
    }
    let google = swap(
        &mut now.google_accounts,
        &before.google_accounts,
        &written.google_accounts,
        |account| account.id == id,
    );
    let caldav = swap(
        &mut now.caldav_accounts,
        &before.caldav_accounts,
        &written.caldav_accounts,
        |account| account.id == id,
    );
    (google || caldav).then_some(now)
}

/// The iCalUId a reply looks its event up by when its id is not found. Graph gives each
/// occurrence its own iCalUId and the lookup lists only masters and single events, so for a
/// series it could find another event, never the master: a series reply has none.
fn retry_uid(event: &CalendarEvent, master: Option<&str>) -> Option<String> {
    event.ical_uid.clone().filter(|_| master.is_none())
}

/// What tells loaded copies apart, as `same_source_event` does.
fn copy_key(event: &CalendarEvent) -> String {
    format!(
        "{:?}|{:?}|{:?}|{}|{}.{}",
        event.source,
        event.account_id,
        event.calendar_id,
        event.object_id,
        event.start.timestamp(),
        event.start.timestamp_subsec_nanos()
    )
}

/// A meeting a delete still under way took out, kept out of the lists: no load replaces it.
#[derive(Debug)]
pub(crate) struct DeleteUnderWay {
    number: u64,
    /// The copy it deleted, as the agenda gets it back.
    event: CalendarEvent,
    /// The grid's copy, with the answer it showed, if the grid held one.
    grid: Option<CalendarEvent>,
    /// What `event` goes back to when the replies under way on it fail.
    agenda_back: Option<Back>,
    /// The same for `grid`.
    grid_back: Option<Back>,
}

/// What a reply changed on screen, to put back if it fails.
struct ReplyShown {
    /// Its place among the replies started.
    number: u64,
    answer: ResponseType,
}

/// A loaded copy that replies still under way answered.
#[derive(Debug)]
pub(crate) struct PendingCopy {
    /// One of its copies, which finds the others in the lists.
    event: CalendarEvent,
    /// The replies under way that answered it, oldest first, with their answers.
    replies: Vec<(u64, ResponseType)>,
    /// What the grid's lists go back to when those replies fail: their answer from before the
    /// first, or the last one that went through. `None` when the grid holds no copy, or a load
    /// replaced its copies.
    grid_back: Option<Back>,
    /// The same for the agenda, with the agenda load (`calendar_loads`) its copies came from.
    agenda_back: Option<(Back, u64)>,
}

/// An answer to go back to.
#[derive(Debug, Clone, Copy)]
struct Back {
    answer: ResponseType,
    /// The replies up to this number came before it: one of them still under way is not shown
    /// again when a later one fails.
    settled: u64,
}

/// What a failed reply puts back: the grid's lists from the grid's earlier copies, the agenda from
/// the agenda's. A copy only one side held has nothing to put back on the other, which the reply
/// did not change: a copy that side shows later came from a load.
fn earlier_answers(
    in_agenda: &[(CalendarEvent, ResponseType)],
    in_grid: &[(CalendarEvent, ResponseType)],
) -> (Answers, Answers) {
    (in_grid.to_vec(), in_agenda.to_vec())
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

    use super::{ReplyShown, retry_uid};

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
            // A reply keeps its answer with nothing to send, as in the demo.
            state.mode.demo = true;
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
            let accepted = [(selected.clone(), ResponseType::Accepted)];
            state.set_event_responses(&accepted, &accepted, None, cx);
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
            let delete = super::DeleteUnderWay {
                number: 0,
                event: selected.clone(),
                grid: None,
                agenda_back: None,
                grid_back: None,
            };
            state.restore_calendar_event(delete, cx);
            assert!(state.calendar_week.events.contains(&other));
            assert!(state.calendar_week.source_events.contains(&selected));
            assert!(state.calendar_week.source_events.contains(&other));
        });
        assert_eq!(agenda(cx), [selected]);
    }

    #[gpui_kit::test]
    fn a_series_reply_answers_the_loaded_occurrences(cx: &mut TestAppContext) {
        // Google copies: two connected accounts can hold the same series.
        let occurrence = |id: &str, master: Option<&str>| CalendarEvent {
            object_id: id.into(),
            series: master.is_some(),
            series_master_id: master.map(str::to_owned),
            response: ResponseType::Tentative,
            source: CalendarSource::Google,
            account_id: Some("me".into()),
            calendar_id: Some("primary".into()),
            ..Default::default()
        };
        let in_account = |account: &str, event: CalendarEvent| CalendarEvent {
            account_id: Some(account.into()),
            ..event
        };
        // The agenda's copy of Monday lacks the master; the opened copy in the grid names it.
        let (app, calendar) = in_agenda_and_grid(
            &[occurrence("monday", None), occurrence("single", None)],
            &[
                occurrence("tuesday", Some("master")),
                occurrence("monday", Some("master")),
            ],
            cx,
        );
        let responses = |cx: &mut TestAppContext| -> Vec<(String, ResponseType)> {
            let agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
            let grid = calendar.read_with(cx, |state, _| state.calendar_week.events.clone());
            agenda
                .iter()
                .chain(&grid)
                .map(|event| (event.object_id.clone(), event.response))
                .collect()
        };
        let notice = |cx: &mut TestAppContext| app.read_with(cx, |state, _| state.notice.is_some());
        let answers = |list: &[(&str, ResponseType)]| -> Vec<(String, ResponseType)> {
            list.iter()
                .map(|(id, response)| ((*id).to_owned(), *response))
                .collect()
        };
        use ResponseType::{Accepted, Declined, Tentative};

        let monday = calendar.read_with(cx, |state, _| state.calendar_week.events[1].clone());
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&monday, Reply::Accept, "", cx)
        });
        assert_eq!(
            responses(cx),
            answers(&[
                ("monday", Accepted),
                ("single", Tentative),
                ("tuesday", Accepted),
                ("monday", Accepted),
            ])
        );
        assert!(!notice(cx));

        // A loaded master answers with its occurrences; the same series in another account's
        // calendar is that account's to answer.
        app.update(cx, |state, _| {
            state.calendar_events.push(occurrence("master", None))
        });
        calendar.update(cx, |state, _| {
            state
                .calendar_week
                .events
                .push(in_account("other", occurrence("other", Some("master"))))
        });
        let tuesday = calendar.read_with(cx, |state, _| state.calendar_week.events[0].clone());
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&tuesday, Reply::Decline, "", cx)
        });
        assert_eq!(
            responses(cx),
            answers(&[
                ("monday", Declined),
                ("single", Tentative),
                ("master", Declined),
                ("tuesday", Declined),
                ("monday", Declined),
                ("other", Tentative),
            ])
        );

        // The other account's copy of the series answers only that account's.
        let other = calendar.read_with(cx, |state, _| state.calendar_week.events[2].clone());
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&other, Reply::Accept, "", cx)
        });
        assert_eq!(responses(cx)[5], ("other".to_owned(), Accepted));
        assert_eq!(
            responses(cx)[..5]
                .iter()
                .filter(|(_, r)| *r == Accepted)
                .count(),
            0
        );

        // An occurrence a refresh removed, which the peek can still show, says the reply failed
        // and answers none of the series.
        let before = responses(cx);
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&occurrence("gone", Some("master")), Reply::Accept, "", cx)
        });
        assert!(notice(cx));
        assert_eq!(responses(cx), before);
        app.update(cx, |state, _| state.notice = None);

        // A recurring occurrence that names no master says the reply failed.
        let lost = CalendarEvent {
            series: true,
            ..occurrence("monday", None)
        };
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&lost, Reply::Accept, "", cx)
        });
        assert!(notice(cx));
        assert_eq!(responses(cx), before);
    }

    fn reply_test_lists(cx: &mut TestAppContext) -> (Entity<AppState>, Entity<CalendarState>) {
        let copy = |id: &str, response| CalendarEvent {
            response,
            ..event(id, "account-a")
        };
        // The agenda's copy of Monday is older than the grid's.
        in_agenda_and_grid(
            &[
                copy("monday", ResponseType::Tentative),
                copy("single", ResponseType::Declined),
            ],
            &[
                copy("monday", ResponseType::NotResponded),
                copy("tuesday", ResponseType::NotResponded),
            ],
            cx,
        )
    }

    fn shown_answers(
        app: &Entity<AppState>,
        calendar: &Entity<CalendarState>,
        cx: &mut TestAppContext,
    ) -> [Vec<(String, ResponseType)>; 3] {
        let answers = |list: &[CalendarEvent]| -> Vec<(String, ResponseType)> {
            list.iter()
                .map(|event| (event.object_id.clone(), event.response))
                .collect()
        };
        let agenda = app.read_with(cx, |state, _| answers(&state.calendar_events));
        let (grid, sources) = calendar.read_with(cx, |state, _| {
            let week = &state.calendar_week;
            (answers(&week.events), answers(&week.source_events))
        });
        [agenda, grid, sources]
    }

    fn answers(list: &[(&str, ResponseType)]) -> Vec<(String, ResponseType)> {
        list.iter()
            .map(|(id, response)| ((*id).to_owned(), *response))
            .collect()
    }

    #[gpui_kit::test]
    fn a_whole_caldav_series_is_answered_and_other_events_are_not(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, NotResponded};
        let event = |id: &str| CalendarEvent {
            object_id: format!("https://dav.example.invalid/{id}"),
            response: NotResponded,
            source: CalendarSource::CalDav,
            account_id: Some("me".into()),
            calendar_id: Some("https://dav.example.invalid/week.ics".into()),
            ..Default::default()
        };
        let monday = event("week.ics#week#20260105T090000Z");
        let next = event("week.ics#week#20260112T090000Z");
        let single = event("week.ics#other");
        assert_eq!(super::answerable_series(&single), None);
        let ids = [&monday, &next, &single].map(|event| event.object_id.clone());
        let (app, calendar) = in_agenda_and_grid(
            std::slice::from_ref(&monday),
            &[monday.clone(), next, single],
            cx,
        );
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&monday, chatsvc::Reply::Accept, "", cx)
        });
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda, answers(&[(&ids[0], Accepted)]));
        assert_eq!(
            grid,
            answers(&[
                (&ids[0], Accepted),
                (&ids[1], Accepted),
                (&ids[2], NotResponded)
            ])
        );
    }

    #[gpui_kit::test]
    fn a_series_whose_dates_cannot_be_read_says_so(cx: &mut TestAppContext) {
        let (app, calendar) = reply_test_lists(cx);
        let notice = |cx: &mut TestAppContext| {
            app.read_with(cx, |state, _| {
                state.notice.as_ref().map(|notice| notice.text.to_string())
            })
        };
        calendar.update(cx, |state, cx| {
            let failure = chatsvc::Error::UnreadableSeries.into();
            state.explain_failure("answer", CalendarSource::CalDav, failure, cx);
        });
        let text = app_base::ui_locale::tr("calls.meeting.err_caldav_series");
        assert_eq!(notice(cx), Some(text));
    }

    #[gpui_kit::test]
    fn a_failed_reply_puts_each_list_back_from_its_own_copies(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, Declined, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        // A copy the grid keeps only among its sources, with its own answer.
        let wednesday = |response| CalendarEvent {
            response,
            ..event("wednesday", "account-a")
        };
        app.update(cx, |state, _| {
            state.calendar_events.push(wednesday(Declined))
        });
        calendar.update(cx, |state, _| {
            state.calendar_week.source_events.push(wednesday(Tentative))
        });
        calendar.update(cx, |state, cx| {
            let shown = state.show_reply(|_| true, Accepted, cx);
            state.reply_failed(shown, cx);
        });
        let [agenda, grid, sources] = shown_answers(&app, &calendar, cx);
        let monday_and_tuesday = [("monday", NotResponded), ("tuesday", NotResponded)];
        assert_eq!(
            agenda,
            answers(&[
                ("monday", Tentative),
                ("single", Declined),
                ("wednesday", Declined)
            ])
        );
        assert_eq!(grid, answers(&monday_and_tuesday));
        assert_eq!(
            sources,
            answers(&[
                monday_and_tuesday[0],
                monday_and_tuesday[1],
                ("wednesday", Tentative)
            ])
        );
        assert!(app.read_with(cx, |state, _| state.notice.is_some()));
    }

    #[gpui_kit::test]
    fn a_failed_reply_leaves_a_later_reply_to_the_server(cx: &mut TestAppContext) {
        use ResponseType::Accepted;
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            let first = state.show_reply(|event| event.object_id == "monday", Accepted, cx);
            // A second reply with the same answer, which may reach the server.
            let _second = state.show_reply(|event| event.object_id == "monday", Accepted, cx);
            state.reply_failed(first, cx);
        });
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda[0], ("monday".to_owned(), Accepted));
        assert_eq!(grid[0], ("monday".to_owned(), Accepted));
        assert!(app.read_with(cx, |state, _| state.notice.is_some()));
    }

    #[gpui_kit::test]
    fn a_failed_reply_puts_back_what_a_later_reply_left_alone(cx: &mut TestAppContext) {
        use ResponseType::{Declined, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            let first = state.show_reply(|event| event.object_id == "monday", Declined, cx);
            // Another event's reply, still under way.
            let _second = state.show_reply(|event| event.object_id == "tuesday", Declined, cx);
            state.reply_failed(first, cx);
        });
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda[0], ("monday".to_owned(), Tentative));
        assert_eq!(
            grid,
            answers(&[("monday", NotResponded), ("tuesday", Declined)])
        );
        assert!(app.read_with(cx, |state, _| state.notice.is_some()));
    }

    #[gpui_kit::test]
    fn overlapping_replies_that_fail_go_back_to_the_answer_before_them(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, Declined, NotResponded, Tentative};
        let monday = |app: &Entity<AppState>, calendar: &Entity<CalendarState>, cx: &mut _| {
            let [agenda, grid, _] = shown_answers(app, calendar, cx);
            (agenda[0].1, grid[0].1)
        };
        let is_monday = |event: &CalendarEvent| event.object_id == "monday";
        // Agenda Tentative, grid not responded, before either reply.
        for later_fails_first in [false, true] {
            let (app, calendar) = reply_test_lists(cx);
            let (first, second) = calendar.update(cx, |state, cx| {
                let first = state.show_reply(is_monday, Accepted, cx);
                (first, state.show_reply(is_monday, Declined, cx))
            });
            let (gone, left) = if later_fails_first {
                (second, first)
            } else {
                (first, second)
            };
            calendar.update(cx, |state, cx| state.reply_failed(gone, cx));
            let still = if later_fails_first {
                Accepted
            } else {
                Declined
            };
            assert_eq!(monday(&app, &calendar, cx), (still, still));
            calendar.update(cx, |state, cx| state.reply_failed(left, cx));
            assert_eq!(monday(&app, &calendar, cx), (Tentative, NotResponded));
        }

        // The earlier reply went through: a later one that fails goes back to its answer.
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            let first = state.show_reply(is_monday, Accepted, cx);
            let second = state.show_reply(is_monday, Declined, cx);
            state.reply_went_through(first.number, first.answer);
            state.reply_failed(second, cx);
        });
        assert_eq!(monday(&app, &calendar, cx), (Accepted, Accepted));
    }

    #[gpui_kit::test]
    fn a_failed_series_reply_puts_back_a_copy_that_lacks_the_master(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        // Only the grid's copies of Monday name the master, as from Outlook's own calendar.
        calendar.update(cx, |state, _| {
            let week = &mut state.calendar_week;
            for event in week.events.iter_mut().chain(week.source_events.iter_mut()) {
                if event.object_id == "monday" {
                    event.series_master_id = Some("master".into());
                }
            }
        });
        calendar.update(cx, |state, cx| {
            let of_series = |event: &CalendarEvent| event.series_master_id.is_some();
            let shown = state.show_reply(of_series, Accepted, cx);
            state.reply_failed(shown, cx);
        });
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda[0], ("monday".to_owned(), Tentative));
        assert_eq!(grid[0], ("monday".to_owned(), NotResponded));
    }

    #[gpui_kit::test]
    fn a_failed_reply_never_shows_a_reply_that_an_answer_came_after(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, Declined, Tentative};
        let is_monday = |event: &CalendarEvent| event.object_id == "monday";
        let monday = |app: &Entity<AppState>, calendar: &Entity<CalendarState>, cx: &mut _| {
            let [agenda, grid, _] = shown_answers(app, calendar, cx);
            (agenda[0].1, grid[0].1)
        };
        // A later reply went through while the first is still under way.
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            let _first = state.show_reply(is_monday, Accepted, cx);
            let second = state.show_reply(is_monday, Declined, cx);
            state.reply_went_through(second.number, second.answer);
            let third = state.show_reply(is_monday, Tentative, cx);
            state.reply_failed(third, cx);
        });
        assert_eq!(monday(&app, &calendar, cx), (Declined, Declined));

        // A load brought the server's Declined while the first is still under way.
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            state.show_reply(is_monday, Accepted, cx);
        });
        let mut agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
        agenda[0].response = Declined;
        app.update(cx, |state, cx| state.apply_calendar(agenda, cx));
        calendar.update(cx, |state, cx| {
            let week = &mut state.calendar_week;
            for event in week.events.iter_mut().chain(week.source_events.iter_mut()) {
                if event.object_id == "monday" {
                    event.response = Declined;
                }
            }
            let loaded = week.source_events.clone();
            state.forget_grid_answers(&loaded);
            let third = state.show_reply(is_monday, Tentative, cx);
            state.reply_failed(third, cx);
        });
        assert_eq!(monday(&app, &calendar, cx), (Declined, Declined));
    }

    #[gpui_kit::test]
    fn a_failed_reply_leaves_the_copies_a_load_replaced(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, NotResponded};
        let (app, calendar) = reply_test_lists(cx);
        let shown = calendar.update(cx, |state, cx| {
            state.show_reply(|event| event.object_id != "single", Accepted, cx)
        });
        // The server already has Accepted for Monday, sent before the reply's error came back.
        let server = |id: &str| CalendarEvent {
            response: Accepted,
            ..event(id, "account-a")
        };
        let agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
        let mut loaded: Vec<CalendarEvent> = agenda.clone();
        loaded[0] = server("monday");
        app.update(cx, |state, cx| state.apply_calendar(loaded, cx));
        calendar.update(cx, |state, cx| {
            state.forget_grid_answers(&[server("monday")]);
            state.reply_failed(shown, cx);
        });
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda[0], ("monday".to_owned(), Accepted));
        // Tuesday was not loaded again: it goes back.
        assert_eq!(
            grid,
            answers(&[("monday", Accepted), ("tuesday", NotResponded)])
        );
    }

    #[gpui_kit::test]
    fn a_series_reply_goes_out_for_a_copy_a_merged_meeting_stands_for(cx: &mut TestAppContext) {
        use ResponseType::Accepted;
        let (app, calendar) = reply_test_lists(cx);
        // Monday is on screen as another copy: the opened one is only among the grid's sources.
        app.update(cx, |state, _| {
            state
                .calendar_events
                .retain(|event| event.object_id != "monday")
        });
        let opened = calendar.update(cx, |state, _| {
            let week = &mut state.calendar_week;
            week.events.retain(|event| event.object_id != "monday");
            let monday = week
                .source_events
                .iter_mut()
                .find(|event| event.object_id == "monday")
                .unwrap();
            monday.series_master_id = Some("master".into());
            monday.clone()
        });
        calendar.update(cx, |state, cx| {
            state.respond_to_series(&opened, Reply::Accept, "", cx)
        });
        assert!(app.read_with(cx, |state, _| state.notice.is_none()));
        let [_, _, sources] = shown_answers(&app, &calendar, cx);
        assert_eq!(sources[0], ("monday".to_owned(), Accepted));
    }

    #[gpui_kit::test]
    fn a_delete_without_a_connection_says_it_failed(cx: &mut TestAppContext) {
        for demo in [false, true] {
            let (app, calendar) = reply_test_lists(cx);
            calendar.update(cx, |state, cx| {
                // Without a launcher: the demo, or signed in before the session is ready.
                state.mode.demo = demo;
                state.delete_calendar_event("tuesday", false, None, cx)
            });
            let notice = app.read_with(cx, |state, _| state.notice.is_some());
            let [_, grid, _] = shown_answers(&app, &calendar, cx);
            let kept = grid.iter().any(|(id, _)| id == "tuesday");
            assert_eq!((notice, kept), (!demo, !demo), "demo {demo}");
        }
    }

    #[gpui_kit::test]
    fn details_asked_for_before_a_saved_change_do_not_undo_it(cx: &mut TestAppContext) {
        let meeting = CalendarEvent {
            source: CalendarSource::Outlook,
            account_id: None,
            calendar_id: None,
            ..event("meeting", "account-a")
        };
        let list = [meeting.clone()];
        let (_app, calendar) = in_agenda_and_grid(&list, &list, cx);
        let categories = |calendar: &gpui_kit::Entity<CalendarState>, cx: &mut TestAppContext| {
            calendar.read_with(cx, |state, cx| {
                state.event("meeting", cx).unwrap().categories.clone()
            })
        };
        let old =
            serde_json::json!({ "categories": ["Blue"], "location": {"displayName": "Room"} });
        calendar.update(cx, |state, cx| {
            state.mode.demo = true;
            let asked_after = state.calendar_changes_ended("meeting");
            let change = chatsvc::EventChange::Categories(vec!["Blue".into(), "Green".into()]);
            state.change_calendar_event(&meeting, change, cx);
            state.apply_calendar_event_details("meeting", &old, asked_after, cx);
            assert_eq!(
                state.event("meeting", cx).unwrap().location.as_deref(),
                Some("Room")
            );
        });
        assert_eq!(categories(&calendar, cx), ["Blue", "Green"]);
        calendar.update(cx, |state, cx| {
            let asked_after = state.calendar_changes_ended("meeting");
            state.apply_calendar_event_details("meeting", &old, asked_after, cx);
        });
        assert_eq!(categories(&calendar, cx), ["Blue"], "asked for afterwards");
    }

    #[gpui_kit::test]
    fn outlook_details_reach_only_outlook_copies(cx: &mut TestAppContext) {
        let google = event("same-id", "account-a");
        let outlook = CalendarEvent {
            source: CalendarSource::Outlook,
            account_id: None,
            calendar_id: None,
            ..google.clone()
        };
        let both = [google.clone(), outlook.clone()];
        let (app, calendar) = in_agenda_and_grid(&both, &both, cx);
        let details = serde_json::json!({ "seriesMasterId": "outlook-master" });
        calendar.update(cx, |state, cx| {
            state.apply_calendar_event_details("same-id", &details, 0, cx)
        });
        let masters = |list: &[CalendarEvent]| -> Vec<(CalendarSource, Option<String>)> {
            list.iter()
                .map(|event| (event.source, event.series_master_id.clone()))
                .collect()
        };
        let expected = vec![
            (CalendarSource::Google, None),
            (CalendarSource::Outlook, Some("outlook-master".to_owned())),
        ];
        let agenda = app.read_with(cx, |state, _| masters(&state.calendar_events));
        let grid = calendar.read_with(cx, |state, _| masters(&state.calendar_week.events));
        assert_eq!(agenda, expected);
        assert_eq!(grid, expected);
    }

    #[gpui_kit::test]
    fn a_reply_without_a_connection_says_it_failed(cx: &mut TestAppContext) {
        let (app, calendar) = reply_test_lists(cx);
        calendar.update(cx, |state, cx| {
            // Signed in, but the session is not ready: no launcher.
            state.mode.demo = false;
            state.respond_to_event("tuesday", Reply::Accept, "", cx)
        });
        assert!(app.read_with(cx, |state, _| state.notice.is_some()));
        let [_, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(grid[1], ("tuesday".to_owned(), ResponseType::NotResponded));
    }

    #[gpui_kit::test]
    fn answers_under_way_stay_out_of_the_cache(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, Declined, NotResponded};
        let (_app, calendar) = reply_test_lists(cx);
        let (store, grid) = calendar.read_with(cx, |state, _| {
            (
                state.store.clone(),
                state.calendar_week.source_events.clone(),
            )
        });
        let from = grid[0].start - chrono::Duration::days(1);
        let to = grid[0].start + chrono::Duration::days(6);
        let rows: Vec<store::CachedCalendarEvent> = grid
            .iter()
            .map(|event| store::CachedCalendarEvent {
                key: event.object_id.clone(),
                start: event.start,
                end: event.end,
                payload: serde_json::to_string(event).unwrap(),
            })
            .collect();
        let keep = (
            from - chrono::Duration::days(400),
            to + chrono::Duration::days(400),
        );
        store
            .replace_calendar_events(from, to, &rows, keep)
            .unwrap();
        let cached_monday = || -> ResponseType {
            store
                .cached_calendar_events(from, to)
                .unwrap()
                .iter()
                .map(|payload| serde_json::from_str::<CalendarEvent>(payload).unwrap())
                .find(|event| event.object_id == "monday")
                .unwrap()
                .response
        };
        // Saves run on a background thread: give one time to land before reading.
        let settled = || {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(25));
                if cached_monday() != NotResponded {
                    break;
                }
            }
            cached_monday()
        };
        let is_monday = |event: &CalendarEvent| event.object_id == "monday";
        let second = calendar.update(cx, |state, cx| {
            state.mode.demo = false;
            state.calendar_week.range = Some((from, to));
            let first = state.show_reply(is_monday, Accepted, cx);
            let second = state.show_reply(is_monday, Declined, cx);
            // The first fails while the second is under way, and the week is saved.
            state.reply_failed(first, cx);
            second
        });
        assert_eq!(settled(), NotResponded);
        calendar.update(cx, |state, _| {
            state.reply_went_through(second.number, second.answer);
        });
        let mut confirmed = NotResponded;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            confirmed = cached_monday();
            if confirmed == Declined {
                break;
            }
        }
        assert_eq!(confirmed, Declined);
    }

    /// Monday's answer in the agenda, the grid's events and its sources.
    fn monday_answers(
        app: &Entity<AppState>,
        calendar: &Entity<CalendarState>,
        cx: &mut TestAppContext,
    ) -> [Option<ResponseType>; 3] {
        shown_answers(app, calendar, cx).map(|list| {
            list.into_iter()
                .find(|(id, _)| id == "monday")
                .map(|(_, response)| response)
        })
    }

    /// Declines Monday from the agenda's copy, then the grid loads Monday with `loaded`, then
    /// Monday is deleted from the agenda, which still shows the reply, and the delete fails.
    fn delete_fails_after_a_load(
        loaded: ResponseType,
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, Entity<CalendarState>, ReplyShown) {
        let (app, calendar) = reply_test_lists(cx);
        // The agenda's Monday is tentative, the grid's not answered.
        let monday = app.read_with(cx, |state, _| state.calendar_events[0].clone());
        let shown = calendar.update(cx, |state, cx| {
            let shown = state.show_reply(
                |event| event.object_id == "monday",
                ResponseType::Declined,
                cx,
            );
            let load = CalendarEvent {
                response: loaded,
                ..monday.clone()
            };
            state.calendar_week.events[0] = load.clone();
            state.calendar_week.source_events[0] = load.clone();
            state.forget_grid_answers(&[load]);
            let declined = CalendarEvent {
                response: ResponseType::Declined,
                ..monday.clone()
            };
            let delete = state.delete_started(declined, cx);
            state.delete_failed(delete, cx);
            shown
        });
        (app, calendar, shown)
    }

    #[gpui_kit::test]
    fn a_failed_delete_puts_back_the_grid_answer_from_the_cache(cx: &mut TestAppContext) {
        use ResponseType::{NotResponded, Tentative};
        // The week opened again from its cache, which kept the answer from before the reply.
        let (app, calendar, shown) = delete_fails_after_a_load(NotResponded, cx);
        assert_eq!(
            monday_answers(&app, &calendar, cx)[1..],
            [Some(NotResponded), Some(NotResponded)]
        );
        calendar.update(cx, |state, cx| state.reply_failed(shown, cx));
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Tentative), Some(NotResponded), Some(NotResponded)]
        );
    }

    #[gpui_kit::test]
    fn a_failed_delete_puts_back_the_grid_answer_from_the_server(cx: &mut TestAppContext) {
        use ResponseType::{Declined, Tentative};
        // A fresh load already read Declined from the server.
        let (app, calendar, shown) = delete_fails_after_a_load(Declined, cx);
        calendar.update(cx, |state, cx| state.reply_failed(shown, cx));
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Tentative), Some(Declined), Some(Declined)]
        );
    }

    #[gpui_kit::test]
    fn a_failed_reply_puts_back_a_copy_the_grid_gained_from_a_failed_delete(
        cx: &mut TestAppContext,
    ) {
        use ResponseType::{Accepted, Declined};
        let (app, calendar) = reply_test_lists(cx);
        // "single" is only in the agenda, declined.
        let single = app.read_with(cx, |state, _| state.calendar_events[1].clone());
        let shown = calendar.update(cx, |state, cx| {
            let shown = state.show_reply(|event| event.object_id == "single", Accepted, cx);
            let accepted = CalendarEvent {
                response: Accepted,
                ..single.clone()
            };
            assert_eq!(state.grid_copy(&accepted), None);
            let delete = state.delete_started(accepted.clone(), cx);
            state.delete_failed(delete, cx);
            assert_eq!(state.confirmed_answer(&accepted), Some(Declined));
            shown
        });
        calendar.update(cx, |state, cx| state.reply_failed(shown, cx));
        let single_in = |list: Vec<(String, ResponseType)>| {
            list.into_iter()
                .find(|(id, _)| id == "single")
                .map(|(_, response)| response)
        };
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(single_in(agenda), Some(Declined));
        assert_eq!(single_in(grid), Some(Declined));
    }

    #[gpui_kit::test]
    fn a_reply_that_fails_during_a_delete_is_not_put_back(cx: &mut TestAppContext) {
        use ResponseType::{Declined, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        let shown = calendar.update(cx, |state, cx| {
            state.show_reply(|event| event.object_id == "monday", Declined, cx)
        });
        // The agenda loads Monday tentative again; the grid still shows the reply.
        let mut loaded = app.read_with(cx, |state, _| state.calendar_events.clone());
        loaded[0].response = Tentative;
        app.update(cx, |state, cx| state.apply_calendar(loaded.clone(), cx));
        // Monday is deleted from the agenda; the reply fails, then the delete.
        calendar.update(cx, |state, cx| {
            assert_eq!(
                state.grid_copy(&loaded[0]).map(|copy| copy.response),
                Some(Declined)
            );
            let delete = state.delete_started(loaded[0].clone(), cx);
            state.reply_failed(shown, cx);
            state.delete_failed(delete, cx);
        });
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Tentative), Some(NotResponded), Some(NotResponded)]
        );
    }

    #[gpui_kit::test]
    fn a_reply_that_fails_during_a_delete_puts_back_both_lists(cx: &mut TestAppContext) {
        use ResponseType::{Declined, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        let monday = app.read_with(cx, |state, _| state.calendar_events[0].clone());
        calendar.update(cx, |state, cx| {
            let shown = state.show_reply(|event| event.object_id == "monday", Declined, cx);
            let declined = CalendarEvent {
                response: Declined,
                ..monday.clone()
            };
            let delete = state.delete_started(declined, cx);
            state.reply_failed(shown, cx);
            state.delete_failed(delete, cx);
        });
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Tentative), Some(NotResponded), Some(NotResponded)]
        );
    }

    #[gpui_kit::test]
    fn a_reply_started_during_a_delete_puts_back_the_deleted_copies(cx: &mut TestAppContext) {
        use ResponseType::{Declined, NotResponded, Tentative};
        let (app, calendar) = reply_test_lists(cx);
        let agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
        let monday = agenda[0].clone();
        let delete = calendar.update(cx, |state, cx| state.delete_started(monday.clone(), cx));
        // An agenda poll brings Monday back before the delete reached the server; the grid still
        // lacks it. Monday is declined from the agenda, the reply fails, then the delete.
        app.update(cx, |state, cx| state.apply_calendar(agenda.clone(), cx));
        calendar.update(cx, |state, cx| {
            let shown = state.show_reply(|event| event.object_id == "monday", Declined, cx);
            state.reply_failed(shown, cx);
            state.delete_failed(delete, cx);
        });
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Tentative), Some(NotResponded), Some(NotResponded)]
        );
    }

    #[gpui_kit::test]
    fn a_reply_that_goes_through_during_a_delete_stays(cx: &mut TestAppContext) {
        use ResponseType::Declined;
        let (app, calendar) = reply_test_lists(cx);
        let agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
        let monday = agenda[0].clone();
        calendar.update(cx, |state, cx| {
            let delete = state.delete_started(monday.clone(), cx);
            // A series reply from Tuesday answers the deleted Monday too.
            let shown = state.show_reply(
                |event| ["monday", "tuesday"].contains(&event.object_id.as_str()),
                Declined,
                cx,
            );
            state.reply_went_through(shown.number, Declined);
            state.delete_failed(delete, cx);
        });
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Declined), Some(Declined), Some(Declined)]
        );
    }

    #[gpui_kit::test]
    fn an_agenda_poll_leaves_a_deleted_copy_to_its_reply(cx: &mut TestAppContext) {
        use ResponseType::{Declined, NotResponded};
        let (app, calendar) = reply_test_lists(cx);
        // Tuesday is only in the grid, outside the agenda's days.
        let tuesday = calendar.read_with(cx, |state, _| state.calendar_week.events[1].clone());
        let shown = calendar.update(cx, |state, cx| {
            let delete = state.delete_started(tuesday.clone(), cx);
            // The series is declined from Monday, which answers the deleted Tuesday too.
            let shown = state.show_reply(
                |event| ["monday", "tuesday"].contains(&event.object_id.as_str()),
                Declined,
                cx,
            );
            (shown, delete)
        });
        // An agenda poll comes back before the reply fails, then the delete fails.
        let agenda = app.read_with(cx, |state, _| state.calendar_events.clone());
        app.update(cx, |state, cx| state.apply_calendar(agenda, cx));
        calendar.update(cx, |state, cx| {
            state.reply_failed(shown.0, cx);
            state.delete_failed(shown.1, cx);
        });
        let tuesday_in = |list: Vec<(String, ResponseType)>| {
            list.into_iter()
                .find(|(id, _)| id == "tuesday")
                .map(|(_, response)| response)
        };
        let [agenda, grid, sources] = shown_answers(&app, &calendar, cx);
        assert_eq!(tuesday_in(agenda), Some(NotResponded));
        assert_eq!(tuesday_in(grid), Some(NotResponded));
        assert_eq!(tuesday_in(sources), Some(NotResponded));
    }

    #[gpui_kit::test]
    fn a_deleted_meeting_keeps_the_series_only_the_grid_knew(cx: &mut TestAppContext) {
        use ResponseType::Declined;
        let (app, calendar) = reply_test_lists(cx);
        // Only the grid's copies name the series master; the agenda's Monday lacks it.
        calendar.update(cx, |state, _| {
            let week = &mut state.calendar_week;
            for event in week.events.iter_mut().chain(week.source_events.iter_mut()) {
                event.series_master_id = Some("master".into());
            }
        });
        let monday = app.read_with(cx, |state, _| state.calendar_events[0].clone());
        calendar.update(cx, |state, cx| {
            let delete = state.delete_started(monday.clone(), cx);
            // The series is declined from Tuesday, and the reply goes through; the delete fails.
            let shown = state.show_reply(
                |event| event.series_master_id.as_deref() == Some("master"),
                Declined,
                cx,
            );
            state.reply_went_through(shown.number, Declined);
            state.delete_failed(delete, cx);
        });
        assert_eq!(
            monday_answers(&app, &calendar, cx),
            [Some(Declined), Some(Declined), Some(Declined)]
        );
    }

    #[gpui_kit::test]
    fn a_meeting_only_the_grid_held_comes_back_to_the_agenda_with_its_way_back(
        cx: &mut TestAppContext,
    ) {
        use ResponseType::{Declined, NotResponded};
        for reply_fails_first in [true, false] {
            let (app, calendar) = reply_test_lists(cx);
            // Tuesday is only in the grid; it is declined, then deleted.
            let tuesday = calendar.read_with(cx, |state, _| state.calendar_week.events[1].clone());
            calendar.update(cx, |state, cx| {
                let shown = state.show_reply(|event| event.object_id == "tuesday", Declined, cx);
                let declined = CalendarEvent {
                    response: Declined,
                    ..tuesday.clone()
                };
                let delete = state.delete_started(declined, cx);
                if reply_fails_first {
                    state.reply_failed(shown, cx);
                    state.delete_failed(delete, cx);
                } else {
                    state.delete_failed(delete, cx);
                    state.reply_failed(shown, cx);
                }
            });
            let tuesday_in = |list: Vec<(String, ResponseType)>| {
                list.into_iter()
                    .find(|(id, _)| id == "tuesday")
                    .map(|(_, response)| response)
            };
            let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
            assert_eq!(
                (tuesday_in(agenda), tuesday_in(grid)),
                (Some(NotResponded), Some(NotResponded)),
                "reply fails first: {reply_fails_first}"
            );
        }
    }

    #[gpui_kit::test]
    fn a_failed_reply_leaves_a_copy_the_grid_gained_later(cx: &mut TestAppContext) {
        use ResponseType::{Accepted, Declined};
        let (app, calendar) = reply_test_lists(cx);
        // "single" is only in the agenda, declined.
        let single = app.read_with(cx, |state, _| state.calendar_events[1].clone());
        let shown = calendar.update(cx, |state, cx| {
            let shown = state.show_reply(|event| event.object_id == "single", Accepted, cx);
            // Its week opens with the server's Accepted: the request got there, its answer did
            // not come back.
            let confirmed = CalendarEvent {
                response: Accepted,
                ..single.clone()
            };
            state.calendar_week.events.push(confirmed.clone());
            state.calendar_week.source_events.push(confirmed);
            shown
        });
        calendar.update(cx, |state, cx| state.reply_failed(shown, cx));
        let [agenda, grid, _] = shown_answers(&app, &calendar, cx);
        assert_eq!(agenda[1], ("single".to_owned(), Declined));
        assert_eq!(grid[2], ("single".to_owned(), Accepted));
    }

    #[test]
    fn a_write_saves_only_its_own_account_as_it_found_it() {
        use store::{CalendarAccounts, GoogleAccount, GoogleTokenSet, IcsSubscription};
        let google = |id: &str, access: &str| GoogleAccount {
            id: id.into(),
            email: format!("{id}@example.com"),
            calendars: Vec::new(),
            tokens: GoogleTokenSet {
                access_token: access.into(),
                refresh_token: format!("{id}-refresh"),
                expires_at: 0,
            },
        };
        let before = CalendarAccounts {
            google_accounts: vec![google("a", "old")],
            ics_subscriptions: vec![IcsSubscription {
                id: "feed".into(),
                url: "https://example.com/feed.ics".into(),
                summary: "Feed".into(),
                selected: true,
            }],
            ..CalendarAccounts::default()
        };
        // The write refreshed account a's token.
        let mut written = before.clone();
        written.google_accounts[0].tokens.access_token = "refreshed".into();
        // Meanwhile the user removed the feed and connected account b.
        let mut now = before.clone();
        now.ics_subscriptions.clear();
        now.google_accounts.push(google("b", "b-token"));
        let saved = super::written_accounts(now.clone(), &before, &written, "a").unwrap();
        assert_eq!(saved.google_accounts[0].tokens.access_token, "refreshed");
        assert_eq!(saved.google_accounts[1].id, "b");
        assert!(saved.ics_subscriptions.is_empty());
        // Account a was authorized again meanwhile: its newer tokens stay.
        let mut reauthorized = before.clone();
        reauthorized.google_accounts[0].tokens.refresh_token = "newer".into();
        assert_eq!(
            super::written_accounts(reauthorized, &before, &written, "a"),
            None
        );
        // Account a was removed meanwhile: it is not put back.
        let mut removed = before.clone();
        removed.google_accounts.clear();
        assert_eq!(
            super::written_accounts(removed, &before, &written, "a"),
            None
        );
        // A write that changed nothing saves nothing.
        assert_eq!(super::written_accounts(now, &before, &before, "a"), None);
    }

    #[test]
    fn copies_a_microsecond_apart_are_told_apart() {
        let copy = event("monday", "account-a");
        let later = CalendarEvent {
            start: copy.start + chrono::Duration::microseconds(1),
            ..copy.clone()
        };
        assert_ne!(super::copy_key(&copy), super::copy_key(&later));
    }

    #[test]
    fn a_series_reply_never_looks_its_event_up_by_the_occurrence() {
        let event = CalendarEvent {
            ical_uid: Some("occurrence-uid".into()),
            ..event("monday", "account-a")
        };
        assert_eq!(retry_uid(&event, None).as_deref(), Some("occurrence-uid"));
        assert_eq!(retry_uid(&event, Some("master")), None);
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
        calendar.update(cx, |state, cx| {
            state.delete_calendar_event("grid", false, None, cx)
        });
        assert!(grid(cx).is_empty());
    }

    fn poll(
        app: &Entity<AppState>,
        events: Vec<CalendarEvent>,
        failed_sources: Vec<CalendarSource>,
        cx: &mut TestAppContext,
    ) {
        let start = event("", "").start;
        let load = crate::call::calendar::AgendaLoad {
            events,
            window: start - chrono::Duration::hours(1)..start + chrono::Duration::hours(1),
            failed_sources,
        };
        app.update(cx, |state, cx| {
            state.apply(crate::backend::BackendEvent::Calendar(load), cx)
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn an_event_that_a_poll_found_deleted_does_not_come_back_with_the_closed_calendar(
        cx: &mut TestAppContext,
    ) {
        let deleted = event("deleted", "account-a");
        let (app, calendar) = in_agenda_and_grid(&[], std::slice::from_ref(&deleted), cx);
        let range = (
            deleted.start - chrono::Duration::days(1),
            deleted.start + chrono::Duration::days(1),
        );
        let saved = |cx: &mut TestAppContext| {
            calendar.update(cx, |state, _| {
                state.cache_writer.write_next(&state.store);
                crate::week::cached_events(&state.store, range.0, range.1)
            })
        };
        calendar.update(cx, |state, _| {
            state.mode.demo = false;
            state.calendar_week.range = Some(range);
            state.save_calendar_cache();
        });
        assert_eq!(saved(cx), [deleted]);
        poll(&app, Vec::new(), Vec::new(), cx);
        assert_eq!(saved(cx), []);
        calendar.update(cx, |state, cx| state.report_grid(cx));
        assert!(app.read_with(cx, |state, _| state.grid_events.events.is_empty()));
    }

    #[gpui_kit::test]
    fn the_copies_of_a_deleted_meeting_go_unless_listed_or_not_read(cx: &mut TestAppContext) {
        let copy = |source: CalendarSource| CalendarEvent {
            source,
            ical_uid: Some("standup".into()),
            ..event(source.label(), "account-a")
        };
        let [outlook, google, shared] = [
            CalendarSource::Outlook,
            CalendarSource::Google,
            CalendarSource::OutlookOther,
        ]
        .map(copy);
        let other = event("other", "account-a");
        let copies = [
            outlook.clone(),
            google.clone(),
            shared.clone(),
            other.clone(),
        ];
        let merged = CalendarEvent {
            sources: copies[..3].iter().map(|copy| copy.source).collect(),
            ..outlook
        };
        let outlook_only = CalendarEvent {
            sources: vec![CalendarSource::Outlook],
            ..merged.clone()
        };
        let without_google = vec![shared.clone(), other.clone()];
        let with_google = vec![google.clone(), shared, other.clone()];
        let google_failed = vec![CalendarSource::Google];
        // What the grid shows, what the poll lists, what it could not read, what stays.
        for (shown, listed, failed, kept) in [
            (&merged, vec![other.clone()], vec![], without_google),
            (
                &merged,
                vec![google, other.clone()],
                vec![],
                with_google.clone(),
            ),
            (
                &outlook_only,
                vec![other.clone()],
                google_failed,
                with_google,
            ),
        ] {
            let (app, calendar) = in_agenda_and_grid(&[], std::slice::from_ref(shown), cx);
            calendar.update(cx, |state, _| {
                state.calendar_week.source_events = copies.to_vec()
            });
            poll(&app, listed, failed, cx);
            let left = calendar.read_with(cx, |state, _| state.calendar_week.source_events.clone());
            assert_eq!(left, kept);
            // The reminders read the grid, where the first copy left now stands for the meeting.
            let in_grid = app.read_with(cx, |state, _| state.grid_events.events.clone());
            let ids = |events: &[CalendarEvent]| -> Vec<String> {
                events.iter().map(|event| event.object_id.clone()).collect()
            };
            assert_eq!(ids(&in_grid), ids(&[kept[0].clone(), other.clone()]));
        }
    }
}

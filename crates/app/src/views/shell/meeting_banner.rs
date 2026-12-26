use std::{rc::Rc, sync::Arc, time::Duration};

use calling::meeting::{LiveAttendance, LiveAttendee};
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::{CallModel, TileState, prejoin::BannerRoster};
use crate::i18n::tr;
use crate::theme;
use crate::views::{avatar::person_avatar, widgets::symbol};

pub(super) struct MeetingBanner {
    state: Entity<AppState>,
    roster: Option<Rc<BannerRoster>>,
    tick: Option<Task<()>>,
    _subscription: Subscription,
}

impl MeetingBanner {
    pub(super) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        // Prejoin opens and closes with a state notification, without a call event.
        let subscription = cx.observe(&state, |this, state, cx| {
            let state = state.read(cx);
            if !state.shown
                || state.prejoin.is_some()
                || state.call.is_some()
                || state.call_elsewhere
            {
                this.roster = None;
            }
            if !state.shown {
                this.tick = None;
            } else if this.tick.is_some() || !state.live_meetings.is_empty() || state.call.is_some()
            {
                cx.notify();
            }
        });
        Self {
            state,
            roster: None,
            tick: None,
            _subscription: subscription,
        }
    }
}

fn connected_people(model: &CallModel, own_name: Option<&str>) -> LiveAttendance {
    let mut attendance = LiveAttendance::default();
    // CallModel keeps our identity outside the remote tile list.
    if let Some(mri) = model.own_mri.as_deref().filter(|_| !model.lobby) {
        attendance.count = 1;
        attendance.people.push(LiveAttendee {
            user_id: mri.strip_prefix("8:orgid:").map(str::to_owned),
            name: own_name
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| tr("common.you")),
        });
    }
    for tile in &model.tiles {
        if tile.mri.starts_with("28:") || model.own_mri.as_ref() == Some(&tile.mri) {
            continue;
        }
        let people = match tile.state {
            TileState::Present => {
                attendance.count += 1;
                &mut attendance.people
            }
            TileState::InLobby if model.can_admit() && model.waiting_guests.is_none() => {
                attendance.lobby.count += 1;
                &mut attendance.lobby.people
            }
            _ => continue,
        };
        if !tile.name.trim().is_empty() {
            people.push(LiveAttendee {
                user_id: tile.user_id.clone(),
                name: tile.name.clone(),
            });
        }
    }
    if model.can_admit()
        && let Some(waiting) = &model.waiting_guests
    {
        attendance.lobby = waiting.clone();
    }
    attendance
}

impl Render for MeetingBanner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(displayed) = self.state.update(cx, |state, _| state.displayed_meeting()) else {
            self.roster = None;
            self.tick = None;
            return div().into_any_element();
        };
        let target = displayed.target;
        let title = displayed.title;
        let started_at = displayed.started_at;
        // Sample on the banner's existing clock. No subscriptions are needed
        // for channels that only have a camera icon in the sidebar.
        self.roster = displayed.roster;
        let observed = self.roster.as_ref().and_then(|roster| roster.snapshot());
        if let Some(attendance) = &observed {
            let ids = attendance
                .people
                .iter()
                .take(2)
                .filter_map(|p| p.user_id.clone())
                .collect();
            self.state
                .update(cx, |state, cx| state.request_avatars(ids, cx));
        }
        let state = self.state.read(cx);
        let active = state.call.as_ref().map(|call| call.id);
        let roster = state
            .call
            .as_ref()
            .map(|call| {
                Arc::new(connected_people(
                    &call.model,
                    state
                        .directory
                        .me
                        .as_ref()
                        .map(|me| me.display_name.as_str()),
                ))
            })
            .or(observed)
            .or_else(|| {
                target
                    .as_ref()
                    .and_then(|(thread, _)| state.running_meeting(thread))
                    .map(|live| Arc::new(live.attendance.clone()))
            })
            .unwrap_or_default();
        let shown = roster.people.len().min(roster.count).min(2);
        let mut faces = h_flex().flex_none();
        for (index, person) in roster.people.iter().take(shown).enumerate() {
            faces = faces.child(div().ml(px(if index == 0 { 0. } else { -6. })).child(
                person_avatar(
                    &state.directory,
                    person.user_id.as_deref(),
                    &person.name,
                    24.,
                ),
            ));
        }
        if roster.count > shown {
            faces = faces.child(
                h_flex()
                    .ml(px(-6.))
                    .min_w(px(24.))
                    .h(px(24.))
                    .px(px(4.))
                    .justify_center()
                    .rounded_full()
                    .bg(theme::background())
                    .text_size(theme::text_caption())
                    .child(format!("+{}", roster.count - shown)),
            );
        }
        let lobby = (roster.lobby.count > 0).then(|| {
            app_widgets::views::attendance::lobby_indicator(self.state.clone(), roster.clone())
        });
        let faces = if shown == 0 {
            faces.into_any_element()
        } else {
            app_widgets::views::attendance::people_popover(
                "banner-people",
                self.state.clone(),
                roster,
                Button::new("banner-people-button")
                    .ghost()
                    .compact()
                    .accessibility_label(tr("calls.prejoin.in_meeting"))
                    .h(px(28.))
                    .child(faces),
            )
        };
        let clock = started_at.map(|start| {
            let seconds = (chrono::Utc::now().timestamp() - start).max(0);
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        });
        // Only repaint this strip while a meeting is live. Recheck expiry on each tick.
        if self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        h_flex()
            .debug_selector(|| "shell/live-meeting".into())
            .flex_none()
            .h(px(34.))
            .px(px(12.))
            .gap(px(12.))
            .bg(theme::bubble_own())
            .text_color(theme::text())
            .text_size(theme::text_body())
            .child(
                h_flex()
                    .size(px(24.))
                    .flex_none()
                    .rounded(px(4.))
                    .justify_center()
                    .bg(theme::accent())
                    .child(symbol("meeting_live", 16., theme::on_accent())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(lobby)
            .children(clock.map(|text| {
                // Reserve the same space even if the font lacks tabular digits.
                let extra_hours = text.len().saturating_sub("00:00:00".len());
                div()
                    .flex_none()
                    .w(px(64. + 9. * extra_hours as f32))
                    .text_right()
                    .whitespace_nowrap()
                    .font_features(FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)])))
                    .child(text)
            }))
            .child(faces)
            .child(
                Button::new("live-meeting-join")
                    .primary()
                    .rounded(px(4.))
                    .h(px(25.))
                    .label(tr(if active.is_some() {
                        "tray.back_to_meeting"
                    } else {
                        "common.join"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let state = this.state.read(cx);
                        let Some((current, _)) = state.meeting_banner() else {
                            return;
                        };
                        if state.call.as_ref().map(|call| call.id) != active {
                            return;
                        }
                        if active.is_some() {
                            if let Some(windows) = super::call_windows(cx)
                                && windows.read(cx).app() == &this.state
                            {
                                windows.update(cx, |windows, cx| windows.return_to_call(cx));
                            }
                        } else if let (Some((thread, post)), Some(live)) = (&target, current)
                            && live.thread_id == *thread
                            && live.message_id == *post
                        {
                            this.state
                                .update(cx, |state, cx| state.join_meeting_call(thread, cx));
                        }
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::connected_people;
    use crate::call::{CallModel, Tile, TileState};

    #[test]
    fn meeting_banner_only_lists_people_actually_in_the_call() {
        let mut model = CallModel::meeting("Planning", false);
        model.state = calling::CallState::Connected {
            since: std::time::Instant::now(),
        };
        for (mri, state) in [
            ("8:orgid:ana", TileState::Present),
            ("8:orgid:bo", TileState::InLobby),
            ("8:orgid:cam", TileState::Invited),
            ("8:orgid:dee", TileState::Left),
            ("28:bot", TileState::Present),
        ] {
            let mut tile = Tile::invited(mri, mri);
            tile.state = state;
            model.tiles.push(tile);
        }
        let attendance = connected_people(&model, None);
        assert_eq!(attendance.count, 1);
        assert_eq!(attendance.people[0].name, "8:orgid:ana");
        assert_eq!(attendance.lobby.count, 0);
        model.can_end_meeting = true;
        model.own_mri = Some("8:orgid:me".into());
        let organizer = connected_people(&model, Some("Mara"));
        assert_eq!(organizer.count, 2);
        assert_eq!(organizer.people[0].name, "Mara");
        assert_eq!(organizer.people[0].user_id.as_deref(), Some("me"));
        assert_eq!(organizer.lobby.count, 1);
        assert_eq!(organizer.lobby.people[0].name, "8:orgid:bo");
        for count in [3, 0] {
            model.apply(calling::CallUpdate::WaitingGuests(
                calling::call::prejoin::Lobby {
                    count,
                    people: vec![],
                },
            ));
            assert_eq!(connected_people(&model, None).lobby.count, count);
            model.can_end_meeting = false;
            assert_eq!(connected_people(&model, None).lobby.count, 0);
            model.can_end_meeting = true;
        }
    }
}

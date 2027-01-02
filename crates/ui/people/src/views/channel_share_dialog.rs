use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::channel_share::{OwnTeam, refusal_text};
use teams_core::{ChannelShare, ReceivedInvitation, ShareProblem, ShareRefusal, team_avatar_key};

use super::avatar::team_avatar;
use super::new_chat::{NewChatDraft, Pick};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_RADIUS: f32 = 6.;
const LIST_HEIGHT: f32 = 280.;
const ROW_HEIGHT: f32 = 44.;
const AVATAR_SIZE: f32 = 28.;

/// Whom the people of the field are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharePeople {
    Members,
    /// Each of them accepts for a team of theirs.
    TeamOwners,
}

struct SharePeopleForm {
    app: Entity<AppState>,
    channel_id: String,
    kind: SharePeople,
    people: Entity<NewChatDraft>,
    sending: bool,
    problems: Vec<String>,
    _picked: Subscription,
}

fn refusal_lines(
    kind: SharePeople,
    channel: &str,
    refused: &[ShareRefusal],
    picks: &[Pick],
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if kind == SharePeople::Members {
        let (failed, total) = (refused.len().to_string(), picks.len().to_string());
        let values = [
            ("failed", failed.as_str()),
            ("total", total.as_str()),
            ("channel", channel),
        ];
        lines.push(tr_with("channel_share.not_added", &values));
    }
    for refusal in refused {
        if kind == SharePeople::Members && refusal.problem == ShareProblem::Unknown {
            continue;
        }
        let name = (picks.iter())
            .find(|pick| pick.user_id.eq_ignore_ascii_case(&refusal.user_id))
            .map_or("", |pick| pick.name.as_str());
        let reason = refusal_text(refusal.problem, name);
        let line = match name.is_empty() || reason.contains(name) {
            true => reason,
            false => format!("{name}: {reason}"),
        };
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines
}

/// All of them when the answer names somebody that is not among them.
fn refused_picks(refused: &[ShareRefusal], picks: &[Pick]) -> Vec<Pick> {
    let is = |one: &ShareRefusal, pick: &Pick| one.user_id.eq_ignore_ascii_case(&pick.user_id);
    if refused
        .iter()
        .any(|one| !picks.iter().any(|pick| is(one, pick)))
    {
        return picks.to_vec();
    }
    let left = |pick: &&Pick| refused.iter().any(|one| is(one, pick));
    picks.iter().filter(left).cloned().collect()
}

impl SharePeopleForm {
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picks = self.people.read(cx).chips().to_vec();
        if picks.is_empty() || self.sending {
            return;
        }
        let ids = picks.iter().map(|pick| pick.user_id.clone()).collect();
        let with = match self.kind {
            SharePeople::Members => ChannelShare::People(ids),
            SharePeople::TeamOwners => ChannelShare::TeamOwners(ids),
        };
        let sent = (self.app.read(cx)).share_channel(&self.channel_id, with, cx);
        self.sending = true;
        self.problems.clear();
        window.refresh();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = sent.await;
            this.update_in(cx, |form, window, cx| {
                if form.finish(answer, &picks, window, cx) {
                    window.close_dialog_id(dialog_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The people it did not work for stay in the field. Answers whether nobody is left.
    fn finish(
        &mut self,
        answer: Option<Vec<ShareRefusal>>,
        picks: &[Pick],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sending = false;
        let refused = answer.unwrap_or_else(|| {
            let refuse = |pick: &Pick| ShareRefusal {
                user_id: pick.user_id.clone(),
                problem: ShareProblem::Unknown,
            };
            picks.iter().map(refuse).collect()
        });
        let done = refused.is_empty();
        if done {
            let names: Vec<&str> = picks.iter().map(|pick| pick.name.as_str()).collect();
            let notice = match (self.kind, &names[..]) {
                (SharePeople::TeamOwners, _) => tr("channel_share.invited"),
                (SharePeople::Members, [name]) => {
                    tr_with("channel_share.added", &[("name", *name)])
                }
                (SharePeople::Members, names) => {
                    format!(
                        "{}: {}",
                        names.join(", "),
                        tr("channel_share.several_added")
                    )
                }
            };
            (self.app).update(cx, |state, cx| state.raise_notice(notice, None, cx));
        } else {
            let channel = self.app.read(cx).channel_name(&self.channel_id);
            self.problems = refusal_lines(self.kind, &channel.unwrap_or_default(), &refused, picks);
            let left = refused_picks(&refused, picks);
            (self.people).update(cx, |people, cx| people.set_chips(left, cx));
        }
        window.refresh();
        cx.notify();
        done
    }
}

impl Render for SharePeopleForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "share-channel/people".into())
            .gap(px(12.))
            .when(self.kind == SharePeople::TeamOwners, |form| {
                form.child(
                    read_text("share-channel-hint", tr("channel_share.owner_hint"))
                        .text_color(theme::text_soft()),
                )
            })
            .child(
                div()
                    .rounded(px(FIELD_RADIUS))
                    .bg(theme::surface_raised())
                    .child(self.people.clone()),
            )
            .children((!self.problems.is_empty()).then(|| {
                read_news("share-channel-problem", self.problems.join("\n"))
                    .text_color(theme::red_soft())
            }))
    }
}

pub fn open_share_with_people(
    app: &Entity<AppState>,
    channel_id: &str,
    kind: SharePeople,
    window: &mut Window,
    cx: &mut App,
) {
    let channel = app.read(cx).channel_name(channel_id).unwrap_or_default();
    let (title, send) = match kind {
        SharePeople::Members => ("channel_share.title", "channel_share.share"),
        SharePeople::TeamOwners => ("channel_share.invite_title", "channel_share.invite"),
    };
    let (title, send) = (tr_with(title, &[("channel", &channel)]), tr(send));
    let draft_app = app.clone();
    let people = cx.new(|cx| {
        NewChatDraft::new(draft_app, window, cx)
            .compact()
            .people_only()
    });
    let form = cx.new(|cx| SharePeopleForm {
        app: app.clone(),
        channel_id: channel_id.to_owned(),
        kind,
        people: people.clone(),
        sending: false,
        problems: Vec::new(),
        _picked: cx.observe_in(&people, window, |_, _, window, cx| {
            window.refresh();
            cx.notify();
        }),
    });
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (blocked, sending) = {
            let form = form.read(cx);
            let nobody = form.people.read(cx).chips().is_empty();
            (form.sending || nobody, form.sending)
        };
        let confirmed = form.clone();
        let confirm = Button::new("share-channel-confirm")
            .debug_selector(|| "share-channel-confirm".into())
            .primary()
            .label(send.clone())
            .disabled(blocked)
            .on_click(move |_, window, cx| {
                confirmed.update(cx, |form, cx| form.send(window, cx));
            });
        dialog
            .title(title.clone())
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !sending)
            .footer(
                DialogFooter::new()
                    .child(cancel_button(sending))
                    .child(confirm),
            )
    });
    window.defer(cx, move |window, cx| {
        people.update(cx, |draft, cx| draft.focus_query(window, cx));
    });
}

fn cancel_button(sending: bool) -> Button {
    Button::new("share-channel-cancel")
        .label(tr("common.cancel"))
        .disabled(sending)
        .on_click(|_, window, cx| window.close_dialog(cx))
}

struct ShareTeamForm {
    app: Entity<AppState>,
    channel_id: String,
    /// The invite the team is picked for, when the channel belongs to somebody else.
    invite_id: Option<String>,
    teams: Vec<OwnTeam>,
    search: Entity<InputState>,
    picked: Option<String>,
    sending: bool,
    failed: bool,
    _typed: Subscription,
}

/// Those whose name starts with the text first, as in Teams.
fn found_teams<'a>(teams: &'a [OwnTeam], query: &str) -> Vec<&'a OwnTeam> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<&OwnTeam> = (teams.iter())
        .filter(|team| team.name.to_lowercase().contains(&query))
        .collect();
    found.sort_by_key(|team| !team.name.to_lowercase().starts_with(&query));
    found
}

impl ShareTeamForm {
    fn pick(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.picked = Some(group_id.to_owned());
        self.failed = false;
        window.refresh();
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = (self.teams.iter()).find(|team| Some(&team.group_id) == self.picked.as_ref());
        let Some(team) = picked.cloned().filter(|_| !self.sending) else {
            return;
        };
        let accepts = self.invite_id.is_some();
        let sent = match &self.invite_id {
            Some(invite) => (self.app).update(cx, |state, cx| {
                state.accept_channel_invite(invite, &team, cx)
            }),
            None => {
                let with = ChannelShare::Team {
                    group_id: team.group_id.clone(),
                    thread_id: team.thread_id.clone(),
                };
                let shared = (self.app.read(cx)).share_channel(&self.channel_id, with, cx);
                cx.background_spawn(async move { shared.await.is_some() })
            }
        };
        self.sending = true;
        window.refresh();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let done = sent.await;
            this.update_in(cx, |form, window, cx| {
                form.sending = false;
                form.failed = !done;
                if done {
                    // The owner of the channel still has to agree to an accepted invite.
                    let notice = match accepts {
                        true => tr("all_teams.owner_approval"),
                        false => tr_with("channel_share.team_added", &[("team", &team.name)]),
                    };
                    (form.app).update(cx, |state, cx| state.raise_notice(notice, None, cx));
                    window.close_dialog_id(dialog_id, cx);
                }
                window.refresh();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn row(&self, index: usize, team: &OwnTeam, cx: &mut Context<Self>) -> AnyElement {
        let picked = self.picked.as_ref() == Some(&team.group_id);
        let (group_id, tag) = (team.group_id.clone(), format!("share-channel-team-{index}"));
        h_flex()
            .id(ElementId::Name(tag.clone().into()))
            .debug_selector(move || tag.clone())
            .flex_none()
            .h(px(ROW_HEIGHT))
            .px(px(8.))
            .gap(px(10.))
            .items_center()
            .rounded(px(FIELD_RADIUS))
            .when(picked, |row| row.bg(theme::popup_hover()))
            .hover(|row| row.bg(theme::row_hover()))
            .button_named(team.name.clone())
            .aria_selected(picked)
            .on_press(cx.listener(move |form, _, window, cx| form.pick(&group_id, window, cx)))
            .child(team_avatar(
                self.app
                    .read(cx)
                    .directory
                    .avatar(&team_avatar_key(&team.group_id)),
                &team.name,
                &team.group_id,
                AVATAR_SIZE,
                FIELD_RADIUS,
            ))
            .child(div().min_w_0().truncate().child(team.name.clone()))
            .into_any_element()
    }
}

impl Render for ShareTeamForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value();
        let found: Vec<OwnTeam> = (found_teams(&self.teams, &query).into_iter())
            .cloned()
            .collect();
        let rows: Vec<AnyElement> = (found.iter().enumerate())
            .map(|(index, team)| self.row(index, team, cx))
            .collect();
        v_flex()
            .debug_selector(|| "share-channel/teams".into())
            .gap(px(12.))
            .child(Input::new(&self.search).aria_label(tr("channel_share.search_team")))
            .child(
                v_flex()
                    .id("share-channel-teams")
                    .h(px(LIST_HEIGHT))
                    .overflow_y_scroll()
                    .gap(px(2.))
                    .when(rows.is_empty(), |list| {
                        list.child(
                            read_news("share-channel-no-team", tr("channel_share.no_results"))
                                .p(px(8.))
                                .text_color(theme::text_muted()),
                        )
                    })
                    .children(rows),
            )
            .when(self.failed, |form| {
                form.child(
                    read_news("share-channel-problem", tr("channel_share.team_refused"))
                        .text_color(theme::red_soft()),
                )
            })
    }
}

pub fn open_share_with_own_team(
    app: &Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let name = app.read(cx).channel_name(channel_id).unwrap_or_default();
    pick_own_team(app, channel_id, name, None, window, cx);
}

/// The user picks which of their teams gets the channel they were invited to.
pub fn open_accept_invite(
    app: &Entity<AppState>,
    invite: &ReceivedInvitation,
    window: &mut Window,
    cx: &mut App,
) {
    let (name, id) = (invite.channel_name.clone(), invite.id.clone());
    if !app.update(cx, |state, cx| state.start_accepting(&id, cx)) {
        return;
    }
    pick_own_team(app, &invite.channel_id, name, Some(id), window, cx);
}

fn pick_own_team(
    app: &Entity<AppState>,
    channel_id: &str,
    channel: String,
    invite_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let loading = (app.read(cx)).load_own_teams_to_share_with(channel_id, cx);
    let (app, channel_id) = (app.clone(), channel_id.to_owned());
    window
        .spawn(cx, async move |cx| {
            let teams = loading.await;
            cx.update(|window, cx| {
                if let Some(id) = &invite_id
                    && !app.update(cx, |state, cx| state.may_pick_team(id, cx))
                {
                    return;
                }
                show_own_teams(app, channel_id, channel, invite_id, teams, window, cx)
            })
            .ok();
        })
        .detach();
}

fn show_own_teams(
    app: Entity<AppState>,
    channel_id: String,
    channel: String,
    invite_id: Option<String>,
    teams: Vec<OwnTeam>,
    window: &mut Window,
    cx: &mut App,
) {
    if teams.is_empty() {
        let title = match invite_id {
            Some(_) => tr("all_teams.no_own_team"),
            None => tr_with("channel_share.all_shared", &[("channel", &channel)]),
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            let close = Button::new("share-channel-close")
                .label(tr("common.close"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            alert
                .title(title.clone())
                .footer(DialogFooter::new().child(close))
        });
        return;
    }
    let title = tr_with("channel_share.pick_team", &[("channel", &channel)]);
    let search =
        cx.new(|cx| InputState::new(window, cx).placeholder(tr("channel_share.search_team")));
    let form = cx.new(|cx| ShareTeamForm {
        app,
        channel_id,
        invite_id,
        teams,
        picked: None,
        sending: false,
        failed: false,
        _typed: cx.subscribe_in(
            &search,
            window,
            |form: &mut ShareTeamForm, _, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    form.picked = None;
                    window.refresh();
                    cx.notify();
                }
            },
        ),
        search: search.clone(),
    });
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (blocked, sending) = {
            let form = form.read(cx);
            let blocked = form.sending || form.failed || form.picked.is_none();
            (blocked, form.sending)
        };
        let confirmed = form.clone();
        let confirm = Button::new("share-channel-confirm")
            .debug_selector(|| "share-channel-confirm".into())
            .primary()
            .label(tr("common.done"))
            .disabled(blocked)
            .on_click(move |_, window, cx| {
                confirmed.update(cx, |form, cx| form.send(window, cx));
            });
        dialog
            .title(title.clone())
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !sending)
            .footer(
                DialogFooter::new()
                    .child(cancel_button(sending))
                    .child(confirm),
            )
    });
    window.defer(cx, move |window, cx| {
        search.update(cx, |input, cx| input.focus(window, cx));
    });
}

#[cfg(test)]
mod tests {
    use state::channel_share::OwnTeam;
    use teams_core::{ShareProblem, ShareRefusal};

    use super::{Pick, SharePeople, found_teams, refusal_lines, refused_picks};

    #[test]
    fn a_refusal_names_the_person_once() {
        let picks = ["Ada", "Ben"].map(|name| Pick {
            user_id: name.to_lowercase(),
            name: name.to_owned(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        });
        let refused = [
            ("ada", ShareProblem::TooManyInvites),
            ("ben", ShareProblem::Unknown),
        ]
        .map(|(user_id, problem)| ShareRefusal {
            user_id: user_id.to_owned(),
            problem,
        });
        assert_eq!(
            refusal_lines(SharePeople::TeamOwners, "Partners", &refused, &picks),
            [
                "Ada can't receive any new invites.",
                "Ben: We couldn't send the invite. Try sending it again later."
            ]
        );
        assert_eq!(
            refusal_lines(SharePeople::Members, "Partners", &refused[1..], &picks),
            ["Couldn't add 1 of 2 members to the Partners channel."]
        );
        let left = |user_id: &str| {
            let refusal = ShareRefusal {
                user_id: user_id.to_owned(),
                problem: ShareProblem::Unknown,
            };
            refused_picks(&[refusal], &picks)
        };
        assert_eq!(left("ADA"), picks[..1]);
        assert_eq!(left(""), picks, "nobody has to be picked again");
    }

    #[test]
    fn teams_that_start_with_the_text_come_first() {
        let team = |name: &str| OwnTeam {
            group_id: name.to_owned(),
            thread_id: name.to_owned(),
            name: name.to_owned(),
        };
        let teams = ["Data platform", "Design", "Platform"].map(team);
        let names = |query: &str| -> Vec<String> {
            let found = found_teams(&teams, query);
            found.into_iter().map(|team| team.name.clone()).collect()
        };
        assert_eq!(names(" plat"), ["Platform", "Data platform"]);
        assert_eq!(names("").len(), 3);
        assert!(names("sales").is_empty());
    }
}

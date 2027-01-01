//! A new post for several channels: its row in the box and the dialog that picks them.
use std::collections::HashSet;

use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{ChannelLock, SidebarTeam};
use teams_core::{MAX_CROSS_POST_CHANNELS, team_avatar_key};

use super::Composer;
use super::reply_limit::option_row;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::avatar::team_avatar;
use crate::views::widgets::symbol;

pub const CROSS_POST_MENU_TAG: &str = "cross-post-menu";
pub const CROSS_POST_TAGS: [&str; 2] = ["cross-post/this-channel", "cross-post/several"];
pub const CROSS_POST_ROW_TAG: &str = "composer/cross-post";
pub const CROSS_POST_PICK_TAG: &str = "composer/cross-post-pick";
pub const CROSS_POST_DIALOG_TAG: &str = "composer/cross-post-dialog";
pub const CROSS_POST_UPDATE_TAG: &str = "composer/cross-post-update";
const DIALOG_WIDTH: f32 = 520.;
const LIST_HEIGHT: f32 = 320.;
const TEAM_HEIGHT: f32 = 40.;
const CHANNEL_HEIGHT: f32 = 32.;
const CHANNEL_INDENT: f32 = 36.;
const TEAM_PICTURE: f32 = 24.;
const CHIP_HEIGHT: f32 = 26.;
const CHIP_PICTURE: f32 = 16.;
const CHIP_MAX_WIDTH: f32 = 240.;
const PICTURE_RADIUS: f32 = 4.;
const ROW_INSET: f32 = 16.;

/// A channel as a chip or a row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Channel {
    id: String,
    name: String,
    kind: Option<&'static str>,
    hidden: bool,
    /// Posting there is for others.
    locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Team {
    id: String,
    name: String,
    channels: Vec<Channel>,
}

fn kind_symbol(membership: Option<&str>) -> Option<&'static str> {
    match membership?.to_ascii_lowercase().as_str() {
        "private" => Some("lock"),
        "shared" => Some("shared_channel"),
        _ => None,
    }
}

/// The teams with their shown channels first. What is archived takes no posts.
fn teams(sidebar: &[SidebarTeam]) -> Vec<Team> {
    let channels = |team: &SidebarTeam| {
        let mut channels: Vec<Channel> = (team.channels.iter())
            .filter_map(|channel| {
                let lock = team.channel_access(&channel.id).post_lock;
                let archived = matches!(
                    lock,
                    Some(ChannelLock::TeamArchived | ChannelLock::ChannelArchived)
                );
                (!archived).then(|| Channel {
                    id: channel.id.clone(),
                    name: channel.name.clone(),
                    kind: kind_symbol(channel.membership_type.as_deref()),
                    hidden: team.hidden_channel_ids.contains(&channel.id),
                    locked: lock.is_some(),
                })
            })
            .collect();
        channels.sort_by_key(|channel| channel.hidden);
        channels
    };
    (sidebar.iter())
        .map(|team| Team {
            id: team.team.id.clone(),
            name: team.team.name.clone(),
            channels: channels(team),
        })
        .filter(|team| !team.channels.is_empty())
        .collect()
}

/// Every channel of a team with the text in its name, and the channels that have it in theirs.
fn found(teams: &[Team], query: &str) -> Vec<Team> {
    let query = query.trim().to_lowercase();
    let has = |name: &str| name.to_lowercase().contains(&query);
    (teams.iter())
        .filter_map(|team| {
            let mut team = team.clone();
            if !has(&team.name) {
                team.channels.retain(|channel| has(&channel.name));
            }
            (!team.channels.is_empty()).then_some(team)
        })
        .collect()
}

fn counted(key: &str, count: usize) -> String {
    match count {
        1 => tr(&format!("{key}_one")),
        count => tr_with(key, &[("count", &count.to_string())]),
    }
}

impl Composer {
    pub(super) fn offers_cross_post(&self, cx: &App) -> bool {
        self.offers_reply_limit(cx) && self.scheduling.is_none()
    }

    /// The further channels of the post, without the one it is written in.
    pub(super) fn cross_post_channels(&self, cx: &App) -> Vec<String> {
        if !self.offers_reply_limit(cx) {
            return Vec::new();
        }
        let mut channels = self.cross_post_channels.clone().unwrap_or_default();
        channels.retain(|channel| Some(channel) != self.conversation_id.as_ref());
        channels
    }

    fn set_cross_post(&mut self, channels: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.cross_post_channels = channels;
        self.cross_post_menu = false;
        self.schedule_draft_save(cx);
        cx.notify();
    }

    pub(super) fn render_cross_post_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.cross_post_menu || !self.offers_cross_post(cx) {
            return None;
        }
        let several = self.cross_post_channels.is_some();
        let option = |for_several: bool, cx: &mut Context<Self>| {
            let label = tr(match for_several {
                false => "cross_post.this_channel",
                true => "cross_post.several_channels",
            });
            let choose = cx.listener(move |this, _: &ClickEvent, window, cx| {
                let channels =
                    for_several.then(|| this.cross_post_channels.clone().unwrap_or_default());
                this.set_cross_post(channels, cx);
                this.focus(window, cx);
            });
            let tag = CROSS_POST_TAGS[usize::from(for_several)];
            option_row(tag, label, several == for_several, true, choose)
        };
        let options = [option(false, cx), option(true, cx)];
        let close = cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.cross_post_menu = false;
            cx.notify();
        });
        let heading = tr("cross_post.several_channels");
        Some(self.option_menu(CROSS_POST_MENU_TAG, heading, options, close))
    }

    pub(super) fn render_cross_post_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.cross_post_channels.is_none() || !self.offers_cross_post(cx) {
            return None;
        }
        let current = self.conversation_id.clone()?;
        let pick = h_flex()
            .id("composer-cross-post-pick")
            .debug_selector(|| CROSS_POST_PICK_TAG.into())
            .icon_button_named(tr("cross_post.select"))
            .size(px(CHIP_HEIGHT))
            .flex_none()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .child(symbol("add", 18., theme::text_muted()))
            .on_press(cx.listener(|this, _, window, cx| this.open_cross_post_dialog(window, cx)));
        let others = self.cross_post_channels(cx);
        let chips: Vec<AnyElement> = std::iter::once(&current)
            .chain(&others)
            .filter_map(|channel_id| self.channel_chip(channel_id, *channel_id != current, cx))
            .collect();
        Some(
            h_flex()
                .id("composer-cross-post")
                .debug_selector(|| CROSS_POST_ROW_TAG.into())
                .group_named(tr("cross_post.channels"))
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .px(px(ROW_INSET))
                .pt(px(8.))
                .children(chips)
                .child(pick)
                .into_any_element(),
        )
    }

    fn channel_chip(
        &self,
        channel_id: &str,
        removable: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.app.read(cx);
        let (team, channel) = (state.sidebar.teams.iter()).find_map(|team| {
            let channel = (team.channels.iter()).find(|channel| channel.id == channel_id)?;
            Some((&team.team, channel))
        })?;
        let name = channel.name.clone();
        let picture = team_avatar(
            state.directory.avatar(&team_avatar_key(&team.id)),
            &team.name,
            &team.id,
            CHIP_PICTURE,
            PICTURE_RADIUS,
        );
        let removed = channel_id.to_owned();
        let remove = removable.then(|| {
            div()
                .id(SharedString::from(format!(
                    "cross-post-remove-{channel_id}"
                )))
                .icon_button_named(format!("{}, {name}", tr("common.remove")))
                .flex_none()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|button| button.bg(theme::popup_hover()))
                .child(symbol("close", 14., theme::text_muted()))
                .on_press(cx.listener(move |this, _, _, cx| {
                    let mut channels = this.cross_post_channels.clone().unwrap_or_default();
                    channels.retain(|channel| *channel != removed);
                    this.set_cross_post(Some(channels), cx);
                }))
        });
        Some(
            h_flex()
                .id(SharedString::from(format!("cross-post-chip-{channel_id}")))
                .h(px(CHIP_HEIGHT))
                .max_w(px(CHIP_MAX_WIDTH))
                .px(px(6.))
                .gap(px(6.))
                .rounded(px(6.))
                .bg(theme::popup_hover())
                .text_size(theme::text_small())
                .child(div().flex_none().child(picture))
                .child(read_text("cross-post-chip-name", name).min_w_0().truncate())
                .children(remove)
                .into_any_element(),
        )
    }

    fn open_cross_post_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.conversation_id.clone() else {
            return;
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("cross_post.search")));
        let picked = self.cross_post_channels(cx);
        let teams = teams(&self.app.read(cx).sidebar.teams);
        let (app, composer) = (self.app.clone(), cx.weak_entity());
        let form = cx.new(|cx| ChannelsForm {
            app,
            composer,
            open: teams
                .first()
                .map(|team| team.id.clone())
                .into_iter()
                .collect(),
            teams,
            current,
            before: picked.clone(),
            picked,
            all_shown: HashSet::new(),
            _typed: cx.subscribe_in(
                &search,
                window,
                |_: &mut ChannelsForm, _, event, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        window.refresh();
                        cx.notify();
                    }
                },
            ),
            search: search.clone(),
        });
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            let confirmed = form.clone();
            let cancel = Button::new("cross-post-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let update = Button::new("cross-post-update")
                .debug_selector(|| CROSS_POST_UPDATE_TAG.into())
                .primary()
                .label(tr("cross_post.update"))
                .disabled(!form.read(cx).is_changed())
                .on_click(move |_, window, cx| {
                    confirmed.update(cx, |form, cx| form.update_post(window, cx));
                });
            dialog
                .title(tr("cross_post.title"))
                .w(px(DIALOG_WIDTH))
                .child(form.clone())
                .on_ok(|_, _, _| false)
                .footer(DialogFooter::new().child(cancel).child(update))
        });
        window.defer(cx, move |window, cx| {
            search.update(cx, |input, cx| input.focus(window, cx));
        });
    }
}

struct ChannelsForm {
    app: Entity<AppState>,
    composer: WeakEntity<Composer>,
    teams: Vec<Team>,
    /// Always part of the post.
    current: String,
    before: Vec<String>,
    picked: Vec<String>,
    open: HashSet<String>,
    /// The teams that also list their hidden channels.
    all_shown: HashSet<String>,
    search: Entity<InputState>,
    _typed: Subscription,
}

impl ChannelsForm {
    fn is_changed(&self) -> bool {
        let set = |ids: &[String]| ids.iter().cloned().collect::<HashSet<_>>();
        set(&self.picked) != set(&self.before)
    }

    fn count(&self) -> usize {
        self.picked.len() + 1
    }

    fn is_full(&self) -> bool {
        self.count() >= MAX_CROSS_POST_CHANNELS
    }

    fn update_post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = self.picked.clone();
        self.composer
            .update(cx, |composer, cx| composer.set_cross_post(Some(picked), cx))
            .ok();
        window.close_dialog(cx);
    }

    fn set_picked(&mut self, channel_id: &str, pick: bool, cx: &mut Context<Self>) {
        self.picked.retain(|id| id != channel_id);
        if pick && !self.is_full() {
            self.picked.push(channel_id.to_owned());
        }
        cx.notify();
    }

    /// The channels of the search that can still be added, `None` when they are too many.
    fn to_add(&self, found: &[Team]) -> Option<Vec<String>> {
        let ids: Vec<String> = (found.iter().flat_map(|team| &team.channels))
            .filter(|channel| !channel.locked && channel.id != self.current)
            .filter(|channel| !self.picked.contains(&channel.id))
            .map(|channel| channel.id.clone())
            .collect();
        (ids.len() + self.count() <= MAX_CROSS_POST_CHANNELS).then_some(ids)
    }

    fn team_row(&self, team: &Team, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let (id, asked) = (team.id.clone(), team.id.clone());
        let form = cx.weak_entity();
        h_flex()
            .id(SharedString::from(format!("cross-post-team-{id}")))
            .flex_none()
            .h(px(TEAM_HEIGHT))
            .px(px(6.))
            .gap(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .button_named(team.name.clone())
            .on_fold(
                open,
                move |cx| {
                    (form.read_with(cx, |form, _| form.open.contains(&asked))).unwrap_or_default()
                },
                cx.listener(move |form, _, window, cx| {
                    if !form.open.remove(&id) {
                        form.open.insert(id.clone());
                    }
                    window.refresh();
                    cx.notify();
                }),
            )
            .child(symbol(
                if open {
                    "keyboard_arrow_down"
                } else {
                    "chevron_right"
                },
                18.,
                theme::text_muted(),
            ))
            .child(team_avatar(
                (self.app.read(cx).directory).avatar(&team_avatar_key(&team.id)),
                &team.name,
                &team.id,
                TEAM_PICTURE,
                PICTURE_RADIUS,
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(team.name.clone()),
            )
            .into_any_element()
    }

    fn channel_row(&self, channel: &Channel, cx: &mut Context<Self>) -> AnyElement {
        let current = channel.id == self.current;
        let picked = current || self.picked.contains(&channel.id);
        let name = match current {
            true => tr_with("cross_post.source", &[("channel", &channel.name)]),
            false => channel.name.clone(),
        };
        let blocked = current || channel.locked || (self.is_full() && !picked);
        let (id, tag) = (
            channel.id.clone(),
            format!("cross-post-channel-{}", channel.id),
        );
        h_flex()
            .debug_selector({
                let tag = tag.clone();
                move || tag
            })
            .flex_none()
            .h(px(CHANNEL_HEIGHT))
            .pl(px(CHANNEL_INDENT))
            .pr(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .child(
                Checkbox::new(SharedString::from(tag))
                    .label(name)
                    .checked(picked)
                    .disabled(blocked)
                    .on_click(cx.listener(move |form, checked: &bool, window, cx| {
                        form.set_picked(&id, *checked, cx);
                        window.refresh();
                    })),
            )
            .children((channel.kind).map(|kind| symbol(kind, 14., theme::text_muted())))
            .into_any_element()
    }

    fn hidden_row(&self, team: &Team, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let id = team.id.clone();
        let label = counted("cross_post.hidden", count);
        h_flex()
            .id(SharedString::from(format!("cross-post-hidden-{id}")))
            .flex_none()
            .h(px(CHANNEL_HEIGHT))
            .pl(px(CHANNEL_INDENT))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .text_color(theme::text_soft())
            .button_named(label.clone())
            .on_press(cx.listener(move |form, _, window, cx| {
                form.all_shown.insert(id.clone());
                window.refresh();
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    fn rows(&self, teams: &[Team], searching: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for team in teams {
            let open = searching || self.open.contains(&team.id);
            rows.push(self.team_row(team, open, cx));
            if !open {
                continue;
            }
            let all = searching || self.all_shown.contains(&team.id);
            let listed = |channel: &&Channel| all || !channel.hidden || channel.id == self.current;
            let shown: Vec<&Channel> = team.channels.iter().filter(listed).collect();
            let hidden = team.channels.len() - shown.len();
            rows.extend(
                shown
                    .into_iter()
                    .map(|channel| self.channel_row(channel, cx)),
            );
            if hidden > 0 {
                rows.push(self.hidden_row(team, hidden, cx));
            }
        }
        rows
    }
}

impl Render for ChannelsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value();
        let searching = !query.trim().is_empty();
        let teams = match searching {
            true => found(&self.teams, &query),
            false => self.teams.clone(),
        };
        let select_all = (searching && !teams.is_empty()).then(|| {
            let ids = self.to_add(&teams);
            let most = MAX_CROSS_POST_CHANNELS.to_string();
            Button::new("cross-post-select-all")
                .ghost()
                .label(tr("cross_post.select_all"))
                .disabled(ids.as_ref().is_none_or(Vec::is_empty))
                .when(ids.is_none(), |button| {
                    button.tooltip(tr_with("cross_post.limit", &[("count", &most)]))
                })
                .on_click(cx.listener(move |form, _, window, cx| {
                    form.picked.extend(ids.clone().unwrap_or_default());
                    window.refresh();
                    cx.notify();
                }))
        });
        let footer = match self.is_full() {
            true => tr_with(
                "cross_post.limit_reached",
                &[("count", &MAX_CROSS_POST_CHANNELS.to_string())],
            ),
            false => counted("cross_post.selected", self.count()),
        };
        let rows = self.rows(&teams, searching, cx);
        v_flex()
            .debug_selector(|| CROSS_POST_DIALOG_TAG.into())
            .gap(px(12.))
            .child(
                read_text("cross-post-description", tr("cross_post.description"))
                    .text_color(theme::text_soft()),
            )
            .child(Input::new(&self.search).aria_label(tr("cross_post.search")))
            .children(select_all.map(|button| h_flex().child(button)))
            .child(
                v_flex()
                    .id("cross-post-list")
                    .h(px(LIST_HEIGHT))
                    .overflow_y_scroll()
                    .when(rows.is_empty(), |list| {
                        list.child(
                            read_news("cross-post-no-match", tr("cross_post.no_match"))
                                .p(px(8.))
                                .text_color(theme::text_muted()),
                        )
                    })
                    .children(rows),
            )
            .child(
                read_news("cross-post-count", footer)
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Channel, Team, found};

    fn team(name: &str, channels: &[&str]) -> Team {
        Team {
            id: name.to_lowercase(),
            name: name.to_owned(),
            channels: (channels.iter())
                .map(|name| Channel {
                    id: name.to_lowercase(),
                    name: (*name).to_owned(),
                    kind: None,
                    hidden: false,
                    locked: false,
                })
                .collect(),
        }
    }

    #[test]
    fn the_search_finds_teams_and_channels() {
        let teams = [
            team("Platform", &["General", "Incidents"]),
            team("Product", &["General", "Platform news"]),
            team("Operations", &["General"]),
        ];
        let names = |query: &str| -> Vec<(String, usize)> {
            (found(&teams, query).into_iter())
                .map(|team| (team.name, team.channels.len()))
                .collect()
        };
        assert_eq!(
            names(" platform"),
            [("Platform".to_owned(), 2), ("Product".to_owned(), 1)]
        );
        assert_eq!(names("incident"), [("Platform".to_owned(), 1)]);
        assert!(names("nothing").is_empty());
    }
}

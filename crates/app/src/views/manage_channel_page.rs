use std::collections::HashSet;
use std::rc::Rc;

use app_ui_kit::scroll_edge::with_top_edge;
use app_ui_kit::settings_rows::{
    Choice, ROW_INSET, caption, control_row, locked_toggle_row, radio, select, toggle_row,
};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use state::manage_channel::{ChannelModeratorsLoad, ChannelSettingsLoad};
use teams_core::{
    ChannelManageSettings, ChannelModerationChoice, ChannelModerationSettings, ChannelModerator,
    ChannelPostPermission, GeneralChannelPosting, ModeratorUpdate,
};

use super::avatar::person_avatar;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::i18n::{tr, tr_with};
use crate::theme;

const HEADER_HEIGHT: f32 = 60.;
const PAGE_PADDING: f32 = 20.;
const CONTENT_MAX_WIDTH: f32 = 880.;
const MODERATORS_DIALOG_WIDTH: f32 = 460.;
const MODERATOR_AVATAR_SIZE: f32 = 28.;

pub struct ManageChannelPage {
    app: Entity<AppState>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl ManageChannelPage {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_in(&app, window, |_, _, _, cx| cx.notify());
        ManageChannelPage {
            app,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }
}

impl Render for ManageChannelPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let Some(open) = state.manage_channel.clone() else {
            return div().size_full().into_any_element();
        };

        let back_app = self.app.clone();
        let browser_app = self.app.clone();
        let browser_channel_id = open.channel_id.clone();

        let header = h_flex()
            .w_full()
            .h(px(HEADER_HEIGHT))
            .px(px(PAGE_PADDING))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        Button::new("manage-channel-back")
                            .ghost()
                            .compact()
                            .icon(IconName::ArrowLeft)
                            .accessibility_label(tr("channel_page.back"))
                            .on_click(move |_, _, cx| {
                                back_app.update(cx, |state, cx| state.close_manage_channel(cx));
                            }),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(theme::text_heading())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(open.channel_name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(theme::text_small())
                                    .text_color(theme::text_muted())
                                    .truncate()
                                    .child(open.team_name.clone()),
                            ),
                    ),
            )
            .child(
                Button::new("manage-channel-browser")
                    .ghost()
                    .compact()
                    .label(tr("channel_page.open_in_browser"))
                    .on_click(move |_, _, cx| {
                        browser_app.update(cx, |state, cx| {
                            state.manage_channel_in_browser(&browser_channel_id, cx);
                        });
                    }),
            );

        let body_content: AnyElement = match &open.load {
            ChannelSettingsLoad::Loading => h_flex()
                .w_full()
                .py(px(32.))
                .justify_center()
                .items_center()
                .gap(px(8.))
                .child(app_ui_kit::spinner::spinner(18.))
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("channel_page.loading")),
                )
                .into_any_element(),
            ChannelSettingsLoad::Failed(reason) => {
                let retry_app = self.app.clone();
                let retry_id = open.channel_id.clone();
                v_flex()
                    .gap(px(10.))
                    .p(px(16.))
                    .rounded_md()
                    .bg(theme::surface())
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                            .child(reason.clone()),
                    )
                    .child(
                        h_flex().child(
                            Button::new("manage-channel-retry")
                                .ghost()
                                .label(tr("common.retry"))
                                .on_click(move |_, _, cx| {
                                    retry_app.update(cx, |state, cx| {
                                        state.open_manage_channel(&retry_id, cx);
                                    });
                                }),
                        ),
                    )
                    .into_any_element()
            }
            ChannelSettingsLoad::Ready(settings) => self.render_settings(
                settings,
                &open.moderators,
                open.can_moderate,
                open.saving,
                open.error.as_deref(),
            ),
        };

        let scroll_body = v_flex()
            .id("manage-channel-scroll")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(&self.scroll)
            .px(px(PAGE_PADDING))
            .pb(px(PAGE_PADDING))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(CONTENT_MAX_WIDTH))
                    .gap(px(16.))
                    .child(body_content),
            );

        v_flex()
            .size_full()
            .child(header)
            .child(with_top_edge(
                scroll_body,
                &self.scroll,
                "manage-channel-divider",
            ))
            .into_any_element()
    }
}

impl ManageChannelPage {
    fn render_settings(
        &self,
        settings: &ChannelManageSettings,
        moderators: &ChannelModeratorsLoad,
        can_moderate: bool,
        saving: bool,
        error: Option<&str>,
    ) -> AnyElement {
        let editable = can_moderate && !saving;
        let mut root = v_flex().w_full().gap(px(16.));

        if !can_moderate {
            let notice = tr("channel_page.read_only");
            root = root.child(
                div()
                    .id("manage-channel-read-only")
                    .p(px(12.))
                    .rounded_md()
                    .bg(theme::surface())
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .text_reading(notice.clone())
                    .child(notice),
            );
        }

        if let Some(message) = error {
            root = root.child(
                div()
                    .id("manage-channel-error")
                    .p(px(12.))
                    .rounded_md()
                    .bg(theme::surface())
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft())
                    .text_reading(message.to_owned())
                    .child(message.to_owned()),
            );
        }

        match settings {
            ChannelManageSettings::General(posting) => root
                .child(self.render_general_card(*posting, editable))
                .into_any_element(),
            ChannelManageSettings::Standard(standard) => {
                self.render_standard_card(root, standard, moderators, editable)
            }
        }
    }

    fn render_general_card(&self, posting: GeneralChannelPosting, editable: bool) -> Div {
        v_flex()
            .w_full()
            .gap(px(4.))
            .p(px(8.))
            .rounded_md()
            .bg(theme::surface())
            .child(caption(tr("channel_page.general_channel")))
            .child(self.general_radio(
                "general-anyone-post",
                tr("channel_page.general_anyone_post"),
                GeneralChannelPosting::AnyonePost,
                posting,
                editable,
            ))
            .child(self.general_radio(
                "general-anyone-warning",
                tr("channel_page.general_anyone_with_warning"),
                GeneralChannelPosting::AnyoneWithWarning,
                posting,
                editable,
            ))
            .child(self.general_radio(
                "general-owners-post",
                tr("channel_page.general_owners_post"),
                GeneralChannelPosting::OwnersPost,
                posting,
                editable,
            ))
    }

    fn general_radio(
        &self,
        id: &'static str,
        label: String,
        value: GeneralChannelPosting,
        current: GeneralChannelPosting,
        editable: bool,
    ) -> Stateful<Div> {
        let selected = current == value;
        let app = self.app.clone();
        let row = h_flex()
            .id(id)
            .w_full()
            .px(px(ROW_INSET))
            .py(px(10.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .aria_label(label.clone())
            .aria_toggled(selected.into())
            .child(radio(selected))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(theme::text_body())
                    .text_color(theme::text())
                    .child(label),
            );
        if !editable {
            return row.aria_disabled(true);
        }
        row.cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| {
                    state.update_channel_moderation(ChannelManageSettings::General(value), cx);
                });
            })
    }

    fn render_standard_card(
        &self,
        mut root: Div,
        settings: &ChannelModerationSettings,
        moderators: &ChannelModeratorsLoad,
        editable: bool,
    ) -> AnyElement {
        let is_moderated = settings.post_permissions == ChannelPostPermission::Moderators;
        let current_post_label = if is_moderated {
            tr("channel_page.post_moderators")
        } else {
            tr("channel_page.post_everyone")
        };

        let post_choices = vec![
            self.post_choice(
                tr("channel_page.post_everyone"),
                ChannelPostPermission::Everyone,
                !is_moderated,
                settings,
            ),
            self.post_choice(
                tr("channel_page.post_moderators"),
                ChannelPostPermission::Moderators,
                is_moderated,
                settings,
            ),
        ];

        let mut card = v_flex()
            .w_full()
            .gap(px(4.))
            .p(px(8.))
            .rounded_md()
            .bg(theme::surface())
            .child(control_row(
                tr("channel_page.moderation"),
                "",
                select("who-can-post", current_post_label, !editable, post_choices),
            ));

        if is_moderated {
            let mut replies_next = settings.clone();
            replies_next.allow_replies = match settings.allow_replies {
                ChannelModerationChoice::Everyone => ChannelModerationChoice::Moderators,
                ChannelModerationChoice::Moderators => ChannelModerationChoice::Everyone,
            };

            let mut pins_next = settings.clone();
            pins_next.allow_pin_posts = match settings.allow_pin_posts {
                ChannelModerationChoice::Everyone => ChannelModerationChoice::Moderators,
                ChannelModerationChoice::Moderators => ChannelModerationChoice::Everyone,
            };

            let mut bots_next = settings.clone();
            bots_next.allow_bots_post = !settings.allow_bots_post;

            let mut connectors_next = settings.clone();
            connectors_next.allow_connectors_post = !settings.allow_connectors_post;

            card = card
                .child(self.setting_toggle(
                    "toggle-replies",
                    tr("channel_page.allow_replies"),
                    settings.allow_replies == ChannelModerationChoice::Everyone,
                    editable,
                    replies_next,
                ))
                .child(self.setting_toggle(
                    "toggle-pin-posts",
                    tr("channel_page.allow_pin_posts"),
                    settings.allow_pin_posts == ChannelModerationChoice::Everyone,
                    editable,
                    pins_next,
                ))
                .child(self.setting_toggle(
                    "toggle-bots",
                    tr("channel_page.allow_bots"),
                    settings.allow_bots_post,
                    editable,
                    bots_next,
                ))
                .child(self.setting_toggle(
                    "toggle-connectors",
                    tr("channel_page.allow_connectors"),
                    settings.allow_connectors_post,
                    editable,
                    connectors_next,
                ));

            root = root
                .child(card)
                .child(self.render_moderators(moderators, editable));
            return root.into_any_element();
        } else {
            card = card
                .child(caption(tr("channel_page.who_can_post")))
                .child(self.post_radio(
                    "post-radio-everyone",
                    tr("channel_page.post_all"),
                    ChannelPostPermission::Everyone,
                    settings,
                    editable,
                ))
                .child(self.post_radio(
                    "post-radio-no-guests",
                    tr("channel_page.post_no_guests"),
                    ChannelPostPermission::EveryoneExceptGuests,
                    settings,
                    editable,
                ));
        }

        root.child(card).into_any_element()
    }

    fn render_moderators(&self, moderators: &ChannelModeratorsLoad, editable: bool) -> Div {
        let mut section = v_flex()
            .w_full()
            .gap(px(4.))
            .p(px(8.))
            .rounded_md()
            .bg(theme::surface())
            .child(caption(tr("channel_page.moderators")));

        match moderators {
            ChannelModeratorsLoad::Loading => {
                section = section.child(
                    div()
                        .px(px(ROW_INSET))
                        .py(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("channel_page.moderators_loading")),
                );
            }
            ChannelModeratorsLoad::Failed(reason) => {
                section = section.child(
                    div()
                        .px(px(ROW_INSET))
                        .py(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft())
                        .child(reason.clone()),
                );
            }
            ChannelModeratorsLoad::Ready(list) => {
                let names: Vec<&str> = list
                    .iter()
                    .filter(|m| m.owner || m.moderator)
                    .map(|m| m.name.as_str())
                    .collect();
                let summary = names.join(", ");
                let app = self.app.clone();
                let list_for_dialog = list.clone();
                let mut row = h_flex()
                    .w_full()
                    .px(px(ROW_INSET))
                    .py(px(8.))
                    .gap(px(12.))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(theme::text_body())
                            .text_color(theme::text())
                            .truncate()
                            .child(summary),
                    );
                if editable {
                    row = row.child(
                        Button::new("manage-channel-moderators")
                            .ghost()
                            .small()
                            .label(tr("channel_page.manage_moderators"))
                            .accessibility_label(tr("channel_page.moderators_title"))
                            .on_click(move |_, window, cx| {
                                open_manage_moderators_dialog(
                                    app.clone(),
                                    list_for_dialog.clone(),
                                    window,
                                    cx,
                                );
                            }),
                    );
                }
                section = section.child(row);
            }
        }
        section
    }

    fn post_choice(
        &self,
        label: String,
        value: ChannelPostPermission,
        checked: bool,
        settings: &ChannelModerationSettings,
    ) -> Choice {
        let mut next = settings.clone();
        next.post_permissions = value;
        let app = self.app.clone();
        Choice::new(label, checked, move |cx| {
            let next = ChannelManageSettings::Standard(next.clone());
            app.update(cx, |state, cx| {
                state.update_channel_moderation(next, cx);
            });
        })
    }

    fn post_radio(
        &self,
        id: &'static str,
        label: String,
        value: ChannelPostPermission,
        settings: &ChannelModerationSettings,
        editable: bool,
    ) -> Stateful<Div> {
        let selected = settings.post_permissions == value;
        let mut next = settings.clone();
        next.post_permissions = value;
        let app = self.app.clone();
        let row = h_flex()
            .id(id)
            .w_full()
            .px(px(ROW_INSET))
            .py(px(10.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .aria_label(label.clone())
            .aria_toggled(selected.into())
            .child(radio(selected))
            .child(
                div()
                    .text_size(theme::text_body())
                    .text_color(theme::text())
                    .child(label),
            );
        if !editable {
            return row.aria_disabled(true);
        }
        row.cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .on_click(move |_, _, cx| {
                let next = ChannelManageSettings::Standard(next.clone());
                app.update(cx, |state, cx| {
                    state.update_channel_moderation(next, cx);
                });
            })
    }

    fn setting_toggle(
        &self,
        id: &'static str,
        title: String,
        on: bool,
        editable: bool,
        next: ChannelModerationSettings,
    ) -> Stateful<Div> {
        if !editable {
            return locked_toggle_row(id, title, "", theme::text_muted(), on);
        }
        let app = self.app.clone();
        toggle_row(id, title, "", theme::text_muted(), on).on_click(move |_, _, cx| {
            let next = ChannelManageSettings::Standard(next.clone());
            app.update(cx, |state, cx| {
                state.update_channel_moderation(next, cx);
            });
        })
    }
}

struct ManageModeratorsDialog {
    app: Entity<AppState>,
    members: Vec<ChannelModerator>,
    initial_moderators: HashSet<String>,
    draft_moderators: HashSet<String>,
    search: Entity<InputState>,
    standard: bool,
    _subscription: Subscription,
}

impl ManageModeratorsDialog {
    fn new(
        app: Entity<AppState>,
        members: Vec<ChannelModerator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_moderators: HashSet<String> = members
            .iter()
            .filter(|m| m.moderator && !m.owner)
            .map(|m| m.user_id.clone())
            .collect();
        let draft_moderators = initial_moderators.clone();
        let standard = (app.read(cx).manage_channel.as_ref())
            .and_then(|open| app.read(cx).store.channel(&open.channel_id).ok().flatten())
            .and_then(|channel| channel.membership_type)
            .is_none_or(|kind| kind.eq_ignore_ascii_case("standard"));
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("channel_page.moderators_search"))
        });
        let subscription = cx.subscribe_in(
            &search,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    let first = this.found(cx).first().map(|found| found.user_id.clone());
                    if let Some(user_id) = first {
                        this.add(user_id, window, cx);
                    }
                }
                _ => {}
            },
        );
        ManageModeratorsDialog {
            app,
            members,
            initial_moderators,
            draft_moderators,
            search,
            standard,
            _subscription: subscription,
        }
    }

    fn found(&self, cx: &App) -> Vec<&ChannelModerator> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        (self.members.iter())
            .filter(|member| {
                !member.guest
                    && !member.owner
                    && !self.draft_moderators.contains(&member.user_id)
                    && member.name.to_lowercase().contains(&query)
            })
            .take(8)
            .collect()
    }

    /// The search field takes the keys back, for the next person.
    fn add(&mut self, user_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_moderators.insert(user_id);
        self.search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn updates(&self) -> Vec<ModeratorUpdate> {
        let mut updates = Vec::new();
        for user_id in &self.draft_moderators {
            if !self.initial_moderators.contains(user_id) {
                updates.push(ModeratorUpdate {
                    user_id: user_id.clone(),
                    is_moderator: true,
                });
            }
        }
        for user_id in &self.initial_moderators {
            if !self.draft_moderators.contains(user_id) {
                updates.push(ModeratorUpdate {
                    user_id: user_id.clone(),
                    is_moderator: false,
                });
            }
        }
        updates
    }
}

impl Render for ManageModeratorsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !self.search.read(cx).value().trim().is_empty();
        let state = self.app.read(cx);
        let directory = &state.directory;
        let owners_count = self.members.iter().filter(|m| m.owner).count();

        let candidates = self.found(cx);
        let moderators: Vec<&ChannelModerator> = self
            .members
            .iter()
            .filter(|m| self.draft_moderators.contains(&m.user_id))
            .collect();

        let mut body = v_flex().w_full().gap(px(10.)).child(
            div()
                .w_full()
                .rounded_md()
                .bg(theme::surface())
                .px(px(8.))
                .py(px(4.))
                .child(Input::new(&self.search).appearance(false).bordered(false)),
        );

        if searching {
            let mut results = v_flex()
                .id("manage-moderators-results")
                .w_full()
                .flex_none()
                .max_h(px(180.))
                .overflow_y_scroll()
                .rounded_md()
                .bg(theme::surface())
                .p(px(4.))
                .gap(px(2.));
            if candidates.is_empty() {
                results = results.child(
                    div()
                        .px(px(8.))
                        .py(px(6.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr("channel_page.moderators_no_match")),
                );
            }
            for candidate in candidates {
                let user_id = candidate.user_id.clone();
                let tag = format!("mod-candidate/{user_id}");
                results = results.child(
                    div().w_full().debug_selector(move || tag).child(
                        Button::new(SharedString::from(format!("mod-candidate-{user_id}")))
                            .ghost()
                            .w_full()
                            .h(px(40.))
                            .justify_start()
                            .accessibility_label(candidate.name.clone())
                            .child(person_row(directory, candidate))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.add(user_id.clone(), window, cx);
                            })),
                    ),
                );
            }
            body = body.child(results);
        }

        let owners = if self.standard {
            "channel_page.moderators_team_owners"
        } else {
            "channel_page.moderators_channel_owners"
        };
        let mut mod_list = v_flex()
            .id("manage-moderators-list")
            .w_full()
            .flex_none()
            .max_h(px(260.))
            .overflow_y_scroll()
            .gap(px(4.))
            .child(
                v_flex()
                    .px(px(8.))
                    .py(px(6.))
                    .child(
                        div()
                            .text_size(theme::text_body())
                            .text_color(theme::text())
                            .child(tr(owners)),
                    )
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr_with(
                                "channel_page.moderators_owner_count",
                                &[("count", &owners_count.to_string())],
                            )),
                    ),
            );

        for person in moderators {
            let user_id = person.user_id.clone();
            let tag = format!("mod-remove/{user_id}");
            mod_list = mod_list.child(
                h_flex()
                    .id(SharedString::from(format!("dialog-mod-{user_id}")))
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .child(person_row(directory, person))
                    .child(
                        div().flex_none().debug_selector(move || tag).child(
                            Button::new(SharedString::from(format!("dialog-remove-mod-{user_id}")))
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .accessibility_label(tr_with(
                                    "channel_page.remove_moderator",
                                    &[("name", &person.name)],
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.draft_moderators.remove(&user_id);
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }

        body.child(mod_list)
    }
}

fn person_row(directory: &Directory, person: &ChannelModerator) -> Div {
    h_flex()
        .min_w_0()
        .flex_1()
        .gap(px(8.))
        .items_center()
        .child(person_avatar(
            directory,
            Some(&person.user_id),
            &person.name,
            MODERATOR_AVATAR_SIZE,
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .text_size(theme::text_body())
                .text_color(theme::text())
                .truncate()
                .child(person.name.clone()),
        )
}

pub(super) fn open_manage_moderators_dialog(
    app: Entity<AppState>,
    members: Vec<ChannelModerator>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| ManageModeratorsDialog::new(app.clone(), members, window, cx));
    let search = view.read(cx).search.clone();
    let view = Rc::new(view);
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let view_done = view.clone();
        let app_done = app.clone();
        let cancel = Button::new("manage-moderators-cancel")
            .ghost()
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let done = Button::new("manage-moderators-done")
            .debug_selector(|| "manage-moderators-done".into())
            .primary()
            .label(tr("common.done"))
            .on_click(move |_, window, cx| {
                let updates = view_done.read(cx).updates();
                window.close_dialog(cx);
                app_done.update(cx, |state, cx| {
                    state.update_channel_moderators(updates, cx);
                });
            });
        dialog
            .title(tr("channel_page.moderators_title"))
            .w(px(MODERATORS_DIALOG_WIDTH))
            .child((*view).clone())
            .on_ok(|_, _, _| false)
            .footer(
                DialogFooter::new()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("channel_page.moderators_not_audited")),
                    )
                    .child(cancel)
                    .child(done),
            )
    });
    window.defer(cx, move |window, cx| {
        search.update(cx, |search, cx| search.focus(window, cx));
    });
}

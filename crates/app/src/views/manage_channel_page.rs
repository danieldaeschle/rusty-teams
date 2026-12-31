use app_ui_kit::scroll_edge::with_top_edge;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::*;
use state::manage_channel::ChannelSettingsLoad;
use teams_core::{ChannelModerationSettings, ReplyRestriction, UserNewMessageRestriction};

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const HEADER_HEIGHT: f32 = 60.;
const PAGE_PADDING: f32 = 20.;
const CONTENT_MAX_WIDTH: f32 = 880.;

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
                                    .child(format!("# {}", open.channel_name)),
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
        settings: &ChannelModerationSettings,
        can_moderate: bool,
        saving: bool,
        error: Option<&str>,
    ) -> AnyElement {
        let editable = can_moderate && !saving;
        let mut root = v_flex().w_full().gap(px(16.));

        if !can_moderate {
            root = root.child(
                div()
                    .p(px(12.))
                    .rounded_md()
                    .bg(theme::surface())
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(tr("channel_page.read_only")),
            );
        }

        if let Some(message) = error {
            root = root.child(
                div()
                    .p(px(12.))
                    .rounded_md()
                    .bg(theme::surface())
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft())
                    .child(message.to_owned()),
            );
        }

        // Who can start a new post
        let post_section = v_flex()
            .gap(px(8.))
            .p(px(16.))
            .rounded_md()
            .bg(theme::surface())
            .child(
                div()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(tr("channel_page.who_can_post")),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(self.post_option(
                        "post-everyone",
                        tr("channel_page.post_everyone"),
                        UserNewMessageRestriction::Everyone,
                        settings,
                        editable,
                    ))
                    .child(self.post_option(
                        "post-no-guests",
                        tr("channel_page.post_no_guests"),
                        UserNewMessageRestriction::EveryoneExceptGuests,
                        settings,
                        editable,
                    ))
                    .child(self.post_option(
                        "post-moderators",
                        tr("channel_page.post_moderators"),
                        UserNewMessageRestriction::Moderators,
                        settings,
                        editable,
                    )),
            );

        // Who can reply
        let reply_section = v_flex()
            .gap(px(8.))
            .p(px(16.))
            .rounded_md()
            .bg(theme::surface())
            .child(
                div()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(tr("channel_page.who_can_reply")),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(self.reply_option(
                        "reply-everyone",
                        tr("channel_page.reply_everyone"),
                        ReplyRestriction::Everyone,
                        settings,
                        editable,
                    ))
                    .child(self.reply_option(
                        "reply-moderators",
                        tr("channel_page.reply_author_moderators"),
                        ReplyRestriction::AuthorAndModerators,
                        settings,
                        editable,
                    )),
            );

        // Bots & connectors
        let mut bots_next = settings.clone();
        bots_next.allow_new_message_from_bots = !settings.allow_new_message_from_bots;
        let bots_app = self.app.clone();

        let mut connectors_next = settings.clone();
        connectors_next.allow_new_message_from_connectors =
            !settings.allow_new_message_from_connectors;
        let connectors_app = self.app.clone();

        let apps_section = v_flex()
            .gap(px(10.))
            .p(px(16.))
            .rounded_md()
            .bg(theme::surface())
            .child(
                div()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(tr("channel_page.apps_and_bots")),
            )
            .child(toggle_row(
                "toggle-bots",
                tr("channel_page.allow_bots"),
                settings.allow_new_message_from_bots,
                editable,
                move |_, _, cx| {
                    bots_app.update(cx, |state, cx| {
                        state.update_channel_moderation(bots_next.clone(), cx);
                    });
                },
            ))
            .child(toggle_row(
                "toggle-connectors",
                tr("channel_page.allow_connectors"),
                settings.allow_new_message_from_connectors,
                editable,
                move |_, _, cx| {
                    connectors_app.update(cx, |state, cx| {
                        state.update_channel_moderation(connectors_next.clone(), cx);
                    });
                },
            ));

        root.child(post_section)
            .child(reply_section)
            .child(apps_section)
            .into_any_element()
    }

    fn post_option(
        &self,
        id: &'static str,
        label: String,
        value: UserNewMessageRestriction,
        settings: &ChannelModerationSettings,
        editable: bool,
    ) -> Button {
        let active = settings.user_new_message_restriction == value;
        let mut next = settings.clone();
        next.user_new_message_restriction = value;
        let app = self.app.clone();
        let button = Button::new(id).label(label).disabled(!editable);
        let button = if active {
            button.primary()
        } else {
            button.ghost()
        };
        button.on_click(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.update_channel_moderation(next.clone(), cx);
            });
        })
    }

    fn reply_option(
        &self,
        id: &'static str,
        label: String,
        value: ReplyRestriction,
        settings: &ChannelModerationSettings,
        editable: bool,
    ) -> Button {
        let active = settings.reply_restriction == value;
        let mut next = settings.clone();
        next.reply_restriction = value;
        let app = self.app.clone();
        let button = Button::new(id).label(label).disabled(!editable);
        let button = if active {
            button.primary()
        } else {
            button.ghost()
        };
        button.on_click(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.update_channel_moderation(next.clone(), cx);
            });
        })
    }
}

fn toggle_row(
    id: &'static str,
    label: String,
    enabled: bool,
    editable: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let state_label = if enabled {
        tr("channel_page.enabled")
    } else {
        tr("channel_page.disabled")
    };
    let button = Button::new(id).label(state_label).disabled(!editable);
    let button = if enabled {
        button.primary()
    } else {
        button.ghost()
    };
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .text_size(theme::text_small())
                .text_color(theme::text())
                .child(label),
        )
        .child(button.on_click(on_click))
}

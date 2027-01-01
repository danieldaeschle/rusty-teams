use app_ui_kit::scroll_edge::with_top_edge;
use app_ui_kit::settings_rows::{
    Choice, ROW_INSET, caption, control_row, locked_toggle_row, radio, select, toggle_row,
};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use state::manage_channel::ChannelSettingsLoad;
use teams_core::{
    ChannelManageSettings, ChannelModerationChoice, ChannelModerationSettings,
    ChannelPostPermission, GeneralChannelPosting,
};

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

        let card = match settings {
            ChannelManageSettings::General(posting) => self.render_general_card(*posting, editable),
            ChannelManageSettings::Standard(standard) => {
                self.render_standard_card(standard, editable)
            }
        };

        root.child(card).into_any_element()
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

    fn render_standard_card(&self, settings: &ChannelModerationSettings, editable: bool) -> Div {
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

        card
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

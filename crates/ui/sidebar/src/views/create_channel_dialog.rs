use app_ui_kit::form_field::{labeled, labeled_group};
use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::TeamRights;
use teams_core::ChannelPrivacy;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::team_admin::{can_create_channel, channel_name_problem};
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_GAP: f32 = 12.;
const OPTION_GAP: f32 = 8.;
const ERROR_SIZE: f32 = 12.;

struct CreateChannelForm {
    state: Entity<AppState>,
    team_id: String,
    name: Entity<InputState>,
    description: Entity<InputState>,
    privacy: ChannelPrivacy,
    /// Kept while another type is chosen.
    share_with_team: bool,
    rights: TeamRights,
    _subscriptions: Vec<Subscription>,
}

impl CreateChannelForm {
    fn new(
        state: Entity<AppState>,
        team_id: String,
        rights: TeamRights,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("channel_dialog.name_placeholder"))
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("channel_dialog.description_placeholder"))
        });
        let subscriptions = vec![
            cx.subscribe_in(&name, window, Self::on_input),
            cx.subscribe_in(&description, window, Self::on_input),
        ];
        CreateChannelForm {
            state,
            team_id,
            name,
            description,
            privacy: ChannelPrivacy::Standard,
            share_with_team: true,
            rights,
            _subscriptions: subscriptions,
        }
    }

    fn on_input(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) && self.submit(cx) {
            window.close_dialog(cx);
        }
        cx.notify();
    }

    fn can_create(&self, cx: &App) -> bool {
        can_create_channel(&self.name.read(cx).value())
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_create(cx) {
            return false;
        }
        let name = self.name.read(cx).value().to_string();
        let description = self.description.read(cx).value().to_string();
        let (team_id, privacy) = (self.team_id.clone(), self.privacy);
        self.state.update(cx, |state, cx| {
            state.create_channel(&team_id, &name, &description, privacy, cx)
        });
        true
    }

    fn choose(&mut self, privacy: ChannelPrivacy, cx: &mut Context<Self>) {
        self.privacy = privacy;
        cx.notify();
    }

    fn privacy_options(&self, cx: &mut Context<Self>) -> Div {
        let form = cx.entity();
        let option = |id: &'static str, label: String, privacy: ChannelPrivacy| {
            let form = form.clone();
            Radio::new(id)
                .debug_selector(move || id.into())
                .label(label)
                .checked(self.privacy == privacy)
                .on_click(move |_, _, cx| form.update(cx, |form, cx| form.choose(privacy, cx)))
        };
        v_flex()
            .debug_selector(|| "create-channel/type".into())
            .gap(px(OPTION_GAP))
            .child(option(
                "create-channel-standard",
                tr("channel_dialog.standard"),
                ChannelPrivacy::Standard,
            ))
            .when(self.rights.add_shared_channel, |options| {
                let shared = ChannelPrivacy::Shared {
                    with_team: self.share_with_team,
                };
                options.child(option(
                    "create-channel-shared",
                    tr("channel_dialog.shared"),
                    shared,
                ))
            })
            .when(self.rights.add_private_channel, |options| {
                options.child(option(
                    "create-channel-private",
                    tr("channel_dialog.private"),
                    ChannelPrivacy::Private,
                ))
            })
    }
}

impl CreateChannelForm {
    fn team_choice(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap(px(OPTION_GAP))
            .child(
                Checkbox::new("create-channel-share-with-team")
                    .debug_selector(|| "create-channel-share-with-team".into())
                    .label(tr("channel_dialog.share_with_team"))
                    .checked(self.share_with_team)
                    .on_click(cx.listener(|form, checked: &bool, _, cx| {
                        form.share_with_team = *checked;
                        let with_team = *checked;
                        form.choose(ChannelPrivacy::Shared { with_team }, cx);
                    })),
            )
            .child(
                read_text(
                    "share-with-team-hint",
                    tr("channel_dialog.share_with_team_hint"),
                )
                .text_size(theme::text_small())
                .text_color(theme::text_muted()),
            )
    }
}

impl Render for CreateChannelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = channel_name_problem(&self.name.read(cx).value());
        v_flex()
            .debug_selector(|| "create-channel".into())
            .gap(px(FIELD_GAP))
            .child(labeled(
                &tr("channel_dialog.channel_name"),
                Input::new(&self.name),
            ))
            .when_some(problem, |form, problem| {
                form.child(
                    read_news("channel-problem", problem)
                        .text_size(px(ERROR_SIZE))
                        .text_color(theme::red_soft()),
                )
            })
            .child(labeled(
                &tr("channel_dialog.description_optional"),
                Input::new(&self.description),
            ))
            .child(labeled_group(
                &tr("channel_dialog.choose_type"),
                self.privacy_options(cx),
            ))
            .when(
                matches!(self.privacy, ChannelPrivacy::Shared { .. }),
                |form| form.child(self.team_choice(cx)),
            )
    }
}

pub fn open_create_channel_dialog(
    state: Entity<AppState>,
    team_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (team_name, rights) = {
        let app = state.read(cx);
        (
            app.team_name(team_id).unwrap_or_default(),
            app.team_rights(team_id),
        )
    };
    let title = tr_with("channel_dialog.create_title", &[("team", &team_name)]);
    let team_id = team_id.to_owned();
    let form = cx.new(|cx| CreateChannelForm::new(state, team_id, rights, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let can_create = form.read(cx).can_create(cx);
        let footer = DialogFooter::new()
            .child(
                Button::new("create-channel-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("create-channel-confirm")
                    .primary()
                    .label(tr("common.create"))
                    .disabled(!can_create)
                    .on_click(move |_, window, cx| {
                        if submit_form.update(cx, |form, cx| form.submit(cx)) {
                            window.close_dialog(cx);
                        }
                    }),
            );
        dialog
            .title(title.clone())
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            // The field's Enter submits, and what is missing keeps the dialog open.
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}

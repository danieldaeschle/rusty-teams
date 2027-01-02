use app_ui_kit::form_field::{labeled, labeled_group};
use app_ui_kit::spoken::read_news;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::TeamPrivacy;

use crate::app_state::{AppEvent, AppState, Selection};
use crate::create_team::{can_create_team, team_name_problem};
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_GAP: f32 = 12.;
const OPTION_GAP: f32 = 8.;

struct CreateTeamForm {
    state: Entity<AppState>,
    name: Entity<InputState>,
    description: Entity<InputState>,
    privacy: TeamPrivacy,
    creating: bool,
    /// Teams has not answered yet, this form or one before it.
    waiting: bool,
    /// Teams has the team: another click must not ask for a second one.
    created: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl CreateTeamForm {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let waiting = state.read(cx).creating_team;
        let name = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("team_dialog.name_placeholder")));
        let description = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, Self::on_input),
            cx.subscribe_in(&description, window, Self::on_input),
            // A team asked for from a form that is closed by now is told here too.
            cx.subscribe(&state, |form, state, _: &AppEvent, cx| {
                let waiting = state.read(cx).creating_team;
                if std::mem::replace(&mut form.waiting, waiting) != waiting {
                    cx.notify();
                }
            }),
        ];
        CreateTeamForm {
            state,
            name,
            description,
            privacy: TeamPrivacy::Private,
            creating: false,
            waiting,
            created: false,
            error: None,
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
        match event {
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            InputEvent::Change => self.error = None,
            _ => {}
        }
        cx.notify();
    }

    fn can_create(&self, cx: &App) -> bool {
        !self.creating
            && !self.waiting
            && !self.created
            && can_create_team(&self.name.read(cx).value())
    }

    /// The dialog stays until Teams answers: it may refuse the name.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_create(cx) {
            return;
        }
        self.creating = true;
        self.error = None;
        let name = self.name.read(cx).value().to_string();
        let description = self.description.read(cx).value().to_string();
        let privacy = self.privacy;
        let created = self.state.update(cx, |state, cx| {
            state.create_team(&name, &description, privacy, cx)
        });
        let state = self.state.downgrade();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |form, cx| {
            let created = created.await;
            let told = form.update_in(cx, |form, window, cx| {
                form.creating = false;
                form.created = created.is_ok();
                form.error = created.as_ref().err().cloned();
                if let Ok(channel_id) = &created {
                    window.close_dialog_id(dialog_id, cx);
                    if let Some(channel_id) = channel_id.clone() {
                        form.state.update(cx, |state, cx| {
                            state.select(Selection::Channel(channel_id), cx)
                        });
                    }
                }
                cx.notify();
            });
            if let (Err(_), Err(refusal)) = (told, created) {
                state
                    .update(cx, |state, cx| state.raise_notice(refusal, None, cx))
                    .ok();
            }
        })
        .detach();
        cx.notify();
    }
}

/// The choice between a private and a public team.
pub(super) fn privacy_options<T: 'static>(
    id: &str,
    chosen: TeamPrivacy,
    cx: &Context<T>,
    choose: impl Fn(&mut T, TeamPrivacy) + Copy + 'static,
) -> Div {
    let option = |kind: &str, privacy: TeamPrivacy| {
        Radio::new(SharedString::from(format!("{id}-{kind}")))
            .label(tr(&format!("team_dialog.{kind}")))
            .checked(chosen == privacy)
            .on_click(cx.listener(move |form, _, window, cx| {
                choose(form, privacy);
                window.refresh();
                cx.notify();
            }))
    };
    v_flex()
        .gap(px(OPTION_GAP))
        .child(option("private", TeamPrivacy::Private))
        .child(option("public", TeamPrivacy::Public))
}

impl Render for CreateTeamForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = team_name_problem(&self.name.read(cx).value()).or(self.error.clone());
        v_flex()
            .debug_selector(|| "create-team".into())
            .gap(px(FIELD_GAP))
            .child(labeled(&tr("team_dialog.name"), Input::new(&self.name)))
            .when_some(problem, |form, problem| {
                form.child(
                    read_news("team-problem", problem)
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft()),
                )
            })
            .child(labeled(
                &tr("channel_dialog.description_optional"),
                Input::new(&self.description),
            ))
            .child(labeled_group(
                &tr("team_dialog.kind"),
                privacy_options(
                    "create-team",
                    self.privacy,
                    cx,
                    |form: &mut Self, privacy| {
                        form.privacy = privacy;
                    },
                ),
            ))
    }
}

pub fn open_create_team_dialog(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| CreateTeamForm::new(state, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let can_create = form.read(cx).can_create(cx);
        let confirm = match form.read(cx).creating || form.read(cx).waiting {
            true => tr("team_dialog.creating"),
            false => tr("common.create"),
        };
        let footer = DialogFooter::new()
            .child(
                Button::new("create-team-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("create-team-confirm")
                    .primary()
                    .label(confirm)
                    .disabled(!can_create)
                    .on_click(move |_, window, cx| {
                        submit_form.update(cx, |form, cx| form.submit(window, cx))
                    }),
            );
        dialog
            .title(tr("team_dialog.title"))
            .w(px(DIALOG_WIDTH))
            // Enter reaches the dialog too. It stays until there is a team.
            .on_ok(|_, _, _| false)
            .child(form.clone())
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}

use std::rc::Rc;

use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{MANAGE_WORKFLOWS_URL, WorkflowPlace, WorkflowTemplate, WorkflowTemplates};

use super::image_memory::bounded;
use super::widgets::icon;
use crate::app_state::{AppState, chat_title};
use crate::i18n::{tr, tr_with};
use crate::theme;

const DIALOG_WIDTH: f32 = 600.;
const LIST_HEIGHT: f32 = 380.;
const ROW_HEIGHT: f32 = 40.;
const ROW_PADDING: f32 = 10.;
const ICON_SIZE: f32 = 24.;
const RADIUS: f32 = 6.;
const GAP: f32 = 12.;

enum Load {
    Loading,
    Loaded(WorkflowTemplates),
    Failed,
}

pub struct WorkflowsList {
    state: Entity<AppState>,
    place: WorkflowPlace,
    /// The chat, or the team and channel.
    place_name: String,
    search: Entity<InputState>,
    load: Load,
    _load: Task<()>,
    _search: Subscription,
}

impl WorkflowsList {
    fn new(
        state: Entity<AppState>,
        conversation_id: &str,
        place_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("workflows_dialog.find")));
        let place = state.read(cx).workflow_place(conversation_id);
        let templates = state.update(cx, |state, cx| state.workflow_templates(place.clone(), cx));
        let load = cx.spawn(async move |this, cx| {
            let loaded = templates.await;
            this.update(cx, |list, cx| {
                list.load = loaded.map_or(Load::Failed, Load::Loaded);
                cx.notify();
            })
            .ok();
        });
        WorkflowsList {
            _search: cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            state,
            place,
            place_name,
            search,
            load: Load::Loading,
            _load: load,
        }
    }

    fn sections(&self, cx: &App) -> Vec<(String, Vec<WorkflowTemplate>)> {
        let Load::Loaded(templates) = &self.load else {
            return Vec::new();
        };
        let notify = match self.place {
            WorkflowPlace::Chat { .. } => "workflows_dialog.notify_chat",
            WorkflowPlace::Channel { .. } => "workflows_dialog.notify_team",
        };
        let query = self.search.read(cx).value().trim().to_lowercase();
        let all = (tr("workflows_dialog.all"), &templates.all);
        let sections = if query.is_empty() {
            vec![
                (tr(notify), &templates.notify),
                (tr("workflows_dialog.digest"), &templates.digest),
                all,
            ]
        } else {
            vec![all]
        };
        sections
            .into_iter()
            .map(|(title, templates)| {
                let found = templates
                    .iter()
                    .filter(|template| template.title.to_lowercase().contains(&query));
                (title.to_string(), found.cloned().collect::<Vec<_>>())
            })
            .filter(|(_, templates)| !templates.is_empty())
            .collect()
    }

    fn row(&self, section: usize, index: usize, template: WorkflowTemplate) -> impl IntoElement {
        let (state, place) = (self.state.clone(), self.place.clone());
        let title = template.title.clone();
        let icons = template.icons.clone();
        h_flex()
            .id(("workflow", section * 1000 + index))
            .button_named(title.clone())
            .debug_selector({
                let title = title.clone();
                move || format!("workflow/{section}/{title}")
            })
            .min_h(px(ROW_HEIGHT))
            .px(px(ROW_PADDING))
            .gap(px(GAP))
            .rounded(px(RADIUS))
            .cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .child(div().flex_1().min_w(px(0.)).child(title))
            .children(icons.into_iter().map(|url| {
                img(bounded(url))
                    .size(px(ICON_SIZE))
                    .flex_none()
                    .rounded(px(4.))
            }))
            .on_press(move |_, window, cx| {
                window.close_dialog(cx);
                state.update(cx, |state, cx| {
                    state.open_workflow_template(place.clone(), &template, cx)
                });
            })
    }
}

fn centered(content: impl IntoElement) -> AnyElement {
    let row = h_flex().h(px(120.)).justify_center();
    row.text_color(theme::text_muted())
        .child(content)
        .into_any_element()
}

impl Render for WorkflowsList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections = self.sections(cx);
        let note = |key: &str| centered(read_news("workflows-note", tr(key)));
        let nothing = match &self.load {
            Load::Loading => Some(centered(spinner(20.))),
            Load::Failed => Some(note("state.team.change_failed")),
            Load::Loaded(_) if sections.is_empty() => Some(note("workflows_dialog.none")),
            Load::Loaded(_) => None,
        };
        let mut list = v_flex().gap(px(GAP));
        for (section, (title, templates)) in sections.into_iter().enumerate() {
            let rows = templates.into_iter().enumerate();
            let rows: Vec<_> = rows
                .map(|(index, template)| self.row(section, index, template))
                .collect();
            list = list.child(
                v_flex()
                    .child(
                        div()
                            .px(px(ROW_PADDING))
                            .pb(px(4.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(rows),
            );
        }
        v_flex()
            .debug_selector(|| "workflows-dialog".into())
            .gap(px(GAP))
            .child(
                read_text(
                    "workflows-text",
                    tr_with("workflows_dialog.select", &[("place", &self.place_name)]),
                )
                .text_color(theme::text_muted()),
            )
            .child(
                h_flex()
                    .px(px(ROW_PADDING))
                    .gap(px(6.))
                    .rounded(px(RADIUS))
                    .bg(theme::popup_hover())
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .bordered(false)
                            .cleanable(true),
                    ),
            )
            .child(
                div()
                    .h(px(LIST_HEIGHT))
                    .overflow_y_scrollbar()
                    .when_some(nothing, |list, nothing| list.child(nothing))
                    .child(list),
            )
    }
}

pub fn open_workflows(
    state: &Entity<AppState>,
    conversation_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let place_name = {
        let app = state.read(cx);
        match app.channel_team_id(conversation_id) {
            Some(team_id) => {
                let mut teams = app.sidebar.teams.iter();
                let team = teams.find(|team| team.team.id == team_id);
                let team = team.map(|team| team.team.name.clone()).unwrap_or_default();
                let channel = app.channel_name(conversation_id).unwrap_or_default();
                format!("{team} > {channel}")
            }
            None => (app.sidebar.chats.iter())
                .find(|chat| chat.id == conversation_id)
                .map(chat_title)
                .unwrap_or_default(),
        }
    };
    let list =
        cx.new(|cx| WorkflowsList::new(state.clone(), conversation_id, place_name, window, cx));
    let search = list.read(cx).search.clone();
    let list = Rc::new(list);
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let manage = Button::new("manage-workflows")
            .label(tr("workflows_dialog.manage"))
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                app_base::open_link::open_url(cx, MANAGE_WORKFLOWS_URL);
            });
        dialog
            .title(tr("workflows_dialog.title"))
            .w(px(DIALOG_WIDTH))
            .child((*list).clone())
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().justify_start().child(manage))
    });
    window.defer(cx, move |window, cx| {
        search.update(cx, |search, cx| search.focus(window, cx));
    });
}

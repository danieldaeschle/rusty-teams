//! Apps in the message box: the list of them, the search of one, and the cards they made.

use std::time::Duration;

use app_cards::views::adaptive_card::card_view;
use app_cards::views::dialog_overlay::app_icon;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_news};
use gpui_kit::component::fluent::{
    MENU_ICON_LABEL_GAP, MENU_ITEM_GAP, MENU_ITEM_HEIGHT, MENU_ITEM_PADDING_X, MENU_LIST_PADDING,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    AppCommand, ChatApp, CommandKind, CommandOrigin, CommandPlace, CommandStep, ExtensionAnswer,
    ExtensionCard, ImageRef, OutgoingCard, PAGE_SIZE,
};

use super::Composer;
use crate::app_commands::{CommandRun, ResultPreview, shown_card};
use crate::card_state::CardScope;
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::image_memory::bounded;
use crate::views::widgets::symbol;

pub const APP_PICKER_TAG: &str = "composer/app-picker";
pub const APP_CARD_TAG: &str = "composer/app-card";
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const MENU_WIDTH: f32 = 340.;
const LIST_MAX_HEIGHT: f32 = 320.;
const SIDE_INSET: f32 = 12.;
const FIELD_HEIGHT: f32 = 32.;
const ICON_SIZE: f32 = 24.;
const ICON_RADIUS: f32 = 5.;
const THUMB_SIZE: f32 = 40.;
const TILE_HEIGHT: f32 = 96.;
const BUTTON_SIZE: f32 = 28.;
const CARD_MAX_WIDTH: f32 = 540.;
const CARD_MAX_HEIGHT: f32 = 220.;

enum Listing<T> {
    Loading,
    Ready(T),
    Failed(String),
}

enum Found {
    /// Nothing was searched yet.
    Idle,
    Loading,
    Cards {
        cards: Vec<ExtensionCard>,
        grid: bool,
        complete: bool,
    },
    Words(String),
    SignIn {
        url: String,
        title: Option<String>,
    },
}

struct OpenApp {
    app: ChatApp,
    /// The search shown, when the app has one.
    search: Option<AppCommand>,
    found: Found,
}

pub(super) struct AppPicker {
    apps: Listing<Vec<ChatApp>>,
    open: Option<OpenApp>,
    input: Entity<InputState>,
    /// An answer of an older question is dropped.
    generation: u64,
    task: Option<Task<()>>,
    _events: Subscription,
}

impl AppPicker {
    pub(super) fn input_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }
}

fn searches(app: &ChatApp) -> impl Iterator<Item = &AppCommand> {
    (app.commands.iter()).filter(|command| command.kind == CommandKind::Search)
}

impl Composer {
    pub(super) fn offers_apps(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        self.editing.is_none()
            && self.conversation_id.is_some()
            && (state.mode.demo || (state.engine.is_some() && !state.mode.read_only))
    }

    /// The cards of the message that is being written. An edited message has none.
    pub(super) fn app_cards(&self) -> &[OutgoingCard] {
        if self.editing.is_some() {
            return &[];
        }
        &self.app_cards
    }

    pub(super) fn open_app_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("composer.apps.search")));
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.app_search_changed(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.app_picker = Some(AppPicker {
            apps: Listing::Loading,
            open: None,
            input,
            generation: 0,
            task: None,
            _events: events,
        });
        let apps = (self.app.read(cx)).command_apps(&conversation_id, CommandPlace::Compose);
        cx.spawn(async move |this, cx| {
            let apps = apps.await;
            this.update(cx, |this, cx| {
                if this.conversation_id.as_deref() != Some(&conversation_id) {
                    return;
                }
                let listing = match apps {
                    Ok(Ok(apps)) => Listing::Ready(apps),
                    Ok(Err(reason)) => Listing::Failed(reason),
                    Err(_) => return,
                };
                if let Listing::Ready(apps) = &listing {
                    this.request_app_icons(apps, cx);
                }
                if let Some(picker) = &mut this.app_picker {
                    picker.apps = listing;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn request_app_icons(&self, apps: &[ChatApp], cx: &mut Context<Self>) {
        let icons = (apps.iter())
            .filter_map(|app| app.icon_url.clone())
            .filter(|url| teams_core::is_account_image_url(url))
            .map(|url| ImageRef {
                id: url.clone(),
                url,
                width: None,
                height: None,
                alt: None,
            })
            .collect();
        self.app
            .update(cx, |state, cx| state.request_images(icons, cx));
    }

    pub(super) fn close_app_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.app_picker.take().is_none() {
            return false;
        }
        self.focus(window, cx);
        cx.notify();
        true
    }

    /// Escape goes from an app back to the list, and then closes the list.
    pub(super) fn escape_app_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if (self.app_picker.as_ref()).is_some_and(|picker| picker.open.is_some()) {
            self.leave_app(window, cx);
            return true;
        }
        self.close_app_picker(window, cx)
    }

    fn command_run(&self, app: &ChatApp, command: &AppCommand, cx: &Context<Self>) -> CommandRun {
        CommandRun {
            app: app.clone(),
            command: command.clone(),
            origin: CommandOrigin {
                conversation_id: self.conversation_id.clone().unwrap_or_default(),
                message_id: None,
            },
            composer: cx.entity_id(),
            thread_root: self.draft_thread.clone(),
        }
    }

    /// An action of an app on a message. Its card comes here.
    pub fn start_message_action(
        &mut self,
        app: &ChatApp,
        command: &AppCommand,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        let mut run = self.command_run(app, command, cx);
        run.origin.message_id = Some(message_id.to_owned());
        self.app
            .update(cx, |state, cx| state.start_app_action(run, cx));
    }

    fn start_action(
        &mut self,
        app: &ChatApp,
        command: &AppCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = self.command_run(app, command, cx);
        self.close_app_picker(window, cx);
        self.app
            .update(cx, |state, cx| state.start_app_action(run, cx));
    }

    fn open_app(&mut self, app: ChatApp, window: &mut Window, cx: &mut Context<Self>) {
        let search = searches(&app).next().cloned();
        if let (None, [action]) = (&search, app.commands.as_slice()) {
            let action = action.clone();
            self.start_action(&app, &action, window, cx);
            return;
        }
        let Some(picker) = &mut self.app_picker else {
            return;
        };
        picker.open = Some(OpenApp {
            app,
            search: None,
            found: Found::Idle,
        });
        match search {
            Some(search) => self.show_app_search(search, window, cx),
            None => cx.notify(),
        }
    }

    fn show_app_search(&mut self, search: AppCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.app_picker else {
            return;
        };
        let hint = search.parameters.first().map(|parameter| {
            let described = parameter.description.clone();
            described.unwrap_or_else(|| parameter.title.clone())
        });
        let hint = hint.unwrap_or_else(|| tr("composer.apps.search_in_app"));
        let runs_at_once = search.initial_run || search.parameters.is_empty();
        if let Some(open) = &mut picker.open {
            open.search = Some(search);
            open.found = Found::Idle;
        }
        picker.generation += 1;
        picker.task = None;
        picker.input.update(cx, |input, cx| {
            input.set_placeholder(hint, window, cx);
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        if runs_at_once {
            self.search_app(0, Duration::ZERO, cx);
        }
        cx.notify();
    }

    fn leave_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.app_picker else {
            return;
        };
        picker.open = None;
        picker.generation += 1;
        picker.task = None;
        picker.input.update(cx, |input, cx| {
            input.set_placeholder(tr("composer.apps.search"), window, cx);
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn app_search_changed(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.app_picker else {
            return;
        };
        let typed = !picker.input.read(cx).value().trim().is_empty();
        let Some(open) = &mut picker.open else {
            cx.notify();
            return;
        };
        let runs_empty = (open.search.as_ref()).is_some_and(|search| search.initial_run);
        if typed || runs_empty {
            self.search_app(0, SEARCH_DEBOUNCE, cx);
            return;
        }
        open.found = Found::Idle;
        picker.generation += 1;
        picker.task = None;
        cx.notify();
    }

    fn search_app(&mut self, skip: usize, delay: Duration, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.app_picker else {
            return;
        };
        let typed = picker.input.read(cx).value().trim().to_owned();
        let Some(open) = &mut picker.open else {
            return;
        };
        let Some(command) = open.search.clone() else {
            return;
        };
        let app = open.app.clone();
        if skip == 0 {
            open.found = Found::Loading;
        }
        picker.generation += 1;
        let generation = picker.generation;
        let run = self.command_run(&app, &command, cx);
        let task = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let step = CommandStep::Search { typed, skip };
            let Ok(answer) =
                this.read_with(cx, |this, cx| this.app.read(cx).ask_command(&run, step))
            else {
                return;
            };
            let Ok(answer) = answer.await else { return };
            this.update(cx, |this, cx| this.show_found(generation, skip, answer, cx))
                .ok();
        });
        if let Some(picker) = &mut self.app_picker {
            picker.task = Some(task);
        }
        cx.notify();
    }

    fn show_found(
        &mut self,
        generation: u64,
        skip: usize,
        answer: Result<ExtensionAnswer, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = (self.app_picker.as_mut()).filter(|it| it.generation == generation)
        else {
            return;
        };
        let Some(open) = &mut picker.open else {
            return;
        };
        let more = match answer {
            Ok(ExtensionAnswer::Cards { cards, grid }) => Found::Cards {
                complete: cards.len() < PAGE_SIZE,
                cards,
                grid,
            },
            Ok(ExtensionAnswer::SignIn { url, title }) => Found::SignIn { url, title },
            Ok(ExtensionAnswer::Message(text)) | Err(text) => Found::Words(text),
            Ok(ExtensionAnswer::Dialog(_) | ExtensionAnswer::Nothing) => Found::Cards {
                cards: Vec::new(),
                grid: false,
                complete: true,
            },
        };
        match (&mut open.found, more) {
            (
                Found::Cards {
                    cards, complete, ..
                },
                more,
            ) if skip > 0 => {
                *complete = true;
                if let Found::Cards {
                    cards: next,
                    complete: last,
                    ..
                } = more
                {
                    *complete = last;
                    cards.extend(next);
                }
            }
            (found, more) => *found = more,
        }
        cx.notify();
    }

    /// Some apps give out the final card only once one of their results is picked.
    fn pick_result(&mut self, card: ExtensionCard, window: &mut Window, cx: &mut Context<Self>) {
        let Some((app, command)) = (self.app_picker.as_ref())
            .and_then(|picker| picker.open.as_ref())
            .and_then(|open| Some((open.app.clone(), open.search.clone()?)))
        else {
            return;
        };
        let run = self.command_run(&app, &command, cx);
        self.close_app_picker(window, cx);
        let Some(picked) = card.picked().cloned() else {
            self.add_app_card(run.outgoing_card(&card), cx);
            return;
        };
        self.app
            .update(cx, |state, cx| state.pick_app_result(run, picked, card, cx));
    }

    /// A card made for this message box; another one of the same chat leaves it alone.
    pub(super) fn receive_app_card(
        &mut self,
        run: &CommandRun,
        card: &OutgoingCard,
        cx: &mut Context<Self>,
    ) {
        let place = (&run.origin.conversation_id, run.thread_root.as_deref());
        if run.composer == cx.entity_id() && self.is_in(place.0, place.1) {
            self.add_app_card(card.clone(), cx);
        }
    }

    pub(super) fn add_app_card(&mut self, card: OutgoingCard, cx: &mut Context<Self>) {
        if let Some((waiting, ..)) = &mut self.draft_before_edit {
            waiting.cards.push(card.clone());
        }
        self.app_cards.push(card);
        self.schedule_draft_save(cx);
        cx.notify();
    }

    fn remove_app_card(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.app_cards.retain(|card| card.id != id);
        self.schedule_draft_save(cx);
        self.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_app_cards(&self, cx: &mut Context<Self>) -> Option<Div> {
        let cards = self.app_cards();
        if cards.is_empty() {
            return None;
        }
        let shown = cards
            .iter()
            .map(|card| self.render_app_card(card, cx))
            .collect::<Vec<_>>();
        Some(v_flex().w_full().mb(px(6.)).gap(px(6.)).children(shown))
    }

    fn render_app_card(&self, card: &OutgoingCard, cx: &mut Context<Self>) -> Stateful<Div> {
        let scope = CardScope::message("", &card.id, 0);
        let view = shown_card(card).map(|shown| card_view(&shown, &scope, None, cx));
        let id = card.id.clone();
        let group = joined([
            card.app_name.clone(),
            shown_card(card)
                .and_then(|shown| shown.plain_text())
                .unwrap_or_default(),
        ]);
        div()
            .id(ElementId::Name(format!("app-card-{id}").into()))
            .debug_selector(|| APP_CARD_TAG.into())
            .group_named(group)
            .relative()
            .w_full()
            .max_w(px(CARD_MAX_WIDTH))
            .child(
                div()
                    .id(ElementId::Name(format!("app-card-body-{id}").into()))
                    .w_full()
                    .max_h(px(CARD_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .rounded(px(10.))
                    .bg(theme::surface_raised())
                    .p(px(10.))
                    .pr(px(BUTTON_SIZE + 16.))
                    .map(|body| match view {
                        // Its buttons work once the message is sent.
                        Some(view) => body.child(
                            div()
                                .relative()
                                .child(view)
                                .child(div().absolute().top_0().left_0().size_full().occlude()),
                        ),
                        None => body.child(card.app_name.clone()),
                    }),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("app-card-close-{id}").into()))
                    .button_named(tr("common.remove"))
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .size(px(BUTTON_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .child(symbol("close", 16., theme::text_muted()))
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.remove_app_card(&id, window, cx);
                    })),
            )
    }

    pub(super) fn render_app_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.app_picker.as_ref()?;
        let menu = v_flex()
            .id(APP_PICKER_TAG)
            .debug_selector(|| APP_PICKER_TAG.into())
            .role(Role::Dialog)
            .aria_label(match &picker.open {
                Some(open) => open.app.name.clone(),
                None => tr("composer.apps.title"),
            })
            .absolute()
            .bottom(relative(1.))
            .right_0()
            .mb(px(6.))
            .w(px(MENU_WIDTH))
            .max_w(relative(1.))
            .py(MENU_LIST_PADDING)
            .gap(MENU_ITEM_GAP)
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.escape_app_picker(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.close_app_picker(window, cx);
            }));
        Some(match &picker.open {
            Some(open) => self.render_open_app(menu, picker, open, cx),
            None => self.render_app_list(menu, picker, cx),
        })
    }

    fn render_app_list(
        &self,
        menu: Stateful<Div>,
        picker: &AppPicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match &picker.apps {
            Listing::Loading => vec![note(tr("composer.attach.loading"))],
            Listing::Failed(reason) => vec![note(reason.clone())],
            Listing::Ready(apps) => {
                let typed = picker.input.read(cx).value().trim().to_lowercase();
                let rows = (apps.iter().enumerate())
                    .filter(|(_, app)| app.name.to_lowercase().contains(&typed))
                    .map(|(index, app)| self.app_row(index, app, cx).into_any_element())
                    .collect::<Vec<_>>();
                match rows.is_empty() {
                    false => rows,
                    true => vec![note(tr("composer.apps.no_results"))],
                }
            }
        };
        menu.child(field(&picker.input))
            .child(list("composer-app-list", body))
            .into_any_element()
    }

    fn app_row(&self, index: usize, app: &ChatApp, cx: &mut Context<Self>) -> Stateful<Div> {
        let opened = app.clone();
        row(("composer-app", index), app.name.clone())
            .debug_selector(move || format!("composer-app-{index}"))
            .h(px(40.))
            .child(app_icon(
                self.app.read(cx),
                app.icon_url.as_deref(),
                &app.name,
                ICON_SIZE,
                ICON_RADIUS,
            ))
            .child(label(app.name.clone()))
            .on_press(cx.listener(move |this, _, window, cx| {
                this.open_app(opened.clone(), window, cx);
            }))
    }

    fn render_open_app(
        &self,
        menu: Stateful<Div>,
        picker: &AppPicker,
        open: &OpenApp,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let app = &open.app;
        let back = div()
            .id("composer-app-back")
            .button_named(tr("composer.apps.back"))
            .size(px(BUTTON_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .child(symbol("arrow_back", 18., theme::text_soft()))
            .on_press(cx.listener(|this, _, window, cx| this.leave_app(window, cx)));
        let header = h_flex()
            .px(px(8.))
            .h(px(36.))
            .gap(px(8.))
            .items_center()
            .child(back)
            .child(app_icon(
                self.app.read(cx),
                app.icon_url.as_deref(),
                &app.name,
                ICON_SIZE,
                ICON_RADIUS,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(app.name.clone()),
            );
        let chosen = open.search.as_ref().map(|search| search.id.as_str());
        let tabs = (searches(app).count() > 1).then(|| {
            let tabs = searches(app)
                .enumerate()
                .map(|(index, search)| self.search_tab(index, search, chosen, cx))
                .collect::<Vec<_>>();
            h_flex()
                .px(px(SIDE_INSET))
                .gap(px(4.))
                .flex_wrap()
                .children(tabs)
        });
        let actions = (app.commands.iter().enumerate())
            .filter(|(_, command)| command.kind == CommandKind::Action)
            .map(|(index, action)| {
                let (app, started) = (app.clone(), action.clone());
                row(("composer-app-action", index), action.title.clone())
                    .h(MENU_ITEM_HEIGHT)
                    .child(label(action.title.clone()))
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.start_action(&app, &started, window, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let searching = open.search.is_some();
        menu.child(header)
            .children(tabs)
            .when(searching, |menu| {
                menu.child(field(&picker.input))
                    .children(self.render_found(&open.found, app, cx))
            })
            .when(searching && !actions.is_empty(), |menu| {
                menu.child(div().w_full().h(px(1.)).bg(theme::border()))
            })
            .when(!actions.is_empty(), |menu| {
                menu.child(v_flex().px(MENU_LIST_PADDING).children(actions))
            })
            .into_any_element()
    }

    fn search_tab(
        &self,
        index: usize,
        search: &AppCommand,
        chosen: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (selected, shown) = (chosen == Some(&search.id), search.clone());
        div()
            .id(("composer-app-search", index))
            .role(Role::Tab)
            .aria_label(search.title.clone())
            .aria_selected(selected)
            .px(px(10.))
            .py(px(4.))
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(theme::text_small())
            .when(selected, |tab| {
                tab.bg(theme::popup_hover()).text_color(theme::text())
            })
            .when(!selected, |tab| {
                tab.text_color(theme::text_soft())
                    .hover(|tab| tab.bg(theme::popup_hover()))
            })
            .child(search.title.clone())
            .on_press(cx.listener(move |this, _, window, cx| {
                this.show_app_search(shown.clone(), window, cx);
            }))
    }

    fn render_found(
        &self,
        found: &Found,
        app: &ChatApp,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let body = match found {
            Found::Idle => return None,
            Found::Loading => vec![note(tr("composer.attach.loading"))],
            Found::Words(text) => vec![note(text.clone())],
            Found::SignIn { url, title } => vec![self.render_sign_in(url, title.clone(), app, cx)],
            Found::Cards { cards, .. } if cards.is_empty() => {
                vec![note(tr("composer.apps.no_results"))]
            }
            Found::Cards {
                cards,
                grid,
                complete,
            } => {
                let shown = (cards.iter().enumerate())
                    .map(|(index, card)| self.result(index, card, *grid, cx).into_any_element())
                    .collect::<Vec<_>>();
                let mut body = match grid {
                    true => vec![
                        div()
                            .grid()
                            .grid_cols(2)
                            .gap(px(4.))
                            .children(shown)
                            .into_any_element(),
                    ],
                    false => shown,
                };
                if !complete {
                    let skip = cards.len();
                    body.push(
                        row("composer-app-more", tr("composer.apps.more"))
                            .h(MENU_ITEM_HEIGHT)
                            .child(label(tr("composer.apps.more")))
                            .on_press(cx.listener(move |this, _, _, cx| {
                                this.search_app(skip, Duration::ZERO, cx);
                            }))
                            .into_any_element(),
                    );
                }
                body
            }
        };
        Some(list("composer-app-results", body))
    }

    fn render_sign_in(
        &self,
        url: &str,
        title: Option<String>,
        app: &ChatApp,
        _: &mut Context<Self>,
    ) -> AnyElement {
        let url = url.to_owned();
        let title = title.unwrap_or_else(|| tr("composer.apps.sign_in"));
        v_flex()
            .px(MENU_ITEM_PADDING_X)
            .py(px(8.))
            .gap(px(8.))
            .items_start()
            .child(
                read_news(
                    "composer-app-sign-in-note",
                    tr_with("composer.apps.sign_in_needed", &[("app", &app.name)]),
                )
                .text_size(theme::text_small())
                .text_color(theme::text_soft()),
            )
            .child(
                div()
                    .id("composer-app-sign-in")
                    .button_named(title.clone())
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(theme::surface_raised())
                    .hover(|button| button.bg(theme::popup_hover()))
                    .text_size(theme::text_label())
                    .text_color(theme::accent_text())
                    .child(title)
                    .on_press(move |_, _, cx| app_base::open_link::open_url(cx, &url)),
            )
            .into_any_element()
    }

    fn result(
        &self,
        index: usize,
        card: &ExtensionCard,
        grid: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let preview = ResultPreview::of(card);
        let picked = card.clone();
        let picture = preview.image.clone().map(|url| {
            img(bounded(url))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        });
        let spoken = joined([preview.title.clone(), preview.detail.clone()]);
        let result = row(("composer-app-result", index), spoken)
            .debug_selector(move || format!("composer-app-result-{index}"))
            .on_press(cx.listener(move |this, _, window, cx| {
                this.pick_result(picked.clone(), window, cx);
            }));
        let words = v_flex()
            .flex_1()
            .min_w_0()
            .w_full()
            .child(label(preview.title.clone()))
            .when(!preview.detail.is_empty(), |words| {
                words.child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_soft())
                        .truncate()
                        .child(preview.detail.clone()),
                )
            });
        if !grid {
            return result
                .py(px(6.))
                .children(picture.map(|picture| {
                    div()
                        .size(px(THUMB_SIZE))
                        .flex_none()
                        .rounded(px(6.))
                        .overflow_hidden()
                        .child(picture)
                }))
                .child(words);
        }
        result
            .flex_col()
            .items_start()
            .gap(px(4.))
            .py(px(6.))
            .children(picture.map(|picture| {
                div()
                    .w_full()
                    .h(px(TILE_HEIGHT))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(picture)
            }))
            .when(!preview.title.is_empty(), |tile| tile.child(words))
    }
}

fn field(input: &Entity<InputState>) -> Div {
    h_flex()
        .mx(px(SIDE_INSET))
        .my(px(4.))
        .h(px(FIELD_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(8.))
        .items_center()
        .rounded(px(6.))
        .bg(theme::surface_raised())
        .child(symbol("search", 16., theme::text_muted()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).appearance(false).bordered(false)),
        )
}

fn list(id: &'static str, body: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .id(id)
        .max_h(px(LIST_MAX_HEIGHT))
        .px(MENU_LIST_PADDING)
        .overflow_y_scrollbar()
        .children(body)
        .into_any_element()
}

fn row(id: impl Into<ElementId>, spoken: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::MenuItem)
        .aria_label(spoken)
        .w_full()
        .flex_none()
        .px(MENU_ITEM_PADDING_X)
        .gap(MENU_ICON_LABEL_GAP)
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
}

fn label(text: String) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(theme::text_label())
        .text_color(theme::text())
        .child(text)
}

fn note(text: String) -> AnyElement {
    read_news("composer-app-note", text)
        .px(MENU_ITEM_PADDING_X)
        .py(px(10.))
        .text_size(theme::text_small())
        .text_color(theme::text_soft())
        .into_any_element()
}

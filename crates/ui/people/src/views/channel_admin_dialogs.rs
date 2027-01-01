use super::widgets::icon;
use app_ui_kit::form_field::{labeled, labeled_group};
use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::ChannelArchiving;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::team_admin::{can_create_channel, channel_name_problem};
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_GAP: f32 = 12.;
const ERROR_SIZE: f32 = 12.;

#[derive(Clone, Copy)]
enum LayoutField {
    Hidden,
    Private,
    ReadOnly,
    Offline,
    Saving,
    Loading,
    Unavailable,
    Ready { original: bool, selected: bool },
}

impl LayoutField {
    fn for_channel(app: &AppState, id: &str) -> Self {
        if !app.channel_admin(id).can_edit {
            Self::Hidden
        } else if app.channel_is_private(id) {
            Self::Private
        } else if app.channel_layout_saving(id) {
            Self::Saving
        } else if app.mode.read_only {
            Self::ReadOnly
        } else if !app.mode.demo && app.engine.is_none() {
            Self::Offline
        } else {
            app.editable_channel_layout(id)
                .map_or(Self::Loading, Self::ready)
        }
    }

    fn ready(threaded: bool) -> Self {
        Self::Ready {
            original: threaded,
            selected: threaded,
        }
    }

    fn change(self) -> Option<bool> {
        match self {
            Self::Ready { original, selected } if original != selected => Some(selected),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
struct ChannelChanges {
    name_changed: bool,
    description: Option<String>,
    layout: Option<bool>,
}

impl ChannelChanges {
    fn new(
        original_name: &str,
        name: &str,
        original_description: &str,
        description: &str,
        layout: LayoutField,
    ) -> Self {
        Self {
            name_changed: name != original_name,
            description: (description != original_description).then(|| description.to_owned()),
            layout: layout.change(),
        }
    }

    fn details_changed(&self) -> bool {
        self.name_changed || self.description.is_some()
    }
}

struct EditChannelForm {
    state: Entity<AppState>,
    channel_id: String,
    name: Entity<InputState>,
    description: Entity<InputState>,
    original_name: String,
    original_description: String,
    layout: LayoutField,
    _subscriptions: Vec<Subscription>,
}

impl EditChannelForm {
    fn new(
        state: Entity<AppState>,
        channel_id: String,
        current_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("channel_dialog.name_placeholder"))
                .default_value(current_name.to_owned())
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("channel_dialog.description_placeholder"))
        });
        let subscriptions = vec![
            cx.observe_in(&state, window, |form: &mut Self, state, window, cx| {
                let app = state.read(cx);
                if app.channel_layout_saving(&form.channel_id)
                    == matches!(form.layout, LayoutField::Saving)
                {
                    return;
                }
                // Re-read the confirmed layout without replacing text typed while waiting.
                if matches!(form.layout, LayoutField::Saving)
                    && let Ok(Some(channel)) = app.store.channel(&form.channel_id)
                {
                    form.confirm_name(channel.name, window, cx);
                }
                form.layout = LayoutField::for_channel(state.read(cx), &form.channel_id);
                window.refresh();
                cx.notify();
            }),
            cx.subscribe_in(&name, window, Self::on_input),
            cx.subscribe_in(&description, window, Self::on_input),
        ];
        let loading = state.update(cx, |app, cx| app.load_channel_description(&channel_id, cx));
        cx.spawn_in(window, async move |form, cx| {
            let loaded = loading.await;
            form.update_in(cx, |form, window, cx| {
                form.fill_description(loaded, window, cx)
            })
            .ok();
        })
        .detach();
        let layout = LayoutField::for_channel(state.read(cx), &channel_id);
        if matches!(layout, LayoutField::Loading) {
            let refresh = state.update(cx, |app, cx| app.refresh_channel_layout(&channel_id, cx));
            cx.spawn_in(window, async move |form, cx| {
                let refreshed = refresh.await;
                let _ = form.update_in(cx, |form, window, cx| {
                    form.layout =
                        match LayoutField::for_channel(form.state.read(cx), &form.channel_id) {
                            LayoutField::Loading => LayoutField::Unavailable,
                            LayoutField::Ready { .. } if !refreshed => LayoutField::Unavailable,
                            status => status,
                        };
                    window.refresh();
                    cx.notify();
                });
            })
            .detach();
        }
        EditChannelForm {
            state,
            channel_id,
            original_name: name.read(cx).value().to_string(),
            name,
            description,
            original_description: String::new(),
            layout,
            _subscriptions: subscriptions,
        }
    }

    fn confirm_name(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.name.read(cx).value().as_str() == self.original_name && name != self.original_name {
            self.name
                .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
        }
        self.original_name = name;
    }

    fn fill_description(
        &mut self,
        loaded: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = loaded else {
            return;
        };
        if self.description.read(cx).value().is_empty() {
            self.description
                .update(cx, |input, cx| input.set_value(text, window, cx));
            // The single-line input strips line breaks. Compare with its displayed
            // value, so an untouched multiline description never becomes an edit.
            self.original_description = self.description.read(cx).value().to_string();
        } else {
            self.original_description = text;
        }
        window.refresh();
        cx.notify();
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
        window.refresh();
        cx.notify();
    }

    fn choose_layout(&mut self, value: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let LayoutField::Ready { selected, .. } = &mut self.layout {
            *selected = value;
            window.refresh();
            cx.notify();
        }
    }

    fn layout_card(&self, threads: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected =
            matches!(self.layout, LayoutField::Ready { selected, .. } if selected == threads);
        let enabled = matches!(self.layout, LayoutField::Ready { .. });
        let (id, title, detail) = if threads {
            (
                "layout-threads",
                "conversation.thread_pane.threads",
                "channel_dialog.threads_detail",
            )
        } else {
            (
                "layout-posts",
                "conversation.tab.posts",
                "channel_dialog.posts_detail",
            )
        };
        v_flex()
            .id(id)
            .role(Role::RadioButton)
            .aria_label(tr(title))
            .aria_description(tr(detail))
            .aria_toggled(selected.into())
            .aria_disabled(!enabled)
            .flex_1()
            .min_w_0()
            .p(px(8.))
            .gap(px(5.))
            .rounded(px(9.))
            .border_2()
            .border_color(if selected {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(theme::surface_raised())
            .when(enabled, |card| {
                card.cursor_pointer()
                    // Enter chooses the card, not "Save".
                    .key_context("Button")
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(|card| card.border_color(theme::text()))
                    .hover(|card| card.bg(theme::popup_hover()))
                    .on_click(cx.listener(move |form, _, window, cx| {
                        form.choose_layout(threads, window, cx)
                    }))
                    .on_key_down(cx.listener(move |form, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            form.choose_layout(threads, window, cx);
                        }
                    }))
            })
            .child(
                div()
                    .w_full()
                    .h(px(94.))
                    .rounded(px(5.))
                    .overflow_hidden()
                    .bg(theme::background())
                    .child(if threads {
                        threads_preview()
                    } else {
                        posts_preview()
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .text_color(theme::text())
                    .text_size(px(14.))
                    .line_height(px(19.))
                    .child(tr(title))
                    .when(selected, |row| {
                        row.child(
                            h_flex()
                                .size(px(17.))
                                .rounded_full()
                                .bg(theme::accent())
                                .items_center()
                                .justify_center()
                                .child(icon(IconName::Check, 12., theme::on_accent())),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(13.))
                    .line_height(px(17.))
                    .text_color(theme::text_muted())
                    .child(tr(detail)),
            )
    }

    fn changes(&self, cx: &App) -> ChannelChanges {
        ChannelChanges::new(
            &self.original_name,
            &self.name.read(cx).value(),
            &self.original_description,
            &self.description.read(cx).value(),
            self.layout,
        )
    }

    fn can_save(&self, cx: &App) -> bool {
        if matches!(self.layout, LayoutField::Saving)
            || self.state.read(cx).channel_layout_saving(&self.channel_id)
        {
            return false;
        }
        let changes = self.changes(cx);
        if changes.details_changed() {
            can_create_channel(&self.name.read(cx).value())
        } else {
            changes.layout.is_some()
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_save(cx) {
            return false;
        }
        let changes = self.changes(cx);
        let name = changes
            .name_changed
            .then(|| self.name.read(cx).value().to_string());
        self.state.update(cx, |state, cx| {
            // Never resend channel details for a layout-only edit.
            if let Some(threaded) = changes.layout {
                let details = changes
                    .details_changed()
                    .then_some((name, changes.description));
                return state.set_channel_layout(&self.channel_id, threaded, details, cx);
            } else if changes.details_changed() {
                state.edit_channel(
                    &self.channel_id,
                    name.as_deref(),
                    changes.description.as_deref(),
                    cx,
                );
            }
            true
        })
    }
}

fn stroke(width: f32, color: Hsla) -> Div {
    div().w(px(width)).h(px(3.)).rounded_full().bg(color)
}

fn posts_preview() -> Div {
    let post = |width| {
        v_flex()
            .w_full()
            .gap(px(3.))
            .p(px(5.))
            .rounded(px(4.))
            .bg(theme::surface_raised())
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.))
                    .child(div().size(px(7.)).rounded_full().bg(theme::accent()))
                    .child(stroke(width, theme::text())),
            )
            .child(stroke(118., theme::text_muted().opacity(0.65)))
            .child(
                h_flex()
                    .pl(px(12.))
                    .gap(px(4.))
                    .items_center()
                    .child(div().size(px(5.)).rounded_full().bg(theme::text_muted()))
                    .child(stroke(43., theme::accent())),
            )
    };
    v_flex()
        .size_full()
        .p(px(6.))
        .justify_between()
        .child(
            div()
                .w(px(50.))
                .h(px(9.))
                .rounded(px(3.))
                .bg(theme::accent()),
        )
        .child(post(70.))
        .child(post(48.))
}

fn threads_preview() -> Div {
    let column = |pane: bool| {
        let bubble = |width, own| {
            h_flex()
                .w_full()
                .items_center()
                .gap(px(4.))
                .when(own, |row| row.justify_end())
                .when(!own, |row| {
                    row.child(div().size(px(8.)).rounded_full().bg(theme::accent()))
                })
                .child(
                    div()
                        .rounded(px(6.))
                        .p(px(4.))
                        .bg(if own {
                            theme::bubble_own()
                        } else {
                            theme::bubble_other()
                        })
                        .child(stroke(width, theme::text().opacity(0.5))),
                )
        };
        v_flex()
            .h_full()
            .p(px(6.))
            .justify_between()
            .when(pane, |col| {
                col.w(relative(0.39))
                    .bg(theme::surface())
                    .border_l_1()
                    .border_color(theme::border())
                    .child(stroke(34., theme::text_muted()))
            })
            .when(!pane, |col| {
                col.flex_1()
                    .child(bubble(44., false))
                    .child(div().pl(px(12.)).child(stroke(32., theme::accent())))
            })
            .when(pane, |col| col.child(bubble(20., false)))
            .child(bubble(if pane { 20. } else { 39. }, true))
            .child(bubble(if pane { 18. } else { 55. }, false))
            .child(
                h_flex()
                    .w_full()
                    .h(px(13.))
                    .px(px(4.))
                    .rounded(px(4.))
                    .bg(theme::row_hover())
                    .items_center()
                    .justify_between()
                    .child(stroke(16., theme::text_muted()))
                    .child(div().size(px(6.)).rounded_full().bg(theme::accent())),
            )
    };
    h_flex()
        .size_full()
        .child(column(false))
        .child(column(true))
}

impl Render for EditChannelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = channel_name_problem(&self.name.read(cx).value());
        v_flex()
            .debug_selector(|| "edit-channel".into())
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
                &tr("channel_dialog.description"),
                Input::new(&self.description),
            ))
            .when(!matches!(self.layout, LayoutField::Hidden), |form| {
                let message = match self.layout {
                    LayoutField::Hidden => return form,
                    LayoutField::Private => "channel_dialog.layout_private",
                    LayoutField::ReadOnly => "channel_dialog.layout_read_only",
                    LayoutField::Offline => "channel_dialog.layout_offline",
                    LayoutField::Saving => "channel_dialog.layout_saving",
                    LayoutField::Loading => "channel_dialog.layout_loading",
                    LayoutField::Unavailable => "channel_dialog.layout_unavailable",
                    LayoutField::Ready { .. } => "channel_dialog.layout_shared",
                };
                let choices = h_flex()
                    .items_stretch()
                    .gap_2()
                    .w_full()
                    .child(self.layout_card(false, cx))
                    .child(self.layout_card(true, cx));
                let field = v_flex().gap_2().child(choices);
                form.child(labeled_group(
                    &tr("channel_dialog.layout"),
                    field.child(
                        read_text("channel-layout-note", tr(message))
                            .text_size(px(13.))
                            .text_color(theme::text_muted()),
                    ),
                ))
            })
    }
}

pub fn open_edit_channel_dialog(
    state: Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (channel_name, team_name) = {
        let app = state.read(cx);
        let channel_name = app.channel_name(channel_id).unwrap_or_default();
        let team_name = app
            .channel_team_id(channel_id)
            .and_then(|team_id| app.team_name(&team_id))
            .unwrap_or_default();
        (channel_name, team_name)
    };
    let title = tr_with(
        "channel_dialog.edit_title",
        &[("channel", &channel_name), ("team", &team_name)],
    );
    let channel_id = channel_id.to_owned();
    let form = cx.new(|cx| EditChannelForm::new(state, channel_id, &channel_name, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let can_save = form.read(cx).can_save(cx);
        let footer = DialogFooter::new()
            .child(
                Button::new("edit-channel-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("edit-channel-save")
                    .primary()
                    .label(tr("common.save"))
                    .disabled(!can_save)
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
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}

pub fn confirm_leave_channel(
    state: Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let channel_name = state.read(cx).channel_name(channel_id).unwrap_or_default();
    let text = tr_with(
        "channel_dialog.leave_channel_text",
        &[("channel", &channel_name)],
    );
    let channel_id = channel_id.to_owned();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, channel_id) = (state.clone(), channel_id.clone());
        let cancel = Button::new("leave-channel-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let leave = Button::new("leave-channel-confirm")
            .label(tr("channel_dialog.leave_channel_confirm"))
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.leave_channel(&channel_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("channel_dialog.leave_channel_title"))
            .description(text.clone())
            .footer(DialogFooter::new().child(cancel).child(leave))
            .on_ok(|_, _, _| false)
    });
}

pub fn confirm_archive_channel(
    state: Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let channel_name = state.read(cx).channel_name(channel_id).unwrap_or_default();
    let title = tr_with("channel_archive.title", &[("channel", &channel_name)]);
    let channel_id = channel_id.to_owned();
    let read_only_site = cx.new(|_| false);
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (state, channel_id) = (state.clone(), channel_id.clone());
        let (checked, checkbox) = (*read_only_site.read(cx), read_only_site.clone());
        let cancel = Button::new("archive-channel-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let archive = Button::new("archive-channel-confirm")
            .debug_selector(|| "archive-channel-confirm".into())
            .label(tr("team_dialog.archive"))
            .primary()
            .on_click(move |_, window, cx| {
                let change = ChannelArchiving::Archive {
                    read_only_site: checked,
                };
                state.update(cx, |state, cx| {
                    state.archive_channel(&channel_id, change, cx)
                });
                window.close_dialog(cx);
            });
        let site = Checkbox::new("archive-channel-site")
            .label(tr("team_dialog.archive_check"))
            .checked(checked)
            .on_click(move |now, window, cx| {
                checkbox.update(cx, |checked, _| *checked = *now);
                window.refresh();
            });
        let text = tr("channel_archive.text");
        dialog
            .title(title.clone())
            .accessibility_description(text.clone())
            .w(px(DIALOG_WIDTH))
            .child(
                v_flex()
                    .gap_4()
                    .child(read_text("archive-channel-text", text))
                    .child(site),
            )
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().child(cancel).child(archive))
    });
}

pub fn confirm_delete_channel(
    state: Entity<AppState>,
    channel_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (channel_name, private) = {
        let app = state.read(cx);
        (
            app.channel_name(channel_id).unwrap_or_default(),
            app.channel_is_private(channel_id),
        )
    };
    let description = if private {
        tr_with(
            "channel_dialog.delete_private",
            &[("channel", &channel_name)],
        )
    } else {
        tr_with(
            "channel_dialog.delete_standard",
            &[("channel", &channel_name)],
        )
    };
    let channel_id = channel_id.to_owned();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, channel_id) = (state.clone(), channel_id.clone());
        let cancel = Button::new("delete-channel-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("delete-channel-confirm")
            .label(tr("common.delete"))
            .danger()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.delete_channel(&channel_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("channel_dialog.delete_title"))
            .description(description.clone())
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}

#[cfg(test)]
mod channel_edit_tests {
    use super::{ChannelChanges, LayoutField};

    fn with_editor(
        cx: &mut gpui_kit::TestAppContext,
        check: impl FnOnce(
            &mut super::EditChannelForm,
            &mut gpui_kit::Window,
            &mut gpui_kit::Context<super::EditChannelForm>,
        ),
    ) {
        use crate::app_state::{AppState, Mode};
        use gpui_kit::*;
        cx.update(gpui_kit::init);
        let (handle, form) = cx.update(|cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| {
                AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| super::EditChannelForm::new(app, "test".into(), "Test", window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                check(form, window, cx);
            });
        });
    }

    #[gpui_kit::test]
    fn channel_edit_after_delayed_rename_preserves_user_input(cx: &mut gpui_kit::TestAppContext) {
        with_editor(cx, |form, window, cx| {
            form.layout = LayoutField::Saving;
            form.description
                .update(cx, |input, cx| input.set_value("Draft", window, cx));
            assert!(!form.submit(cx));
            form.confirm_name("Confirmed".into(), window, cx);
            form.layout = LayoutField::ready(true);
            assert_eq!(form.name.read(cx).value().as_str(), "Confirmed");
            assert!(!form.changes(cx).name_changed);
            assert_eq!(form.changes(cx).description.as_deref(), Some("Draft"));
            form.name
                .update(cx, |input, cx| input.set_value("My edit", window, cx));
            form.confirm_name("Another rename".into(), window, cx);
            assert_eq!(form.name.read(cx).value().as_str(), "My edit");
            assert!(form.changes(cx).name_changed);
        });
    }

    #[gpui_kit::test]
    fn channel_layout_pending_save_keeps_edits_open(cx: &mut gpui_kit::TestAppContext) {
        with_editor(cx, |form, window, cx| {
            form.layout = LayoutField::Saving;
            form.name
                .update(cx, |input, cx| input.set_value("Renamed", window, cx));
            form.choose_layout(true, window, cx);
            assert!(!form.can_save(cx));
            assert!(!form.submit(cx));
            assert!(form.changes(cx).layout.is_none());

            form.layout = LayoutField::ready(true);
            assert!(form.changes(cx).details_changed());
            assert!(form.can_save(cx));
        });
    }

    #[gpui_kit::test]
    fn channel_layout_rejected_submission_keeps_combined_edit(cx: &mut gpui_kit::TestAppContext) {
        with_editor(cx, |form, window, cx| {
            // The form has a selection but the store has no editable target.
            form.layout = LayoutField::ready(false);
            form.choose_layout(true, window, cx);
            form.description
                .update(cx, |input, cx| input.set_value("Draft", window, cx));
            assert!(form.can_save(cx));
            let draft = form.changes(cx);
            assert!(draft.details_changed());
            assert_eq!(draft.layout, Some(true));
            assert!(!form.submit(cx));
            assert_eq!(form.changes(cx), draft);
        });
    }

    #[gpui_kit::test]
    fn channel_layout_preserves_multiline_description(cx: &mut gpui_kit::TestAppContext) {
        with_editor(cx, |form, window, cx| {
            form.fill_description(Some("One\r\nTwo\nThree".into()), window, cx);
            form.layout = LayoutField::ready(false);
            form.choose_layout(true, window, cx);
            assert_eq!(form.changes(cx).layout, Some(true));
            assert!(!form.changes(cx).details_changed());
        });
    }

    #[test]
    fn layout_only_never_resends_details() {
        for original in [true, false] {
            let layout = LayoutField::Ready {
                original,
                selected: !original,
            };
            let edits = ChannelChanges::new("Test", "Test", "Note", "Note", layout);
            assert!(!edits.details_changed());
            assert_eq!(edits.layout, Some(!original));
        }
    }

    #[test]
    fn restoring_the_selection_or_missing_layout_never_writes_layout() {
        for layout in [
            LayoutField::ready(true),
            LayoutField::ready(false),
            LayoutField::Hidden,
            LayoutField::Private,
            LayoutField::ReadOnly,
            LayoutField::Offline,
            LayoutField::Unavailable,
            LayoutField::Loading,
        ] {
            let edits = ChannelChanges::new("Test", "Test", "Note", "Note", layout);
            assert!(!edits.details_changed());
            assert_eq!(edits.layout, None);
            let cleared = ChannelChanges::new("Test", "Test", "Note", "", layout);
            assert!(cleared.details_changed());
            assert_eq!(cleared.description.as_deref(), Some(""));
            assert_eq!(cleared.layout, None);
        }
    }

    #[test]
    fn renaming_and_switching_does_not_replace_description() {
        let edits = ChannelChanges::new(
            "Test",
            "New",
            "Note",
            "Note",
            LayoutField::Ready {
                original: false,
                selected: true,
            },
        );
        assert!(edits.details_changed());
        assert_eq!(edits.description, None);
        assert_eq!(edits.layout, Some(true));
    }
}

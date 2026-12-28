use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::new_meeting_dialog::labeled;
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
    Loading,
    Unavailable,
    Ready { original: bool, selected: bool },
}

impl LayoutField {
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
        let layout = if !state.read(cx).can_request_channel_layout(&channel_id) {
            LayoutField::Hidden
        } else if let Some(current) = state.read(cx).editable_channel_layout(&channel_id) {
            LayoutField::ready(current)
        } else {
            let refresh = state.update(cx, |app, cx| app.refresh_channel_layout(&channel_id, cx));
            cx.spawn_in(window, async move |form, cx| {
                let refreshed = refresh.await;
                let _ = form.update_in(cx, |form, window, cx| {
                    let app = form.state.read(cx);
                    form.layout = if !app.can_request_channel_layout(&form.channel_id) {
                        LayoutField::Hidden
                    } else {
                        app.editable_channel_layout(&form.channel_id)
                            .filter(|_| refreshed)
                            .map_or(LayoutField::Unavailable, LayoutField::ready)
                    };
                    window.refresh();
                    cx.notify();
                });
            })
            .detach();
            LayoutField::Loading
        };
        EditChannelForm {
            state,
            channel_id,
            name,
            description,
            original_name: current_name.to_owned(),
            original_description: String::new(),
            layout,
            _subscriptions: subscriptions,
        }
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
        self.original_description = text.clone();
        if self.description.read(cx).value().is_empty() {
            self.description
                .update(cx, |input, cx| input.set_value(text, window, cx));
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
        let name = self.name.read(cx).value();
        self.state.update(cx, |state, cx| {
            // Never resend channel details for a layout-only edit.
            if changes.details_changed() {
                state.edit_channel(&self.channel_id, &name, changes.description.as_deref(), cx);
            }
            if let Some(threaded) = changes.layout {
                state.set_channel_layout(&self.channel_id, threaded, cx);
            }
        });
        true
    }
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
                    div()
                        .text_size(px(ERROR_SIZE))
                        .text_color(theme::red_soft())
                        .child(problem),
                )
            })
            .child(labeled(
                &tr("channel_dialog.description"),
                Input::new(&self.description),
            ))
            .when(!matches!(self.layout, LayoutField::Hidden), |form| {
                let mut field = v_flex().gap_2();
                let message = match self.layout {
                    LayoutField::Hidden => return form,
                    LayoutField::Loading => "channel_dialog.layout_loading",
                    LayoutField::Unavailable => "channel_dialog.layout_unavailable",
                    LayoutField::Ready { selected, .. } => {
                        let mut choices = gpui_kit::component::h_flex().gap_2();
                        for (key, label, value) in [
                            ("layout-posts", "conversation.tab.posts", false),
                            ("layout-threads", "conversation.thread_pane.threads", true),
                        ] {
                            choices = choices.child(
                                Button::new(key)
                                    .flex_1()
                                    .label(tr(label))
                                    .when(selected == value, |button| button.primary())
                                    .on_click(cx.listener(move |form, _, window, cx| {
                                        if let LayoutField::Ready { selected, .. } =
                                            &mut form.layout
                                        {
                                            *selected = value;
                                            window.refresh();
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        field = field.child(choices);
                        "channel_dialog.layout_shared"
                    }
                };
                form.child(labeled(
                    &tr("channel_dialog.layout"),
                    field.child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme::text_muted())
                            .child(tr(message)),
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
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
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

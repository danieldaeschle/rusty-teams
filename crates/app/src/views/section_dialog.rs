use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::data::section_icon;
use crate::emoji;
use crate::emoticons;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

const DIALOG_WIDTH: f32 = 380.;
const ICON_BUTTON: f32 = 32.;
const EMOJI_COLUMNS: usize = 8;
const EMOJI_CELL: f32 = 32.;
const EMOJI_GRID_HEIGHT: f32 = 224.;
const ICON_SIZE: f32 = 18.;

#[derive(Clone)]
pub enum SectionNameTarget {
    New,
    Rename {
        folder_id: String,
        name: String,
        emoji: Option<String>,
    },
}

impl SectionNameTarget {
    fn title(&self) -> String {
        match self {
            SectionNameTarget::New => tr("sidebar.new_section"),
            SectionNameTarget::Rename { .. } => tr("sidebar.rename_section"),
        }
    }

    fn confirm_label(&self) -> String {
        match self {
            SectionNameTarget::New => tr("common.create"),
            SectionNameTarget::Rename { .. } => tr("section_dialog.rename"),
        }
    }

    fn emoji(&self) -> Option<String> {
        match self {
            SectionNameTarget::New => None,
            SectionNameTarget::Rename { emoji, .. } => emoji.clone(),
        }
    }
}

pub fn clean_section_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn emoji_choices(query: &str) -> Vec<&'static str> {
    let query = query.trim();
    let found: Vec<&'static str> = if query.is_empty() {
        emoji::glyphs().collect()
    } else {
        emoji::search(query, &[], usize::MAX)
            .into_iter()
            .map(|found| found.glyph)
            .collect()
    };
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|glyph| chatsvc::emotion_key(glyph).is_some())
        .filter(|glyph| seen.insert(*glyph))
        .collect()
}

fn team_emoji_id(glyph: &str) -> Option<String> {
    chatsvc::emotion_key(glyph)
        .map(str::to_owned)
        .or_else(|| emoticons::resolve(None, glyph).map(|resolved| resolved.emoticon.id.to_owned()))
}

fn emoji_rows(choices: Vec<&'static str>) -> Vec<Vec<&'static str>> {
    choices
        .chunks(EMOJI_COLUMNS)
        .map(|row| row.to_vec())
        .collect()
}

struct SectionNameForm {
    state: Entity<AppState>,
    target: SectionNameTarget,
    name: Entity<InputState>,
    emoji: Option<String>,
    picker_open: bool,
    query: Entity<InputState>,
    rows: Vec<Vec<&'static str>>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl SectionNameForm {
    fn new(
        state: Entity<AppState>,
        target: SectionNameTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let current = match &target {
            SectionNameTarget::New => String::new(),
            SectionNameTarget::Rename { name, .. } => name.clone(),
        };
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("section_dialog.name_placeholder"))
                .default_value(current)
        });
        let query =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("fun_picker.search_emoji")));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, Self::on_enter),
            cx.subscribe_in(&query, window, Self::on_query),
        ];
        let emoji = target.emoji();
        SectionNameForm {
            state,
            target,
            name,
            emoji,
            picker_open: false,
            query,
            rows: emoji_rows(emoji_choices("")),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn on_enter(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) && self.submit(cx) {
            window.close_dialog(cx);
        }
    }

    fn on_query(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.rows = emoji_rows(emoji_choices(&self.query.read(cx).value()));
                self.reset_scroll();
                cx.notify();
            }
            _ => {}
        }
    }

    fn reset_scroll(&self) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(Point::default());
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_open {
            self.close_picker(window, cx);
            return;
        }
        self.picker_open = true;
        self.rows = emoji_rows(emoji_choices(&self.query.read(cx).value()));
        self.reset_scroll();
        self.query.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = false;
        self.rows = emoji_rows(emoji_choices(""));
        self.reset_scroll();
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.name.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn choose_emoji(&mut self, glyph: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = team_emoji_id(glyph) else {
            return;
        };
        self.emoji = Some(id);
        self.close_picker(window, cx);
    }

    fn remove_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.emoji = None;
        self.close_picker(window, cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(name) = clean_section_name(&self.name.read(cx).value()) else {
            return false;
        };
        let target = self.target.clone();
        let emoji = self.emoji.clone();
        self.state.update(cx, |state, cx| match target {
            SectionNameTarget::New => state.create_section(&name, emoji.as_deref(), cx),
            SectionNameTarget::Rename {
                folder_id,
                name: original_name,
                emoji: original_emoji,
            } => {
                let normalized_emoji = emoji.filter(|id| !id.is_empty());
                let original_emoji = original_emoji.filter(|id| !id.is_empty());
                let name = (name != original_name).then_some(name);
                let emoji = (normalized_emoji != original_emoji).then_some(normalized_emoji);
                state.rename_section(
                    &folder_id,
                    name.as_deref(),
                    emoji.as_ref().map(|emoji| emoji.as_deref()),
                    cx,
                );
            }
        });
        true
    }

    fn icon_button(&self, form: Entity<Self>) -> impl IntoElement {
        let has_emoji = self.emoji.as_deref().is_some_and(|id| !id.is_empty());
        let glyph = section_icon(self.emoji.as_deref());
        let tooltip = if has_emoji {
            tr("section_dialog.icon_menu_header")
        } else {
            tr("section_dialog.icon_add_tooltip")
        };
        let menu_form = form.clone();
        Button::new("section-icon-button")
            .ghost()
            .size(px(ICON_BUTTON))
            .p_0()
            .tooltip(tooltip)
            .child(if let Some(glyph) = glyph {
                div()
                    .text_size(px(ICON_SIZE))
                    .font_family(theme::EMOJI_FONT_FAMILY)
                    .child(emoticons::emoji_presentation(glyph))
                    .into_any_element()
            } else {
                icon(
                    IconName::FaceSlightlySmiling,
                    ICON_SIZE,
                    theme::text_muted(),
                )
                .into_any_element()
            })
            .dropdown_menu(move |menu, _, _| {
                let mut menu =
                    menu.item(PopupMenuItem::label(tr("section_dialog.icon_menu_header")));
                let change_form = menu_form.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("section_dialog.icon_change")).on_click(
                        move |_, window, cx| {
                            change_form.update(cx, |form, cx| form.open_picker(window, cx));
                        },
                    ),
                );
                if has_emoji {
                    let remove_form = menu_form.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr("section_dialog.icon_remove")).on_click(
                            move |_, window, cx| {
                                remove_form.update(cx, |form, cx| form.remove_emoji(window, cx));
                            },
                        ),
                    );
                }
                menu
            })
    }

    fn picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.rows.is_empty();
        let grid = uniform_list(
            "section-emoji-grid",
            self.rows.len(),
            cx.processor(
                |this, range: std::ops::Range<usize>, _: &mut Window, cx| -> Vec<Div> {
                    range
                        .map(|row_index| {
                            let cells = this.rows[row_index]
                                .iter()
                                .enumerate()
                                .map(|(column, glyph)| {
                                    let glyph = *glyph;
                                    let index = row_index * EMOJI_COLUMNS + column;
                                    div()
                                        .id(("section-emoji-cell", index))
                                        .size(px(EMOJI_CELL))
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.))
                                        .text_size(px(20.))
                                        .font_family(theme::EMOJI_FONT_FAMILY)
                                        .cursor_pointer()
                                        .hover(|cell| cell.bg(theme::popup_hover()))
                                        .child(emoticons::emoji_presentation(glyph))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.choose_emoji(glyph, window, cx)
                                        }))
                                })
                                .collect::<Vec<_>>();
                            h_flex().h(px(EMOJI_CELL)).gap(px(2.)).children(cells)
                        })
                        .collect::<Vec<_>>()
                },
            ),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(px(EMOJI_GRID_HEIGHT));
        let form = cx.entity();
        v_flex()
            .id("section-emoji-picker")
            .debug_selector(|| "section-emoji-picker".into())
            .w_full()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(8.))
            .flyout_surface()
            .capture_action(cx.listener(|form, _: &Escape, window, cx| {
                form.close_picker(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|form, _: &Enter, window, cx| {
                if let Some(glyph) = form.rows.first().and_then(|row| row.first()).copied() {
                    form.choose_emoji(glyph, window, cx);
                }
                cx.stop_propagation();
            }))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(tr("section_dialog.icon_menu_header")),
                    )
                    .child(
                        Button::new("section-emoji-close")
                            .ghost()
                            .size(px(22.))
                            .p_0()
                            .icon(IconName::X)
                            .on_click(move |_, window, cx| {
                                form.update(cx, |form, cx| form.close_picker(window, cx));
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(30.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(theme::popup_hover())
                    .child(Input::new(&self.query).appearance(false).bordered(false)),
            )
            .when(empty, |panel| {
                panel.child(
                    div()
                        .py(px(18.))
                        .flex()
                        .justify_center()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(tr("fun_picker.no_emoji_found")),
                )
            })
            .when(!empty, |panel| panel.child(grid))
    }
}

impl Render for SectionNameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = cx.entity();
        let icon_button = self.icon_button(form);
        v_flex()
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(icon_button)
                    .child(div().flex_1().min_w_0().child(Input::new(&self.name))),
            )
            .when(self.picker_open, |form| form.child(self.picker(cx)))
    }
}

pub fn open_section_name_dialog(
    state: Entity<AppState>,
    target: SectionNameTarget,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, confirm_label) = (target.title(), target.confirm_label());
    let form = cx.new(|cx| SectionNameForm::new(state, target, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let submit_form = form.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("section-name-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("section-name-confirm")
                    .primary()
                    .label(confirm_label.clone())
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
        field.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{clean_section_name, emoji_choices, emoji_rows, team_emoji_id};

    #[test]
    fn section_names_are_trimmed_and_never_empty() {
        assert_eq!(clean_section_name("  Todo "), Some("Todo".to_owned()));
        assert_eq!(clean_section_name("   "), None);
    }

    #[test]
    fn picked_emoji_uses_the_primary_teams_icon_id() {
        assert_eq!(team_emoji_id("\u{1f44d}").as_deref(), Some("like"));
        assert_eq!(team_emoji_id("\u{1f44b}").as_deref(), Some("hi"));
        assert_eq!(team_emoji_id("\u{1f680}").as_deref(), Some("launch"));
    }

    #[test]
    fn emoji_choices_keep_only_teams_icons_without_duplicates() {
        let choices = emoji_choices("");
        assert!(!choices.is_empty());
        assert!(choices.iter().any(|glyph| *glyph == "🚀"));
        let unique: std::collections::HashSet<_> = choices.iter().copied().collect();
        assert_eq!(unique.len(), choices.len());
    }

    #[test]
    fn emoji_search_finds_icons_by_name_and_the_grid_has_eight_columns() {
        let choices = emoji_choices("rocket");
        assert!(choices.iter().any(|glyph| *glyph == "🚀"));
        let rows = emoji_rows(vec!["🚀"; 10]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 8);
        assert_eq!(rows[1].len(), 2);
    }
}

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{WindowExt as _, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::section_icon::section_icon_picture;
use super::widgets::icon;
use crate::app_state::{AppEvent, AppState};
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
const CHOICE_SIZE: f32 = 20.;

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

/// What the picker shows: the Teams emoji, or the org emoji on their own tab. A search finds both,
/// in the order of the reaction picker.
fn icon_choices(query: &str, custom: &[String], custom_tab: bool) -> Vec<String> {
    let query = query.trim().trim_matches(':');
    if query.is_empty() {
        return if custom_tab {
            custom.to_vec()
        } else {
            teams_choices(emoji::glyphs())
        };
    }
    let found = emoji::suggestions(query, &[], custom, usize::MAX, EMOJI_COLUMNS);
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter_map(|found| match found {
            emoji::Suggestion::BuiltIn(found) => chatsvc::emotion_key(found.glyph)
                .is_some()
                .then(|| found.glyph.to_owned()),
            emoji::Suggestion::Custom { key, .. } => Some(key),
        })
        .filter(|choice| seen.insert(choice.clone()))
        .collect()
}

fn teams_choices(glyphs: impl Iterator<Item = &'static str>) -> Vec<String> {
    let mut seen = HashSet::new();
    glyphs
        .filter(|glyph| chatsvc::emotion_key(glyph).is_some())
        .filter(|glyph| seen.insert(*glyph))
        .map(str::to_owned)
        .collect()
}

/// The id Teams stores for a picked icon. An org emoji is stored under its own key.
fn team_emoji_id(glyph: &str) -> Option<String> {
    if chatsvc::custom_emoji(glyph).is_some() {
        return Some(glyph.to_owned());
    }
    chatsvc::emotion_key(glyph)
        .map(str::to_owned)
        .or_else(|| emoticons::resolve(None, glyph).map(|resolved| resolved.emoticon.id.to_owned()))
}

fn emoji_rows(choices: Vec<String>) -> Vec<Vec<String>> {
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
    rows: Vec<Vec<String>>,
    custom_tab: bool,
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
            cx.subscribe(&state, |form, _, event: &AppEvent, cx| match event {
                AppEvent::CustomEmoji => form.refresh_rows(cx),
                AppEvent::Images(_) => cx.notify(),
                AppEvent::EngineReady => form.request_icon(cx),
                _ => {}
            }),
        ];
        let emoji = target.emoji();
        SectionNameForm {
            state,
            target,
            name,
            emoji,
            picker_open: false,
            query,
            rows: emoji_rows(icon_choices("", &[], false)),
            custom_tab: false,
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
                self.refresh_rows(cx);
                self.reset_scroll();
            }
            _ => {}
        }
    }

    fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        let custom = &self.state.read(cx).offered_custom_emoji();
        self.custom_tab &= !custom.is_empty();
        let choices = icon_choices(&self.query.read(cx).value(), custom, self.custom_tab);
        self.rows = emoji_rows(choices);
        cx.notify();
    }

    fn show_tab(&mut self, custom: bool, cx: &mut Context<Self>) {
        self.custom_tab = custom;
        self.refresh_rows(cx);
        self.reset_scroll();
    }

    /// The picture of the chosen org emoji, when it is not in yet.
    fn request_icon(&self, cx: &mut Context<Self>) {
        if let Some(emoji) = &self.emoji {
            self.state.update(cx, |state, cx| {
                state.request_custom_emoji_images(std::slice::from_ref(emoji), cx)
            });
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
        self.state.update(cx, AppState::load_custom_emoji);
        self.refresh_rows(cx);
        self.reset_scroll();
        self.query.update(cx, |input, cx| input.focus(window, cx));
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = false;
        self.custom_tab = false;
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.refresh_rows(cx);
        self.reset_scroll();
        self.name.update(cx, |input, cx| input.focus(window, cx));
    }

    fn choose_emoji(&mut self, glyph: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = team_emoji_id(glyph) else {
            return;
        };
        self.emoji = Some(id);
        self.request_icon(cx);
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

    fn icon_button(&self, form: Entity<Self>, cx: &App) -> impl IntoElement {
        let has_emoji = self.emoji.as_deref().is_some_and(|id| !id.is_empty());
        let picture = section_icon_picture(
            self.emoji.as_deref(),
            ICON_SIZE,
            &self.state.read(cx).directory,
        );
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
            .child(picture.unwrap_or_else(|| {
                icon(
                    IconName::FaceSlightlySmiling,
                    ICON_SIZE,
                    theme::text_muted(),
                )
                .into_any_element()
            }))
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

    /// A Teams emoji, or the picture of an org emoji with its name as the tooltip.
    fn icon_choice(&self, cell: Stateful<Div>, glyph: &str, cx: &App) -> Stateful<Div> {
        let Some(emoji) = chatsvc::custom_emoji(glyph) else {
            return cell.child(emoticons::picture(glyph, CHOICE_SIZE));
        };
        let label = format!(":{}:", emoji.name);
        let directory = &self.state.read(cx).directory;
        cell.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(
                section_icon_picture(Some(glyph), CHOICE_SIZE, directory).unwrap_or_else(|| {
                    div()
                        .w_full()
                        .truncate()
                        .text_size(theme::text_caption())
                        .child(emoji.name.to_owned())
                        .into_any_element()
                }),
            )
    }

    /// "All emojis" and "Custom", as in the reaction picker. `None` without org emoji or in a search.
    fn tabs(&self, cx: &mut Context<Self>) -> Option<Div> {
        let shown = self
            .query
            .read(cx)
            .value()
            .trim()
            .trim_matches(':')
            .is_empty()
            && self.state.read(cx).has_offered_custom_emoji();
        let tab = |custom: bool, cx: &mut Context<Self>| {
            div()
                .id(("section-emoji-tab", usize::from(custom)))
                .debug_selector(move || format!("section-emoji-tab-{custom}"))
                .cursor_pointer()
                .when(self.custom_tab == custom, |tab| {
                    tab.text_color(theme::accent_text())
                })
                .hover(|tab| tab.text_color(theme::text()))
                .child(tr(if custom {
                    "fun_picker.custom"
                } else {
                    "fun_picker.all_emojis"
                }))
                .on_click(cx.listener(move |form, _, _, cx| form.show_tab(custom, cx)))
        };
        shown.then(|| {
            h_flex()
                .gap(px(12.))
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(tab(false, cx))
                .child(tab(true, cx))
        })
    }

    fn picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs(cx);
        let empty = self.rows.is_empty();
        let grid = uniform_list(
            "section-emoji-grid",
            self.rows.len(),
            cx.processor(
                |this, range: std::ops::Range<usize>, _: &mut Window, cx| -> Vec<Div> {
                    let org_emoji: Vec<String> = this.rows[range.clone()]
                        .iter()
                        .flatten()
                        .filter(|key| chatsvc::custom_emoji(key).is_some())
                        .cloned()
                        .collect();
                    if !org_emoji.is_empty() {
                        let app = this.state.clone();
                        cx.defer(move |cx| {
                            app.update(cx, |state, cx| {
                                state.request_custom_emoji_images(&org_emoji, cx)
                            })
                        });
                    }
                    range
                        .map(|row_index| {
                            let cells = this.rows[row_index]
                                .iter()
                                .enumerate()
                                .map(|(column, glyph)| {
                                    let picked = glyph.clone();
                                    let index = row_index * EMOJI_COLUMNS + column;
                                    div()
                                        .id(("section-emoji-cell", index))
                                        .size(px(EMOJI_CELL))
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.))
                                        .text_size(px(CHOICE_SIZE))
                                        .font_family(theme::EMOJI_FONT_FAMILY)
                                        .cursor_pointer()
                                        .hover(|cell| cell.bg(theme::popup_hover()))
                                        .map(|cell| this.icon_choice(cell, glyph, cx))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.choose_emoji(&picked, window, cx)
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
                if let Some(glyph) = form.rows.first().and_then(|row| row.first()).cloned() {
                    form.choose_emoji(&glyph, window, cx);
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
            .children(tabs)
            .when(empty, |panel| {
                panel.child(
                    div()
                        .py(px(18.))
                        .flex()
                        .justify_center()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(tr(if self.state.read(cx).custom_emoji_loading() {
                            "new_chat.searching"
                        } else {
                            "fun_picker.no_emoji_found"
                        })),
                )
            })
            .when(!empty, |panel| panel.child(grid))
    }
}

impl Render for SectionNameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = cx.entity();
        let icon_button = self.icon_button(form, cx);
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
    form.update(cx, |form, cx| form.request_icon(cx));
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
            // The field's Enter submits, and what is missing keeps the dialog open.
            .on_ok(|_, _, _| false)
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
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::super::section_icon::ORG_EMOJI_TAG;
    use super::{
        SectionNameForm, SectionNameTarget, clean_section_name, emoji_rows, icon_choices,
        team_emoji_id,
    };
    use crate::app_state::{AppEvent, AppState, Mode};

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
        let org_emoji = "team-party;0-demo-abc";
        assert_eq!(team_emoji_id(org_emoji).as_deref(), Some(org_emoji));
    }

    #[test]
    fn org_emoji_have_their_own_tab_and_do_not_hide_teams_emoji_in_a_search() {
        let custom =
            ["kickstarter;0-demo-1", "party;0-demo-star", "star;0-demo-2"].map(str::to_owned);
        assert_eq!(icon_choices("", &custom, true), custom);
        let all = icon_choices("", &custom, false);
        assert!(all.iter().all(|choice| !custom.contains(choice)));
        for tab in [false, true] {
            let found = icon_choices(":star:", &custom, tab);
            assert_eq!(found[0], custom[2], "the exact name");
            assert!(chatsvc::custom_emoji(&found[1]).is_none());
            assert!(found.contains(&custom[0]));
            assert!(!found.contains(&custom[1]), "the object id is no name");
        }
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_is_stored_under_its_key_and_shows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| {
            let mut state = AppState::new(store.clone(), Mode::default());
            // Online: offline offers only the org emoji whose picture is saved.
            state.engine = Some(crate::app_state::test_engine(store));
            state
        });
        let target = SectionNameTarget::Rename {
            folder_id: "folder".into(),
            name: "Work".into(),
            emoji: None,
        };
        let state = app.clone();
        let (form, cx) =
            cx.add_window_view(|window, cx| SectionNameForm::new(state, target, window, cx));
        let key = "party;0-demo-abc";
        cx.update(|window, cx| form.update(cx, |form, cx| form.open_picker(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("section-emoji-tab-true").is_none());

        // The organization's emoji arrive while the picker is open.
        cx.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.custom_emoji = vec![key.to_owned()];
                cx.emit(AppEvent::CustomEmoji);
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("section-emoji-tab-true").is_some());
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.show_tab(true, cx);
                assert_eq!(form.rows, [[key]]);
                form.choose_emoji(key, window, cx);
                assert_eq!(form.emoji.as_deref(), Some(key));
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds(ORG_EMOJI_TAG).is_none(), "not loaded yet");

        let picture = tempfile::NamedTempFile::new().unwrap();
        let url = chatsvc::custom_emoji(key).unwrap().image_url();
        cx.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.directory.set_image(&url, picture.path());
                cx.emit(AppEvent::Images(vec![url]));
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds(ORG_EMOJI_TAG).is_some());
    }

    #[test]
    fn emoji_choices_keep_only_teams_icons_without_duplicates() {
        let choices = icon_choices("", &[], false);
        assert!(!choices.is_empty());
        assert!(choices.iter().any(|glyph| *glyph == "🚀"));
        let unique: std::collections::HashSet<_> = choices.iter().collect();
        assert_eq!(unique.len(), choices.len());
    }

    #[test]
    fn emoji_search_finds_icons_by_name_and_the_grid_has_eight_columns() {
        let choices = icon_choices("rocket", &[], false);
        assert!(choices.iter().any(|glyph| *glyph == "🚀"));
        let rows = emoji_rows(vec!["🚀".to_owned(); 10]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 8);
        assert_eq!(rows[1].len(), 2);
    }
}

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::input::InlineToken;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{CODE_HEADER_MARK, CODE_LANGUAGES, LineKind, PLAIN_LANGUAGE, map_offset};

use super::Composer;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::draft_style::CODE_INDENT;
use crate::views::widgets::symbol;

const TOKEN_PREFIX: &str = "code-header-";
pub(super) const CODE_LANGUAGE_TAG: &str = "composer/code-language";
pub(super) const CODE_LANGUAGE_ROW_TAG: &str = "composer/code-language-row-";
pub(super) const CODE_OPTIONS_TAG: &str = "composer/code-options";
pub(super) const CODE_AUTO_DETECT_TAG: &str = "composer/code-auto-detect";
const AUTO_DETECT_META_KEY: &str = "composer.code_block_auto_detect_language";
const HEADER_HEIGHT: f32 = 36.;
/// Room between the rule and the first code line.
const CODE_TOP_GAP: f32 = 6.;
const MENU_WIDTH: f32 = 180.;
const MENU_HEIGHT: f32 = 280.;

pub(super) fn is_code_header_token(token: &InlineToken) -> bool {
    token.id().starts_with(TOKEN_PREFIX)
}

/// Teams names the languages in English; only "Plain Text" is a word rather than a name.
fn language_name(language: &teams_core::CodeLanguage) -> String {
    if language.id == PLAIN_LANGUAGE {
        tr("composer.code_plain_text")
    } else {
        language.name.to_owned()
    }
}

impl Composer {
    /// Every code block's first line gets its header token in place of the header mark.
    pub(super) fn sync_code_headers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().as_ref() != self.draft.text() {
            return;
        }
        self.insert_missing_code_headers(window, cx);
        self.code_headers_loaded = false;
        self.detect_code_languages(window, cx);
    }

    pub(super) fn insert_missing_code_headers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tokens: Vec<_> = self
            .input
            .read(cx)
            .tokens()
            .iter()
            .filter(|span| is_code_header_token(span.token()))
            .map(|span| span.range())
            .collect();
        let marks: Vec<_> = self
            .draft
            .text()
            .match_indices(CODE_HEADER_MARK)
            .map(|(at, mark)| at..at + mark.len())
            .filter(|mark| !tokens.contains(mark))
            .collect();
        for mark in marks {
            let language = match self.draft.lines().get(self.draft.line_at(mark.start)) {
                Some(LineKind::Code(language)) => language.clone(),
                _ => None,
            };
            // In a loaded draft the detection itself set a language that it finds again, and
            // somebody chose any other one, Plain Text too.
            let chosen = if self.code_headers_loaded {
                let code = self.draft.code_block_text(mark.start).unwrap_or_default();
                let detected = teams_core::detect_code_language(&code);
                detected.map(|found| found.id) != language.as_deref()
            } else {
                language.is_some()
            };
            self.table_counter += 1;
            let token_id = format!("{TOKEN_PREFIX}{}", self.table_counter);
            let token = InlineToken::new(token_id.clone(), CODE_HEADER_MARK.to_string()).header();
            let replaced = self.input.update(cx, |state, cx| {
                let selection = state.selected_range();
                if state
                    .replace_range_with_token(mark, token, window, cx)
                    .is_ok()
                {
                    state.set_selected_range(selection, cx);
                    true
                } else {
                    false
                }
            });
            if replaced && chosen {
                self.manual_code_headers.insert(token_id);
            }
        }
    }

    pub(super) fn auto_detect_code_language(&self, cx: &App) -> bool {
        self.app
            .read(cx)
            .store
            .meta(AUTO_DETECT_META_KEY)
            .ok()
            .flatten()
            .as_deref()
            != Some("0")
    }

    fn detect_code_languages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.auto_detect_code_language(cx) {
            return;
        }
        let live_headers: Vec<(usize, String)> = self
            .input
            .read(cx)
            .tokens()
            .iter()
            .filter(|span| is_code_header_token(span.token()))
            .map(|span| (span.range().start, span.token().id().to_string()))
            .collect();
        self.manual_code_headers
            .retain(|id| live_headers.iter().any(|(_, live)| live == id));

        let ranges = (!live_headers.is_empty()).then(|| self.draft.line_ranges());
        let mut detected_any = false;
        for (at, token_id) in live_headers {
            if self.manual_code_headers.contains(&token_id) {
                continue;
            }
            let Some(block) = self.draft.code_block_at(at) else {
                continue;
            };
            let current = match self.draft.lines().get(block.start) {
                Some(LineKind::Code(lang)) => lang.clone(),
                _ => continue,
            };
            let Some(ranges) = ranges.as_ref() else {
                continue;
            };
            let start = ranges[block.start].start;
            let max_end = ranges[block.end - 1].end;
            let mut end = max_end.min(start + 4100);
            while end < max_end && !self.draft.text().is_char_boundary(end) {
                end += 1;
            }
            let code = &self.draft.text()[start..end];
            let detected = teams_core::detect_code_language(code).map(|lang| lang.id.to_owned());
            if detected != current {
                self.draft.set_code_language(at, detected);
                let edits = self.draft.take_edits();
                if !edits.is_empty() {
                    let selection = self.input.read(cx).selected_range();
                    let selection =
                        map_offset(&edits, selection.start)..map_offset(&edits, selection.end);
                    self.apply_to_input(edits, selection, window, cx);
                    self.refresh_style(cx);
                    self.schedule_draft_save(cx);
                    cx.notify();
                    return;
                }
                detected_any = true;
            }
        }
        if detected_any {
            self.refresh_style(cx);
            self.schedule_draft_save(cx);
            cx.notify();
        }
    }

    /// Teams' code block header: the language, which opens its picker, over a rule.
    pub(super) fn render_code_header(
        &self,
        composer: WeakEntity<Composer>,
        at: usize,
        width: Pixels,
    ) -> AnyElement {
        let line = self.draft.line_at(at);
        let language = match self.draft.lines().get(line) {
            Some(LineKind::Code(language)) => language.clone(),
            _ => None,
        };
        let chosen = language.unwrap_or_else(|| PLAIN_LANGUAGE.to_owned());
        let name = teams_core::code_language(&chosen)
            .map_or(chosen.clone(), |language| language_name(language));
        let toggle = composer.clone();
        let button = h_flex()
            .id(ElementId::Name(format!("code-language-{at}").into()))
            .button_named(name.clone())
            .aria_expands_on_click(self.code_language_menu == Some(line))
            .debug_selector(|| CODE_LANGUAGE_TAG.into())
            .h(px(24.))
            .px(px(6.))
            .gap(px(4.))
            .items_center()
            .rounded(px(4.))
            .text_size(theme::text_label())
            .text_color(theme::text())
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                toggle
                    .update(cx, |this, cx| {
                        let open = [this.code_language_menu, this.menus_at_press.code_language]
                            .contains(&Some(line));
                        this.code_language_menu = (!open).then_some(line);
                        cx.notify();
                    })
                    .ok();
            })
            .child(symbol("code", 14., theme::text_muted()))
            .child(name)
            .child(symbol("keyboard_arrow_down", 14., theme::text_muted()));
        let options_toggle = composer.clone();
        let options_button = h_flex()
            .id(ElementId::Name(format!("code-options-{at}").into()))
            .button_named(tr("composer.format.more"))
            .aria_expands_on_click(self.code_options_menu == Some(line))
            .debug_selector(|| CODE_OPTIONS_TAG.into())
            .size(px(24.))
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |event, _, cx| {
                let at = event.position();
                options_toggle
                    .update(cx, |this, cx| {
                        let open = [this.code_options_menu, this.menus_at_press.code_options]
                            .contains(&Some(line));
                        this.code_options_menu = (!open).then_some(line);
                        this.code_options_at = at;
                        if this.code_options_menu.is_some() {
                            this.code_language_menu = None;
                        }
                        cx.notify();
                    })
                    .ok();
            })
            .child(symbol("more_horiz", 16., theme::text_muted()));
        v_flex()
            .w(width)
            .pb(px(CODE_TOP_GAP))
            .child(
                h_flex()
                    .h(px(HEADER_HEIGHT))
                    .px(px(6.))
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme::code_frame())
                    .child(button)
                    .child(options_button),
            )
            .into_any_element()
    }

    pub(super) fn render_code_options_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let line = self.code_options_menu?;
        let LineKind::Code(_) = self.draft.lines().get(line)? else {
            return None;
        };
        let enabled = self.auto_detect_code_language(cx);
        Some(
            deferred(
                anchored()
                    .position(self.code_options_at)
                    .anchor(Anchor::BottomRight)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("code-options-menu")
                            .mb(px(12.))
                            .min_w(px(MENU_WIDTH))
                            .p(px(4.))
                            .rounded(px(10.))
                            .flyout_surface()
                            .occlude()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.code_options_menu = None;
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .id("code-auto-detect-language")
                                    .role(Role::MenuItemCheckBox)
                                    .aria_label(tr("composer.code_auto_detect_language"))
                                    .aria_toggled(enabled.into())
                                    .debug_selector(|| CODE_AUTO_DETECT_TAG.into())
                                    .gap(px(8.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .items_center()
                                    .justify_between()
                                    .text_size(theme::text_label())
                                    .text_color(theme::text())
                                    .cursor_pointer()
                                    .hover(|row| row.bg(theme::popup_hover()))
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let next = !this.auto_detect_code_language(cx);
                                        let _ = this.app.read(cx).store.set_meta(
                                            AUTO_DETECT_META_KEY,
                                            if next { "1" } else { "0" },
                                        );
                                        this.code_options_menu = None;
                                        if next {
                                            this.detect_code_languages(window, cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(tr("composer.code_auto_detect_language"))
                                    .when(enabled, |row| {
                                        row.child(symbol("check", 14., theme::text()))
                                    }),
                            ),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The open picker, drawn over the composer: inside the input it could not be clicked
    /// where it reaches past the input's bounds.
    pub(super) fn render_code_language_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let line = self.code_language_menu?;
        let at = self.draft.line_ranges().get(line)?.start;
        let LineKind::Code(language) = self.draft.lines().get(line)? else {
            return None;
        };
        let chosen = language
            .as_deref()
            .and_then(teams_core::code_language)
            .map_or(PLAIN_LANGUAGE, |language| language.id);
        let header = self.input.read(cx).range_to_bounds(&(at..at))?;
        let rows = CODE_LANGUAGES.iter().map(|language| {
            let (id, name) = (language.id, language_name(language));
            div()
                .id(ElementId::Name(format!("code-language-{id}").into()))
                .role(Role::MenuItemRadio)
                .aria_label(name.clone())
                .aria_toggled((id == chosen).into())
                .debug_selector(move || format!("{CODE_LANGUAGE_ROW_TAG}{id}"))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .text_size(theme::text_label())
                .text_color(theme::text())
                .cursor_pointer()
                .when(id == chosen, |row| row.bg(theme::popup_hover()))
                .hover(|row| row.bg(theme::popup_hover()))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_press(cx.listener(move |this, _, window, cx| {
                    this.choose_code_language(at, id, window, cx)
                }))
                .child(name)
        });
        // Lined up with the block's edge, left of the line indent where `at` sits.
        let left = header.left() - px(CODE_INDENT);
        Some(
            deferred(
                // Above the header, as in Teams: the composer sits at the window's bottom.
                anchored()
                    .position(point(left, header.top()))
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("code-language-menu")
                            .mb(px(4.))
                            .w(px(MENU_WIDTH))
                            .max_h(px(MENU_HEIGHT))
                            .overflow_y_scroll()
                            .p(px(4.))
                            .rounded(px(10.))
                            .flyout_surface()
                            .occlude()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.code_language_menu = None;
                                cx.notify();
                            }))
                            .children(rows),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    pub(super) fn choose_code_language(
        &mut self,
        at: usize,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_missing_code_headers(window, cx);
        let language = (id != PLAIN_LANGUAGE).then(|| id.to_owned());
        self.draft.set_code_language(at, language);
        if let Some(token_id) = self.code_header_token_at(at, cx) {
            self.manual_code_headers.insert(token_id);
        }
        self.code_language_menu = None;
        self.commit(None, window, cx);
        cx.notify();
    }

    pub(super) fn code_header_token_at(&self, at: usize, cx: &App) -> Option<String> {
        let block = self.draft.code_block_at(at)?;
        let start = self.draft.line_ranges().get(block.start)?.start;
        self.input
            .read(cx)
            .tokens()
            .iter()
            .find(|span| is_code_header_token(span.token()) && span.range().start == start)
            .map(|span| span.token().id().to_string())
    }
}

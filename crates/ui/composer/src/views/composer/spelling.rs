use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{
    Copy, Cut, Paste, SelectAll, TextDecoration, TextDecorationCollection, TextareaMode,
};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::*;
use serde::Deserialize;
use teams_core::{LineKind, MarkKind};

use super::Composer;
use crate::app_state::AppEvent;
use crate::i18n::tr;
use crate::spellcheck::Speller;
use crate::theme;

const CHECK_DELAY: Duration = Duration::from_millis(250);
const SUGGESTED_WORDS: usize = 5;
const SUGGESTION_BATCHES: usize = 4;

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = composer, no_json)]
pub struct ReplaceMisspelled {
    pub range: Range<usize>,
    pub word: String,
    pub replacement: String,
}

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = composer, no_json)]
pub struct AddToDictionary {
    pub word: String,
}

pub(super) struct Spelling {
    decorations: TextDecorationCollection<TextareaMode>,
    misspelled: Vec<(Range<usize>, String)>,
    suggestions: HashMap<String, Vec<String>>,
    speller: Option<Arc<Speller>>,
    checked: (String, usize),
    cursor: usize,
    selection: Range<usize>,
    copyable: bool,
    editable: bool,
    /// Kept here because the menu is built while the input is being updated.
    link_has_mention: bool,
    task: Option<Task<()>>,
    _events: Subscription,
}

impl Spelling {
    pub fn new(
        decorations: TextDecorationCollection<TextareaMode>,
        app: &Entity<crate::app_state::AppState>,
        cx: &mut Context<Composer>,
    ) -> Self {
        let events = cx.subscribe(app, |this, _, event: &AppEvent, cx| {
            if matches!(event, AppEvent::Spellcheck) {
                this.schedule_spellcheck(false, cx);
            }
        });
        Spelling {
            decorations,
            misspelled: Vec::new(),
            suggestions: HashMap::new(),
            speller: None,
            checked: (String::new(), 0),
            cursor: 0,
            selection: 0..0,
            copyable: false,
            editable: true,
            link_has_mention: false,
            task: None,
            _events: events,
        }
    }
}

fn overlaps(range: &Range<usize>, others: &[Range<usize>]) -> bool {
    others
        .iter()
        .any(|other| range.start < other.end && other.start < range.end)
}

fn misspelled_style() -> HighlightStyle {
    HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(theme::red()),
            wavy: true,
        }),
        ..Default::default()
    }
}

impl Composer {
    pub(super) fn track_spelling_input(&mut self, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let capabilities = state.context_menu_capabilities();
        let cursor = state.cursor();
        self.spelling.selection = state.selected_range();
        self.spelling.copyable = capabilities.is_copyable();
        self.spelling.editable = capabilities.is_editable();
        self.spelling.link_has_mention = self
            .draft
            .link_around(&self.spelling.selection)
            .is_some_and(|(range, _)| self.mention_touches(&range, cx));
        if cursor != self.spelling.cursor {
            self.spelling.cursor = cursor;
            let (text, at) = &self.spelling.checked;
            if cursor != *at && text == self.input.read(cx).value().as_str() {
                self.schedule_spellcheck(false, cx);
            }
        }
    }

    fn unchecked_ranges(&self, cx: &App) -> Vec<Range<usize>> {
        let mut ranges: Vec<Range<usize>> = self
            .draft
            .marks()
            .iter()
            .filter(|mark| matches!(mark.kind, MarkKind::Code | MarkKind::Link(_)))
            .map(|mark| mark.range.clone())
            .collect();
        ranges.extend(
            self.draft
                .line_ranges()
                .into_iter()
                .zip(self.draft.lines())
                .filter(|(_, kind)| matches!(kind, LineKind::Code(_)))
                .map(|(range, _)| range),
        );
        ranges.extend(self.input.read(cx).tokens().iter().map(|span| span.range()));
        ranges
    }

    fn clear_spelling(&mut self, cx: &mut Context<Self>) {
        self.spelling.task = None;
        if !self.spelling.misspelled.is_empty() {
            self.spelling.misspelled.clear();
            self.spelling.decorations.set(Vec::new(), cx);
        }
    }

    pub(super) fn schedule_spellcheck(&mut self, typing: bool, cx: &mut Context<Self>) {
        let (enabled, speller, own_words) = {
            let spellcheck = &self.app.read(cx).spellcheck;
            (
                spellcheck.enabled,
                spellcheck.speller.clone(),
                spellcheck.own_words.clone(),
            )
        };
        if !enabled {
            self.clear_spelling(cx);
            return;
        }
        let Some(speller) = speller else {
            self.app.update(cx, |state, cx| state.ensure_speller(cx));
            return;
        };
        if !self
            .spelling
            .speller
            .as_ref()
            .is_some_and(|known| Arc::ptr_eq(known, &speller))
        {
            self.spelling.suggestions.clear();
            self.spelling.speller = Some(speller.clone());
        }
        let state = self.input.read(cx);
        let text = state.value().to_string();
        let cursor = state.cursor();
        self.spelling.checked = (text.clone(), cursor);
        let unchecked = self.unchecked_ranges(cx);
        self.spelling.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let checked_text = text.clone();
            let checking = speller.clone();
            let misspelled = cx
                .background_spawn(async move {
                    checking
                        .misspelled(&text, &own_words)
                        .into_iter()
                        .filter(|range| {
                            !(typing && range.end == cursor) && !overlaps(range, &unchecked)
                        })
                        .map(|range| (range.clone(), text[range].to_owned()))
                        .collect::<Vec<(Range<usize>, String)>>()
                })
                .await;
            let applied = this.update(cx, |this, cx| {
                if this.input.read(cx).value().as_str() != checked_text {
                    return false;
                }
                this.spelling
                    .suggestions
                    .retain(|word, _| misspelled.iter().any(|(_, known)| known == word));
                let decorations = misspelled
                    .iter()
                    .map(|(range, _)| TextDecoration::new(range.clone(), misspelled_style()))
                    .collect();
                this.spelling.decorations.set(decorations, cx);
                this.spelling.misspelled = misspelled;
                true
            });
            if !matches!(applied, Ok(true)) {
                return;
            }
            for _ in 0..SUGGESTION_BATCHES {
                let Ok(batch) = this.update(cx, |this, _| this.words_without_suggestions()) else {
                    return;
                };
                if batch.is_empty() {
                    return;
                }
                let suggesting = speller.clone();
                let found = cx
                    .background_spawn(async move {
                        batch
                            .into_iter()
                            .map(|word| {
                                let suggestions = suggesting.suggestions(&word);
                                (word, suggestions)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let stored = this.update(cx, |this, cx| {
                    if this.input.read(cx).value().as_str() != checked_text {
                        return false;
                    }
                    this.spelling.suggestions.extend(found);
                    true
                });
                if !matches!(stored, Ok(true)) {
                    return;
                }
            }
        }));
    }

    fn words_without_suggestions(&self) -> Vec<String> {
        let cursor = self.spelling.cursor;
        let mut nearest: Vec<&(Range<usize>, String)> = self
            .spelling
            .misspelled
            .iter()
            .filter(|(_, word)| !self.spelling.suggestions.contains_key(word))
            .collect();
        nearest.sort_by_key(|(range, _)| range.start.abs_diff(cursor));
        let mut batch: Vec<String> = Vec::new();
        for (_, word) in nearest {
            if batch.len() == SUGGESTED_WORDS {
                break;
            }
            if !batch.contains(word) {
                batch.push(word.clone());
            }
        }
        batch
    }

    fn misspelled_at(&self, selection: &Range<usize>) -> Option<(Range<usize>, String)> {
        let text = &self.previous_value;
        self.spelling
            .misspelled
            .iter()
            .find(|(range, word)| {
                range.start <= selection.start
                    && selection.end <= range.end
                    && text.get(range.clone()) == Some(word.as_str())
            })
            .cloned()
    }

    pub(super) fn spelling_menu(&self, menu: NativeMenu) -> NativeMenu {
        let mut menu = menu;
        let spelling = &self.spelling;
        let target = if spelling.selection.is_empty() {
            spelling.cursor..spelling.cursor
        } else {
            spelling.selection.clone()
        };
        if let Some((range, word)) = self.misspelled_at(&target).filter(|_| spelling.editable) {
            let suggestions = spelling.suggestions.get(&word).cloned();
            if suggestions.is_none() {
                menu = menu.menu_with_disabled(
                    tr("composer.spelling.finding_suggestions"),
                    true,
                    Box::new(AddToDictionary { word: word.clone() }),
                );
            }
            let suggestions = suggestions.unwrap_or_default();
            if suggestions.is_empty() && spelling.suggestions.contains_key(&word) {
                menu = menu.menu_with_disabled(
                    tr("composer.spelling.no_suggestions"),
                    true,
                    Box::new(AddToDictionary { word: word.clone() }),
                );
            }
            for replacement in suggestions {
                menu = menu.menu(
                    replacement.clone(),
                    Box::new(ReplaceMisspelled {
                        range: range.clone(),
                        word: word.clone(),
                        replacement,
                    }),
                );
            }
            menu = menu
                .separator()
                .menu(
                    tr("composer.spelling.add_to_dictionary"),
                    Box::new(AddToDictionary { word }),
                )
                .separator();
        }
        if spelling.editable {
            menu = self.link_menu(menu, &target, !spelling.link_has_mention);
        }
        menu.menu_with_disabled(
            tr("composer.menu.cut"),
            !(spelling.editable && spelling.copyable),
            Box::new(Cut),
        )
        .menu_with_disabled(tr("composer.menu.copy"), !spelling.copyable, Box::new(Copy))
        .menu_with_disabled(
            tr("composer.menu.paste"),
            !spelling.editable,
            Box::new(Paste),
        )
        .separator()
        .menu(tr("composer.menu.select_all"), Box::new(SelectAll))
    }

    pub(super) fn replace_misspelled(
        &mut self,
        action: &ReplaceMisspelled,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.input.read(cx).value();
        if current.get(action.range.clone()) != Some(action.word.as_str()) {
            return;
        }
        let end = action.range.start + action.replacement.len();
        self.input.update(cx, |state, cx| {
            state.apply_edits(
                &[(action.range.clone(), action.replacement.clone())],
                window,
                cx,
            );
            state.set_selected_range(end..end, cx);
        });
    }

    pub(super) fn add_to_dictionary(&mut self, action: &AddToDictionary, cx: &mut Context<Self>) {
        let word = action.word.clone();
        self.app
            .update(cx, |state, cx| state.add_spellcheck_word(&word, cx));
    }

    #[cfg(target_os = "macos")]
    pub(super) fn apply_macos_typing_aid(
        &mut self,
        typed: Option<char>,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::spellcheck::macos;

        if !typed.is_some_and(macos::is_boundary) {
            return;
        }
        if self.popup_is_open()
            || self.mention_is_pending()
            || self.is_composing(window, cx)
            || self.undone_value.as_deref() == Some(self.draft.text())
            || self.draft.in_code(cursor)
        {
            return;
        }
        let unchecked = self.unchecked_ranges(cx);
        let Some((range, replacement)) =
            run_macos_typing_aid(self.draft.text(), cursor, &unchecked, &self.app, cx)
        else {
            return;
        };
        let before = self.draft.clone();
        let new_cursor = cursor + replacement.len() - range.len();
        self.draft.replace(range, &replacement);
        self.finish_conversion(before, new_cursor, window, cx);
    }
}

#[cfg(target_os = "macos")]
fn run_macos_typing_aid(
    text: &str,
    cursor: usize,
    unchecked: &[Range<usize>],
    app: &Entity<crate::app_state::AppState>,
    cx: &App,
) -> Option<(Range<usize>, String)> {
    use crate::spellcheck::macos;

    let settings = macos::system_settings();
    if !settings.autocorrect
        && !settings.auto_capitalize
        && !settings.double_space_period
        && !settings.text_replacements
    {
        return None;
    }
    let replacements = settings
        .text_replacements
        .then(macos::system_text_replacements);
    let empty_replacements;
    let replacements = match replacements.as_deref() {
        Some(loaded) => loaded,
        None => {
            empty_replacements = macos::TextReplacements::default();
            &empty_replacements
        }
    };
    let spellcheck = &app.read(cx).spellcheck;
    macos::substitute(
        text,
        cursor,
        unchecked,
        &spellcheck.own_words,
        spellcheck.enabled,
        settings,
        replacements,
        |text, word| macos::correction(text, word, spellcheck),
    )
}

#[cfg(target_os = "macos")]
pub(super) fn apply_macos_input_typing_aid(
    input: &Entity<gpui_kit::component::input::InputState>,
    previous: &mut String,
    app: &Entity<crate::app_state::AppState>,
    window: &mut Window,
    cx: &mut Context<Composer>,
) {
    use crate::spellcheck::macos;

    let (value, cursor, composing) = input.update(cx, |state, cx| {
        (
            state.value().to_string(),
            state.cursor(),
            state.marked_text_range(window, cx).is_some(),
        )
    });
    let before = std::mem::replace(previous, value.clone());
    if composing {
        return;
    }
    let typed = crate::emoji::typed_char(&before, &value, cursor);
    if !typed.is_some_and(macos::is_boundary) {
        return;
    }
    let Some((range, replacement)) = run_macos_typing_aid(&value, cursor, &[], app, cx) else {
        return;
    };
    let new_cursor = cursor + replacement.len() - range.len();
    previous.replace_range(range.clone(), &replacement);
    input.update(cx, |state, cx| {
        state.apply_edits(&[(range, replacement)], window, cx);
        state.set_selected_range(new_cursor..new_cursor, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::overlaps;

    #[test]
    fn code_and_links_hide_the_words_they_touch() {
        assert!(overlaps(&(2..6), &[5..9, 20..24]));
        assert!(!overlaps(&(2..5), &[5..9, 20..24]));
        assert!(!overlaps(&(2..6), &[]));
    }
}

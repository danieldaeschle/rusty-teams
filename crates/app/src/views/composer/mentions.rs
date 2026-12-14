use super::*;

use super::MENTION_DEBOUNCE;
use super::MENTION_LIMIT;
use super::MENTION_POPUP_TAG;
use super::MENTION_QUERY_MAX_CHARS;
use super::MENTION_QUERY_MAX_WORDS;
use super::MentionPopup;
use super::POPUP_GAP;
use super::POPUP_PADDING;
use super::POPUP_ROW_HEIGHT;
use super::POPUP_WIDTH;

use super::super::avatar::{person_avatar, square_avatar};
use super::super::widgets::symbol;
use crate::data::Directory;
use crate::i18n::tr;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::title_bar::TITLE_BAR_HEIGHT;
use gpui_kit::component::{h_flex, input::InlineToken, v_flex};
use std::ops::Range;
use store::Store;
use teams_core::{MentionCandidate, MentionTarget};

const MENTION_FIRST_NAME_KEY: &str = "mention_first_name_only";

pub(crate) fn load_mention_first_name(store: &Store) -> bool {
    store.meta(MENTION_FIRST_NAME_KEY).ok().flatten().as_deref() == Some("1")
}

pub(crate) fn save_mention_first_name(store: &Store, first_name_only: bool) {
    if let Err(error) = store.set_meta(
        MENTION_FIRST_NAME_KEY,
        if first_name_only { "1" } else { "0" },
    ) {
        log::warn!("saving {MENTION_FIRST_NAME_KEY} failed: {error}");
    }
}

/// Drops the trailing whitespace-separated word of a person's name ("Jim Conner" -> "Jim").
pub(crate) fn trim_last_name(name: &str) -> Option<&str> {
    let trimmed = name.trim_end();
    let split = trimmed.rfind(char::is_whitespace)?;
    let prefix = trimmed[..split].trim_end();
    (!prefix.is_empty()).then_some(prefix)
}

/// Keeps only the first whitespace-separated word of a person's name.
pub(crate) fn first_name_only(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

pub fn active_mention(
    text: &str,
    cursor: usize,
    tokens: &[Range<usize>],
) -> Option<(Range<usize>, String)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let at = before.rfind('@')?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|previous| !previous.is_whitespace())
    {
        return None;
    }
    let query = &before[at + 1..];
    let rejected = query.contains('\n')
        || query.starts_with(char::is_whitespace)
        || query.ends_with(char::is_whitespace)
        || query.chars().count() > MENTION_QUERY_MAX_CHARS
        || query.split_whitespace().count() > MENTION_QUERY_MAX_WORDS
        || tokens
            .iter()
            .any(|token| token.start < cursor && at < token.end);
    (!rejected).then(|| (at..cursor, query.to_owned()))
}

fn candidate_subtitle(candidate: &MentionCandidate) -> String {
    match candidate {
        MentionCandidate::Person(person) => person
            .job_title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .or_else(|| person.mail.clone())
            .unwrap_or_default(),
        MentionCandidate::Channel { .. } => tr("composer.mention.channel"),
        MentionCandidate::Team { .. } => tr("composer.mention.team"),
        MentionCandidate::Tag { .. } => tr("composer.mention.tag"),
        MentionCandidate::Everyone { .. } => String::new(),
    }
}

fn candidate_avatar(candidate: &MentionCandidate, directory: &Directory) -> AnyElement {
    let name = candidate.display_name();
    match candidate {
        MentionCandidate::Person(person) => {
            person_avatar(directory, Some(&person.user_id), name, 28.)
        }
        MentionCandidate::Everyone { .. } => symbol_avatar("group", 28., 14.),
        MentionCandidate::Tag { .. } => symbol_avatar("tag", 28., 7.),
        other => square_avatar(name, candidate_key(other), 28., 7.).into_any_element(),
    }
}

fn symbol_avatar(symbol_name: &str, size: f32, radius: f32) -> AnyElement {
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius))
        .bg(theme::surface_raised())
        .child(symbol(symbol_name, 16., theme::text()))
        .into_any_element()
}

fn candidate_key(candidate: &MentionCandidate) -> &str {
    match candidate {
        MentionCandidate::Person(person) => &person.user_id,
        MentionCandidate::Channel { channel_id, .. } => channel_id,
        MentionCandidate::Team { team_id, .. } => team_id,
        MentionCandidate::Everyone { chat_id } => chat_id,
        MentionCandidate::Tag { tag_id, .. } => tag_id,
    }
}

impl Composer {
    pub(super) fn update_mention(&mut self, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let tokens: Vec<Range<usize>> = state.tokens().iter().map(|span| span.range()).collect();
        let found = active_mention(&state.value(), state.cursor(), &tokens);
        let Some((range, query)) = found else {
            self.close_mention_popup();
            return;
        };
        let unchanged = self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.query == query && popup.range == range);
        if unchanged {
            return;
        }
        let previous = self.popup.take();
        self.popup = Some(MentionPopup {
            range,
            query: query.clone(),
            candidates: previous.map(|popup| popup.candidates).unwrap_or_default(),
            highlighted: 0,
        });
        self.request_candidates(query, cx);
    }
    pub(super) fn close_mention_popup(&mut self) {
        self.popup = None;
        self.lookup = None;
    }
    pub(super) fn request_candidates(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        if demo {
            let candidates = crate::demo::mention_candidates(&conversation_id, &query);
            self.apply_candidates(&query, candidates, cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MENTION_DEBOUNCE).await;
            let task_query = query.clone();
            let receiver = runtime::spawn(async move {
                engine
                    .mention_candidates(&conversation_id, &task_query, MENTION_LIMIT)
                    .await
            });
            if let Ok(Ok(candidates)) = receiver.await {
                this.update(cx, |this, cx| this.apply_candidates(&query, candidates, cx))
                    .ok();
            }
        }));
    }
    pub(super) fn apply_candidates(
        &mut self,
        query: &str,
        candidates: Vec<MentionCandidate>,
        cx: &mut Context<Self>,
    ) {
        let Some(popup) = self.popup.as_mut().filter(|popup| popup.query == query) else {
            return;
        };
        popup.candidates = candidates;
        popup.highlighted = 0;
        cx.notify();
    }
    pub(super) fn accept_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.lookup = None;
        let Some(candidate) = popup.candidates.get(popup.highlighted) else {
            return;
        };
        self.mention_counter += 1;
        let token_id = format!(
            "mention-{}-{}",
            self.mention_counter,
            candidate_key(candidate)
        );
        let mut mention = candidate.to_mention();
        if matches!(candidate, MentionCandidate::Person(_))
            && load_mention_first_name(&self.app.read(cx).store)
        {
            mention.text = first_name_only(&mention.text).to_owned();
        }
        let label = format!("@{}", mention.text);
        self.mention_inputs.insert(token_id.clone(), mention);
        self.input.update(cx, |state, cx| {
            let token = InlineToken::new(token_id, label);
            if state
                .replace_range_with_token(popup.range, token, window, cx)
                .is_ok()
            {
                state.insert(" ", window, cx);
            }
        });
        self.close_popup();
        cx.notify();
    }

    /// Backspace right after a person's `@First Last` mention trims the last name
    /// while keeping the mention intact, matching Teams.
    pub(super) fn shorten_mention_on_backspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = {
            let state = self.input.read(cx);
            if !state.selected_range().is_empty() {
                return false;
            }
            let cursor = state.cursor();
            state
                .tokens()
                .iter()
                .find(|span| span.range().end == cursor)
                .and_then(|span| {
                    let id = span.token().id().to_string();
                    let mention = self.mention_inputs.get(&id)?;
                    if !matches!(mention.target, MentionTarget::User { .. }) {
                        return None;
                    }
                    let shorter = trim_last_name(&mention.text)?.to_owned();
                    Some((span.range().clone(), id, shorter))
                })
        };
        let Some((range, token_id, shorter)) = target else {
            return false;
        };
        if let Some(mention) = self.mention_inputs.get_mut(&token_id) {
            mention.text = shorter.clone();
        }
        let label = format!("@{shorter}");
        self.input.update(cx, |state, cx| {
            let token = InlineToken::new(token_id, label);
            let _ = state.replace_range_with_token(range, token, window, cx);
        });
        cx.notify();
        true
    }
    pub(super) fn render_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self
            .popup
            .as_ref()
            .filter(|popup| !popup.candidates.is_empty())?;
        let at_sign = popup.range.start..popup.range.start + 1;
        let anchor = self.input.read(cx).range_to_bounds(&at_sign);
        if anchor.is_none() {
            window.request_animation_frame();
        }
        let popup_height = popup.candidates.len() as f32 * POPUP_ROW_HEIGHT + 2. * POPUP_PADDING;
        let directory = &self.app.read(cx).directory;
        let rows = popup
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let name = candidate.display_name().to_owned();
                let avatar = candidate_avatar(candidate, directory);
                let subtitle = candidate_subtitle(candidate);
                h_flex()
                    .id(ElementId::Name(format!("mention-row-{index}").into()))
                    .mx(px(6.))
                    .px(px(6.))
                    .h(px(POPUP_ROW_HEIGHT))
                    .flex_none()
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(index == popup.highlighted, |row| {
                        row.bg(theme::popup_hover())
                    })
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(avatar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.5))
                                    .text_color(theme::text())
                                    .child(name),
                            )
                            .when(!subtitle.is_empty(), |column| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(theme::text_muted())
                                        .child(subtitle),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(popup) = this.popup.as_mut() {
                            popup.highlighted = index;
                        }
                        this.accept_mention(window, cx);
                    }))
            });
        let panel = v_flex()
            .id("mention-popup")
            .debug_selector(|| MENTION_POPUP_TAG.into())
            .w(px(POPUP_WIDTH))
            .py(px(POPUP_PADDING))
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .children(rows);
        let Some(anchor) = anchor else {
            return Some(
                div()
                    .absolute()
                    .bottom(relative(1.))
                    .left_0()
                    .mb(px(POPUP_GAP))
                    .child(panel)
                    .into_any_element(),
            );
        };
        let room_above = f32::from(anchor.top()) - POPUP_GAP - TITLE_BAR_HEIGHT;
        let (position, corner) = if room_above >= popup_height {
            (
                point(anchor.left(), anchor.top() - px(POPUP_GAP)),
                Anchor::BottomLeft,
            )
        } else {
            (
                point(anchor.left(), anchor.bottom() + px(POPUP_GAP)),
                Anchor::TopLeft,
            )
        };
        Some(
            deferred(
                anchored()
                    .position(position)
                    .anchor(corner)
                    .snap_to_window_with_margin(px(POPUP_GAP))
                    .child(panel),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

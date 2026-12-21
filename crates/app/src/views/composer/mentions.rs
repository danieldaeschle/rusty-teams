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
use super::slash::{HEADER_HEIGHT, label};

use super::super::add_people_dialog::open_add_people;
use super::super::avatar::{bot_avatar, person_avatar, square_avatar};
use super::super::widgets::symbol;
use crate::card_state::BotIdentity;
use crate::data::Directory;
use crate::i18n::tr;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::title_bar::TITLE_BAR_HEIGHT;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, input::InlineToken, v_flex};
use std::ops::Range;
use teams_core::{MentionCandidate, OBJECT_MARK};

const GROUP_KIND: &str = "group";
/// The "Add someone" row stays in view below them.
const VISIBLE_CANDIDATES: usize = 6;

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
        .is_some_and(|previous| !previous.is_whitespace() && previous != OBJECT_MARK)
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
        MentionCandidate::Bot { description, .. } => description.clone().unwrap_or_default(),
        MentionCandidate::Everyone { .. } => tr("composer.mention.everyone"),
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
        // An AMS icon needs the account: the stored bot avatar, fetched with it, shows instead.
        MentionCandidate::Bot {
            bot_id, icon_url, ..
        } => match icon_url
            .clone()
            .filter(|url| !chatsvc::is_ams_object_url(url))
        {
            Some(url) => bot_avatar(
                &BotIdentity {
                    name: name.to_owned(),
                    icon_url: Some(url),
                },
                28.,
            ),
            None => person_avatar(directory, Some(&chatsvc::bot_mri(bot_id)), name, 28.),
        },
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

/// A background refresh of the same query keeps the row the user highlighted.
fn kept_highlight(previous: Option<&MentionCandidate>, candidates: &[MentionCandidate]) -> usize {
    previous
        .and_then(|previous| {
            candidates.iter().position(|candidate| {
                std::mem::discriminant(candidate) == std::mem::discriminant(previous)
                    && candidate_key(candidate) == candidate_key(previous)
            })
        })
        .unwrap_or(0)
}

fn candidate_key(candidate: &MentionCandidate) -> &str {
    match candidate {
        MentionCandidate::Person(person) => &person.user_id,
        MentionCandidate::Channel { channel_id, .. } => channel_id,
        MentionCandidate::Team { team_id, .. } => team_id,
        MentionCandidate::Everyone { chat_id } => chat_id,
        MentionCandidate::Tag { tag_id, .. } => tag_id,
        MentionCandidate::Bot { bot_id, .. } => bot_id,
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
        let (mut candidates, add_someone) = self
            .popup
            .take()
            .map(|popup| (popup.candidates, popup.add_someone))
            .unwrap_or_default();
        // Enter before the lookup answers must not pick someone the new text rules out.
        candidates.retain(|candidate| candidate.matches(&query));
        self.popup = Some(MentionPopup {
            range,
            query: query.clone(),
            // Nor everyone, when the text only happens to fit that word.
            highlighted: candidates
                .first()
                .is_some_and(|candidate| !matches!(candidate, MentionCandidate::Everyone { .. }))
                .then_some(0),
            candidates,
            add_someone,
            scroll: ScrollHandle::new(),
        });
        self.request_candidates(query, false, cx);
    }
    pub(super) fn close_mention_popup(&mut self) {
        self.popup = None;
        self.lookup = None;
    }
    pub(super) fn request_candidates(
        &mut self,
        query: String,
        keep_selection: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        if demo {
            let candidates = crate::demo::mention_candidates(&conversation_id, &query);
            self.apply_candidates(&query, candidates, keep_selection, cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        // The picker shows the known agents now; a changed list asks again for the query open then,
        // which may have changed while the lookup ran.
        let refreshed = runtime::spawn({
            let engine = engine.clone();
            let conversation_id = conversation_id.clone();
            async move { engine.refresh_chat_apps(&conversation_id).await }
        });
        {
            let conversation_id = conversation_id.clone();
            cx.spawn(async move |this, cx| {
                if let Ok(true) = refreshed.await {
                    this.update(cx, |this, cx| {
                        if this.conversation_id.as_deref() != Some(&conversation_id) {
                            return;
                        }
                        if let Some(query) = this.popup.as_ref().map(|popup| popup.query.clone()) {
                            this.request_candidates(query, true, cx);
                        }
                    })
                    .ok();
                }
            })
            .detach();
        }
        self.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MENTION_DEBOUNCE).await;
            let task_query = query.clone();
            let receiver = runtime::spawn(async move {
                engine
                    .mention_candidates(&conversation_id, &task_query, MENTION_LIMIT)
                    .await
            });
            if let Ok(Ok(candidates)) = receiver.await {
                this.update(cx, |this, cx| {
                    this.apply_candidates(&query, candidates, keep_selection, cx)
                })
                .ok();
            }
        }));
    }
    pub(super) fn apply_candidates(
        &mut self,
        query: &str,
        candidates: Vec<MentionCandidate>,
        keep_selection: bool,
        cx: &mut Context<Self>,
    ) {
        let add_someone = self.can_add_someone(cx);
        let Some(popup) = self.popup.as_mut().filter(|popup| popup.query == query) else {
            return;
        };
        let bot_avatars: Vec<String> = candidates
            .iter()
            .filter_map(|candidate| match candidate {
                MentionCandidate::Bot {
                    bot_id, icon_url, ..
                } if icon_url.as_deref().is_none_or(chatsvc::is_ams_object_url) => {
                    Some(chatsvc::bot_mri(bot_id))
                }
                _ => None,
            })
            .collect();
        // A late answer must not move the highlight off the row the user picked by key.
        let on_add_row = popup.highlighted == Some(popup.candidates.len());
        popup.highlighted = if on_add_row && add_someone {
            Some(candidates.len())
        } else if candidates.is_empty() {
            None
        } else if keep_selection {
            let previous = popup.highlighted.and_then(|row| popup.candidates.get(row));
            Some(kept_highlight(previous, &candidates))
        } else {
            Some(0)
        };
        popup.candidates = candidates;
        popup.add_someone = add_someone;
        popup.scroll_to_highlighted();
        if !bot_avatars.is_empty() {
            self.app
                .update(cx, |state, cx| state.request_avatars(bot_avatars, cx));
        }
        cx.notify();
    }
    /// Group chats only, for their members, like "Add people" in the member list.
    fn can_add_someone(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        let Some(me) = state.directory.me.as_ref() else {
            return false;
        };
        state.sidebar.chats.iter().any(|chat| {
            Some(&chat.id) == self.conversation_id.as_ref()
                && chat.kind == GROUP_KIND
                && chat
                    .members
                    .iter()
                    .any(|member| member.user_id.as_deref() == Some(me.user_id.as_str()))
        })
    }
    pub(super) fn accept_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.lookup = None;
        let Some(row) = popup.highlighted else {
            return;
        };
        let Some(candidate) = popup.candidates.get(row) else {
            if popup.add_someone
                && let Some(chat_id) = self.conversation_id.clone()
            {
                // An open IME composition would replace its text again after the dialog.
                self.input
                    .update(cx, |state, cx| state.unmark_text(window, cx));
                open_add_people(&self.app, &chat_id, false, window, cx);
            }
            cx.notify();
            return;
        };
        self.mention_counter += 1;
        let token_id = format!(
            "mention-{}-{}",
            self.mention_counter,
            candidate_key(candidate)
        );
        let label = format!("@{}", candidate.display_name());
        self.mention_inputs
            .insert(token_id.clone(), candidate.to_mention());
        self.input.update(cx, |state, cx| {
            let token = InlineToken::new(token_id, label);
            // The input refuses a token while an IME still has the typed name marked.
            state.unmark_text(window, cx);
            let mut range = popup.range;
            // `teams_core` places no mention right after an image, nor after the word before it once the image is dropped.
            if state
                .value()
                .get(..range.start)
                .is_some_and(|before| before.ends_with(OBJECT_MARK))
            {
                state.apply_edits(&[(range.start..range.start, " ".into())], window, cx);
                range = range.start + 1..range.end + 1;
            }
            if state
                .replace_range_with_token(range, token, window, cx)
                .is_ok()
            {
                state.insert(" ", window, cx);
            }
        });
        self.close_popup();
        cx.notify();
    }

    pub(super) fn shorten_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.input.focus_handle(cx).is_focused(window) {
            return false;
        }
        let state = self.input.read(cx);
        let selection = state.selected_range();
        if !selection.is_empty() {
            return false;
        }
        let cursor = selection.start;
        // Accepting a suggestion inserts one space after the token.
        let Some(span) = state.tokens().iter().rev().find(|span| {
            let end = span.range().end;
            end == cursor || (end + 1 == cursor && state.value().as_bytes()[end] == b' ')
        }) else {
            return false;
        };
        let Some(mention) = self.mention_inputs.get(span.token().id().as_ref()) else {
            return false;
        };
        let graph::MentionTarget::User { user_id } = &mention.target else {
            return false;
        };
        let Some((remaining, _)) = mention.text.trim().rsplit_once(char::is_whitespace) else {
            return false;
        };
        let remaining = remaining.trim_end();

        // Undo restores the original token, so keep its full-name metadata intact.
        let shortened = MentionInput::user(user_id, remaining);
        // Keep the separator if there is more text after the caret.
        let mut range = span.range();
        if cursor == state.value().len() {
            range.end = cursor;
        }
        self.mention_counter += 1;
        let id = format!("mention-{}", self.mention_counter);
        let token = InlineToken::new(id.clone(), format!("@{remaining}"));
        let replaced = self.input.update(cx, |state, cx| {
            state
                .replace_range_with_token(range, token, window, cx)
                .is_ok()
        });
        if replaced {
            self.mention_inputs.insert(id, shortened);
        }
        replaced
    }

    pub(super) fn render_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.popup.as_ref().filter(|popup| popup.row_count() > 0)?;
        let at_sign = popup.range.start..popup.range.start + 1;
        let anchor = self.input.read(cx).range_to_bounds(&at_sign);
        if anchor.is_none() {
            window.request_animation_frame();
        }
        let visible_rows = popup.candidates.len().min(VISIBLE_CANDIDATES) as f32;
        let add_row_count = f32::from(u8::from(popup.add_someone));
        let popup_height =
            HEADER_HEIGHT + (visible_rows + add_row_count) * POPUP_ROW_HEIGHT + 2. * POPUP_PADDING;
        let directory = &self.app.read(cx).directory;
        let people = popup.candidates.iter().map(|candidate| {
            (
                candidate_avatar(candidate, directory),
                candidate.display_name().to_owned(),
                candidate_subtitle(candidate),
            )
        });
        let add_someone = popup.add_someone.then(|| {
            (
                symbol_avatar("person_add", 28., 14.),
                tr("composer.mention.add_someone"),
                String::new(),
            )
        });
        let mut rows: Vec<_> = people
            .chain(add_someone)
            .enumerate()
            .map(|(index, (avatar, name, subtitle))| {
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
                    .when(Some(index) == popup.highlighted, |row| {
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
                            popup.highlighted = Some(index);
                        }
                        this.accept_mention(window, cx);
                    }))
            })
            .collect();
        let add_row = popup.add_someone.then(|| rows.pop()).flatten();
        let panel = v_flex()
            .id("mention-popup")
            .debug_selector(|| MENTION_POPUP_TAG.into())
            .w(px(POPUP_WIDTH))
            .py(px(POPUP_PADDING))
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .child(
                div()
                    .px(px(4.))
                    .child(label(tr("composer.mention.suggestions"))),
            )
            .when(!rows.is_empty(), |panel| {
                panel.child(
                    // `overflow_y_scrollbar` wraps the rows in one child, which
                    // `scroll_to_item` cannot tell apart.
                    div()
                        .relative()
                        .child(
                            v_flex()
                                .id("mention-rows")
                                .max_h(px(visible_rows * POPUP_ROW_HEIGHT))
                                .overflow_y_scroll()
                                .track_scroll(&popup.scroll)
                                .children(rows),
                        )
                        .vertical_scrollbar(&popup.scroll),
                )
            })
            .children(add_row);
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

#[cfg(test)]
mod tests {
    use super::{MentionCandidate, kept_highlight};

    fn bot(id: &str) -> MentionCandidate {
        MentionCandidate::Bot {
            bot_id: id.into(),
            app_id: format!("app-{id}"),
            name: id.into(),
            description: None,
            icon_url: None,
        }
    }

    fn everyone() -> MentionCandidate {
        MentionCandidate::Everyone {
            chat_id: "chat".into(),
        }
    }

    #[test]
    fn a_refreshed_list_keeps_the_highlighted_row_where_it_moved() {
        let before = [bot("wiki"), everyone()];
        let after = [bot("helper"), bot("wiki"), everyone()];
        assert_eq!(kept_highlight(before.get(1), &after), 2);
    }

    #[test]
    fn a_highlighted_row_gone_from_the_list_falls_back_to_the_first() {
        let before = [bot("wiki"), bot("helper")];
        let after = [bot("wiki")];
        assert_eq!(kept_highlight(before.get(1), &after), 0);
        assert_eq!(kept_highlight(None, &after), 0);
    }
}

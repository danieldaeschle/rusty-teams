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

use super::super::add_people_dialog::{open_add_people, open_add_person};
use super::super::avatar::{bot_avatar, person_avatar, square_avatar};
use super::super::new_chat::Pick;
use super::super::share_contact_dialog::open_share_contact;
use super::super::suggestions::{SuggestionList, Suggestions as _};
use super::super::widgets::symbol;
use crate::card_state::BotIdentity;
use crate::data::Directory;
use crate::i18n::tr;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::title_bar::TITLE_BAR_HEIGHT;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, input::InlineToken, v_flex};
use std::ops::Range;
use teams_core::{MentionCandidate, OBJECT_MARK};

const GROUP_KIND: &str = "group";
/// The "Add someone" row stays in view below them.
const VISIBLE_CANDIDATES: usize = 6;
/// Japanese and Chinese input methods type the full-width sign.
const AT_SIGNS: [char; 2] = ['@', '＠'];

pub fn active_mention(
    text: &str,
    cursor: usize,
    tokens: &[Range<usize>],
) -> Option<(Range<usize>, String)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let at = before.rfind(AT_SIGNS)?;
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|previous| !previous.is_whitespace() && previous != OBJECT_MARK)
    {
        return None;
    }
    let query = before[at..].trim_start_matches(AT_SIGNS);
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
        MentionCandidate::Person(person) => {
            // Teams shows the address; it tells people with the same name apart.
            let detail = [&person.mail, &person.job_title]
                .into_iter()
                .flatten()
                .find(|text| !text.trim().is_empty())
                .cloned()
                .unwrap_or_default();
            if !candidate.is_not_in_chat() {
                return detail;
            }
            let mark = tr("composer.mention.not_in_chat");
            if detail.is_empty() {
                mark
            } else {
                format!("{mark} · {detail}")
            }
        }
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
                directory,
                Some(&chatsvc::bot_mri(bot_id)),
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

fn is_everyone(candidate: &MentionCandidate) -> bool {
    matches!(candidate, MentionCandidate::Everyone { .. })
}

fn is_bare_at(query: &str) -> bool {
    query.trim().trim_start_matches('@').trim().is_empty()
}

/// An edit offers no Everyone. Nor does a query with a space that found nobody: that is a
/// sentence. The picker then closes, except in a group with its "Add someone" row.
fn drop_unwanted_everyone(candidates: &mut Vec<MentionCandidate>, query: &str, editing: bool) {
    let sentence = query.contains(char::is_whitespace) && candidates.iter().all(is_everyone);
    if editing || sentence {
        candidates.retain(|candidate| !is_everyone(candidate));
    }
}

fn name_starts_with(candidate: &MentionCandidate, query: &str) -> bool {
    let name = candidate.display_name().to_lowercase();
    !is_bare_at(query) && name.starts_with(&query.to_lowercase())
}

/// The row Enter picks. Everyone is the last row, so it comes first only when nobody else is
/// listed, and then its name must be the one being typed. `None` lets Enter send the text.
fn preselected_row(candidates: &[MentionCandidate], query: &str) -> Option<usize> {
    let first = candidates.first()?;
    (!is_everyone(first) || name_starts_with(first, query)).then_some(0)
}

/// A background refresh of the same query keeps the row the user highlighted, but not Everyone
/// once somebody new is listed: the user could not see them when picking it.
fn kept_highlight(
    highlighted: Option<usize>,
    before: &[MentionCandidate],
    after: &[MentionCandidate],
    query: &str,
) -> Option<usize> {
    let Some(previous) = highlighted.and_then(|row| before.get(row)) else {
        return preselected_row(after, query);
    };
    if is_everyone(previous) && after.iter().any(|row| !before.contains(row)) {
        return None;
    }
    after.iter().position(|candidate| {
        std::mem::discriminant(candidate) == std::mem::discriminant(previous)
            && candidate_key(candidate) == candidate_key(previous)
    })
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

/// A late answer moves the rows, and an id by position would then belong to someone else. Two apps
/// can share a bot, so a key that stands twice is counted.
fn row_ids(candidates: &[MentionCandidate], actions: &[MentionAction]) -> Vec<ElementId> {
    let people = candidates.iter().map(|one| candidate_key(one).to_owned());
    let actions = actions.iter().map(|action| format!("{action:?}"));
    let mut seen = HashMap::new();
    let ids = people.chain(actions).map(|key| {
        let earlier = seen.entry(key.clone()).or_insert(0);
        *earlier += 1;
        ElementId::Name(format!("mention-row-{key}-{earlier}").into())
    });
    ids.collect()
}

/// What this app puts beside the plain text on the clipboard.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Copied {
    pub(super) lines: Vec<teams_core::DraftLine>,
    pub(super) mentions: Vec<CopiedMention>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CopiedMention {
    label: String,
    /// How often the same text stands before it in what was copied.
    earlier: usize,
    mention: teams_core::MentionInput,
}

impl Composer {
    pub(super) fn prefetch_mentions(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        // The channel feed takes focus while reading. Only warm the roster
        // when the post or reply editor gains focus, never for a chat.
        if let Some(crate::app_state::Selection::Channel(channel)) = &state.selection
            && self.conversation_id.as_ref() == Some(channel)
        {
            #[cfg(test)]
            {
                self.prefetched_channel = Some(channel.clone());
            }
            let Some(engine) = state.engine.clone() else {
                return;
            };
            let channel = channel.clone();
            drop(runtime::spawn(async move {
                engine.prefetch_channel_mentions(&channel).await;
            }));
        }
    }

    pub(super) fn person_mention_ranges<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = Range<usize>> + 'a {
        self.input
            .read(cx)
            .tokens()
            .iter()
            .filter(|span| span.token().is_displayed_as_text())
            .map(|span| span.range())
    }

    pub(super) fn mention_touches(&self, selection: &Range<usize>, cx: &App) -> bool {
        self.person_mention_ranges(cx)
            .any(|span| span.start < selection.end && selection.start < span.end)
    }

    pub(super) fn mention_format_range(
        &self,
        mut selection: Range<usize>,
        cx: &App,
    ) -> Range<usize> {
        if !selection.is_empty() {
            for span in self.person_mention_ranges(cx) {
                if span.start < selection.end && selection.start < span.end {
                    selection.start = selection.start.min(span.start);
                    selection.end = selection.end.max(span.end);
                }
            }
        }
        selection
    }

    pub(super) fn shorten_mention(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.input.focus_handle(cx).is_focused(window) {
            return false;
        }
        let state = self.input.read(cx);
        let selection = state.selected_range();
        let cursor_offset = selection.start;
        // The picker inserts a separating space after the token.
        let at_end = cursor_offset == state.text().len();
        let trailing_space = backward
            && cursor_offset
                .checked_sub(1)
                .and_then(|at| state.text().get_byte(at))
                == Some(b' ');
        let tokens = state.tokens();
        let mut overlapping = tokens.iter().filter(|span| {
            let range = span.range();
            range.start < selection.end && selection.start < range.end
        });
        let only_token = overlapping.next().is_some() && overlapping.next().is_none();
        let Some(span) = tokens.iter().find(|span| {
            let range = span.range();
            if selection.is_empty() && backward {
                (range.start < cursor_offset && cursor_offset <= range.end)
                    || (trailing_space && cursor_offset == range.end + 1)
            } else if selection.is_empty() {
                range.contains(&cursor_offset)
            } else {
                (range.start <= selection.start && selection.end <= range.end)
                    || (only_token
                        && range.start < selection.end
                        && selection.start < range.end
                        && (range.start < selection.start || selection.end < range.end))
            }
        }) else {
            return false;
        };
        let id = span.token().id();
        let Some(mention) = self.mention_inputs.get(id.as_ref()) else {
            return false;
        };
        if !matches!(mention.target, teams_core::MentionTarget::User { .. }) {
            return false;
        }
        let Some(name) = span.token().text().strip_prefix('@') else {
            return false;
        };
        let mut range = span.range();
        let name_start = range.start + 1;
        let mut rest = name;
        let words: Vec<_> = name
            .split_whitespace()
            .map(|word| {
                rest = rest.trim_start();
                let start = name_start + name.len() - rest.len();
                rest = &rest[word.len()..];
                (start..start + word.len(), word)
            })
            .collect();
        let (first, end) = if selection.is_empty() {
            let index = if backward {
                words
                    .iter()
                    .rposition(|(word, _)| word.start < cursor_offset)
            } else {
                words.iter().position(|(word, _)| word.end > cursor_offset)
            };
            let Some(index) = index else { return false };
            (index, index + 1)
        } else {
            (
                words.partition_point(|(word, _)| word.end <= selection.start),
                words.partition_point(|(word, _)| word.start < selection.end),
            )
        };
        let crosses_start = selection.start < range.start;
        let crosses_end = range.end < selection.end;
        if first == end && !crosses_start && !crosses_end {
            // Keep one separator between adjacent name words.
            self.input.update(cx, |state, cx| {
                state.set_selected_range(selection.start..selection.start, cx);
            });
            return true;
        }
        if selection.is_empty() && at_end && trailing_space && cursor_offset == range.end + 1 {
            range.end = cursor_offset;
        }
        // The space after the name stays, as the one before the removed words goes with them.
        let keeps_space =
            crosses_end && first > 0 && state.text().get_byte(range.end) == Some(b' ');
        let beyond = keeps_space.then(|| range.end + 1..selection.end);
        if !selection.is_empty() {
            range.start = range.start.min(selection.start);
            if !keeps_space {
                range.end = range.end.max(selection.end);
            }
        }
        let before = words[..first].iter().map(|(_, word)| *word);
        let after = words[end..].iter().map(|(_, word)| *word);
        let caret = if first > 0 {
            name_start + before.clone().map(str::len).sum::<usize>() + first - 1
                + usize::from(end < words.len() || keeps_space)
        } else {
            range.start
        };
        let shorter = before.chain(after).collect::<Vec<_>>().join(" ");
        let token = InlineToken::new(id.clone(), format!("@{shorter}")).display_as_text();
        self.input.update(cx, |state, cx| {
            if shorter.is_empty() {
                state.apply_edits(&[(range, String::new())], window, cx);
                return true;
            }
            if let Some(beyond) = beyond.filter(|beyond| !beyond.is_empty()) {
                state.apply_edits(&[(beyond, String::new())], window, cx);
            }
            if state
                .replace_range_with_token(range, token, window, cx)
                .is_err()
            {
                return false;
            }
            state.set_selected_range(caret..caret, cx);
            true
        })
    }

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
        let (mut candidates, add_someone, share_contact) = self
            .popup
            .take()
            .map(|popup| (popup.candidates, popup.add_someone, popup.share_contact))
            .unwrap_or_default();
        // Enter before the lookup answers must not pick someone the new text rules out,
        // nor keep channel, team, or tag rows once the query is back to bare `@`.
        let bare_at = is_bare_at(&query);
        candidates.retain(|candidate| {
            is_everyone(candidate)
                || candidate.matches(&query)
                    && !(bare_at
                        && matches!(
                            candidate,
                            MentionCandidate::Channel { .. }
                                | MentionCandidate::Team { .. }
                                | MentionCandidate::Tag { .. }
                        ))
        });
        drop_unwanted_everyone(&mut candidates, &query, self.editing.is_some());
        self.popup = Some(MentionPopup {
            range,
            query: query.clone(),
            // Nor Everyone: the lookup may still find the person meant.
            highlighted: preselected_row(&candidates, &query)
                .filter(|row| !is_everyone(&candidates[*row])),
            candidates,
            add_someone,
            share_contact,
            moved: false,
            displaced: false,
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
            let chat = self.app.read(cx).store.chat(&conversation_id);
            let chat = chat.ok().flatten();
            let members = chat.as_ref().map(|chat| chat.members.as_slice());
            let candidates = crate::demo::mention_candidates(&conversation_id, &query, members);
            self.apply_candidates(&query, candidates, keep_selection, cx);
            return;
        }
        let Some(engine) = engine else {
            // A personal account has no engine; its chats name their members.
            let state = self.app.read(cx);
            if state.personal_session.is_none() {
                return;
            }
            let store = state.store.clone();
            let candidates = teams_core::stored_mention_candidates(
                &store,
                &conversation_id,
                &query,
                MENTION_LIMIT,
            );
            self.apply_candidates(&query, candidates.unwrap_or_default(), keep_selection, cx);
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
            let (sender, preview) = tokio::sync::oneshot::channel();
            let receiver = runtime::spawn(async move {
                engine
                    .mention_candidates_with_preview(
                        &conversation_id,
                        &task_query,
                        MENTION_LIMIT,
                        Some(sender),
                    )
                    .await
            });
            let mut keep_selection = keep_selection;
            if let Ok(rows) = preview.await {
                this.update(cx, |this, cx| {
                    this.apply_candidates(&query, rows, keep_selection, cx)
                })
                .ok();
                keep_selection = true;
            }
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
        mut candidates: Vec<MentionCandidate>,
        keep_selection: bool,
        cx: &mut Context<Self>,
    ) {
        drop_unwanted_everyone(&mut candidates, query, self.editing.is_some());
        let add_someone = self.can_add_someone(cx);
        let share_contact = self.can_share_contact(cx);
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
        let on_action = popup.highlighted.and_then(|row| popup.action_at(row));
        let keep_selection = keep_selection || popup.moved;
        let had_selection = popup.highlighted.is_some() || popup.displaced;
        popup.add_someone = add_someone;
        popup.share_contact = share_contact;
        let action_row = on_action.and_then(|action| {
            popup
                .actions()
                .iter()
                .position(|offered| *offered == action)
        });
        popup.highlighted = if let Some(index) = action_row {
            Some(candidates.len() + index)
        } else if keep_selection && popup.displaced {
            None
        } else if keep_selection {
            kept_highlight(popup.highlighted, &popup.candidates, &candidates, query)
        } else {
            preselected_row(&candidates, query)
        };
        // A late result must not turn Enter into a different mention or a send.
        popup.displaced = keep_selection && had_selection && popup.highlighted.is_none();
        popup.candidates = candidates;
        popup.scroll_to_highlighted();
        if !bot_avatars.is_empty() {
            self.app
                .update(cx, |state, cx| state.request_avatars(bot_avatars, cx));
        }
        cx.notify();
    }
    /// Everywhere in a work account, as in Teams, but not in the notes chat, which has nobody else.
    fn can_share_contact(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        self.editing.is_none()
            && (state.mode.demo || state.engine.is_some())
            && self.conversation_id.as_deref() != Some(teams_core::NOTES_CHAT_ID)
    }

    /// Opens the people field for "Share someone's contact info" and puts the picks where the
    /// typed name was.
    fn share_contact(
        &mut self,
        range: Range<usize>,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input
            .update(cx, |state, cx| state.unmark_text(window, cx));
        let typed = self
            .input
            .read(cx)
            .value()
            .get(range.clone())
            .map(str::to_owned);
        let composer = cx.weak_entity();
        let on_share = move |picks: Vec<Pick>, window: &mut Window, cx: &mut App| {
            composer
                .update(cx, |composer, cx| {
                    let now = composer.input.read(cx).value();
                    let unchanged = typed.is_some() && now.get(range.clone()) == typed.as_deref();
                    let caret = composer.input.read(cx).cursor();
                    let range = if unchanged {
                        range.clone()
                    } else {
                        caret..caret
                    };
                    composer.insert_contacts(range, &picks, window, cx);
                })
                .ok();
        };
        open_share_contact(&self.app, query, on_share, window, cx);
    }

    pub(super) fn insert_contacts(
        &mut self,
        mut range: Range<usize>,
        picks: &[Pick],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for pick in picks {
            self.mention_counter += 1;
            let token_id = format!("contact-{}-{}", self.mention_counter, pick.user_id);
            self.mention_inputs.insert(
                token_id.clone(),
                teams_core::MentionInput::contact(&pick.user_id, &pick.name),
            );
            // The text needs the `@` to be found again; the name alone shows that nobody is
            // mentioned.
            let token =
                InlineToken::new(token_id, format!("@{}", pick.name)).with_label(pick.name.clone());
            range = self.input.update(cx, |state, cx| {
                if state
                    .replace_range_with_token(range.clone(), token, window, cx)
                    .is_ok()
                {
                    state.insert(" ", window, cx);
                }
                state.cursor()..state.cursor()
            });
        }
        self.focus(window, cx);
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
    /// The mentions that lie completely in the selection.
    pub(super) fn copied_mentions(&self, selection: Range<usize>, cx: &App) -> Vec<CopiedMention> {
        let state = self.input.read(cx);
        let text = self.draft.text();
        (state.tokens().iter())
            .filter_map(|span| {
                let range = span.range();
                let mention = self.mention_inputs.get(span.token().id().as_ref())?;
                if range.start < selection.start || range.end > selection.end {
                    return None;
                }
                let label = span.token().text().to_string();
                let before = text.get(selection.start..range.start)?;
                Some(CopiedMention {
                    earlier: before.matches(label.as_str()).count(),
                    label,
                    mention: mention.clone(),
                })
            })
            .collect()
    }

    /// Makes the names in the pasted text mentions again.
    pub(super) fn place_copied_mentions(
        &mut self,
        pasted: Range<usize>,
        mentions: Vec<CopiedMention>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for copied in mentions {
            let text = self.draft.text().get(pasted.clone()).unwrap_or_default();
            let Some((at, _)) = text.match_indices(&copied.label).nth(copied.earlier) else {
                continue;
            };
            let start = pasted.start + at;
            let range = start..start + copied.label.len();
            self.mention_counter += 1;
            let token_id = format!("mention-{}", self.mention_counter);
            let mut token = InlineToken::new(token_id.clone(), copied.label);
            match copied.mention.target {
                teams_core::MentionTarget::User { .. } => token = token.display_as_text(),
                teams_core::MentionTarget::Contact { .. } => {
                    token = token.with_label(copied.mention.text.clone())
                }
                _ => {}
            }
            let placed = self.input.update(cx, |state, cx| {
                state
                    .replace_range_with_token(range, token, window, cx)
                    .is_ok()
            });
            if placed {
                self.mention_inputs.insert(token_id, copied.mention);
            }
        }
        self.input.update(cx, |state, cx| {
            state.set_selected_range(pasted.end..pasted.end, cx)
        });
        self.refresh_style(cx);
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
            match (popup.action_at(row), self.conversation_id.clone()) {
                (Some(MentionAction::AddSomeone), Some(chat_id)) => {
                    // An open IME composition would replace its text again after the dialog.
                    self.input
                        .update(cx, |state, cx| state.unmark_text(window, cx));
                    open_add_people(&self.app, &chat_id, false, window, cx);
                }
                (Some(MentionAction::ShareContact), _) => {
                    self.share_contact(popup.range, &popup.query, window, cx);
                }
                _ => {}
            }
            cx.notify();
            return;
        };
        if let MentionCandidate::Person(person) = candidate
            && candidate.is_not_in_chat()
        {
            // As in Teams, a group offers to add them; the typed text stays.
            if popup.add_someone
                && let Some(chat_id) = self.conversation_id.clone()
            {
                self.input
                    .update(cx, |state, cx| state.unmark_text(window, cx));
                open_add_person(&self.app, &chat_id, person.clone(), window, cx);
            } else {
                let name = format!("{} ", person.display_name);
                self.input.update(cx, |state, cx| {
                    state.unmark_text(window, cx);
                    state.set_selected_range(popup.range, cx);
                    state.replace(name, window, cx);
                });
                self.close_popup();
            }
            cx.notify();
            return;
        }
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
            let mut token = InlineToken::new(token_id, label);
            if matches!(candidate, MentionCandidate::Person(_)) {
                token = token.display_as_text();
            }
            // The input refuses a token while an IME still has the typed name marked.
            state.unmark_text(window, cx);
            let mut range = popup.range;
            // The separator preserves the mention boundary if this image is later removed.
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

    pub(super) fn render_popup(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.popup.as_ref().filter(|popup| popup.row_count() > 0)?;
        let at_sign = popup.range.start..popup.range.end - popup.query.len();
        let anchor = self.input.read(cx).range_to_bounds(&at_sign);
        if anchor.is_none() {
            window.request_animation_frame();
        }
        let visible_rows = popup.candidates.len().min(VISIBLE_CANDIDATES) as f32;
        let actions = popup.actions();
        let add_row_count = actions.len() as f32;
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
        let ids = row_ids(&popup.candidates, &actions);
        let action_rows = actions.iter().map(|action| {
            let (icon, text) = match action {
                MentionAction::AddSomeone => ("person_add", "composer.mention.add_someone"),
                MentionAction::ShareContact => ("person", "composer.mention.share_contact"),
            };
            (symbol_avatar(icon, 28., 14.), tr(text), String::new())
        });
        let rows: Vec<_> = people.chain(action_rows).collect();
        let labels: Vec<_> = rows
            .iter()
            .map(|(_, name, subtitle)| joined([name.clone(), subtitle.clone()]))
            .collect();
        let suggestions = tr("composer.mention.suggestions");
        let spoken = popup
            .highlighted
            .and_then(|index| labels.get(index))
            .unwrap_or(&suggestions)
            .clone();
        let mut rows: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, (avatar, name, subtitle))| {
                h_flex()
                    .id(ids[index].clone())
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
                    .suggestion_row(
                        labels[index].clone(),
                        index,
                        Some(index) == popup.highlighted,
                    )
                    .child(avatar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_label())
                                    .text_color(theme::text())
                                    .child(name),
                            )
                            .when(!subtitle.is_empty(), |column| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(theme::text_small())
                                        .text_color(theme::text_muted())
                                        .child(subtitle),
                                )
                            }),
                    )
                    .on_press(cx.listener(move |this, _, window, cx| {
                        if let Some(popup) = this.popup.as_mut() {
                            popup.highlighted = Some(index);
                        }
                        this.accept_mention(window, cx);
                    }))
            })
            .collect();
        let action_rows = rows.split_off(popup.candidates.len());
        let panel = v_flex()
            .id("mention-popup")
            .debug_selector(|| MENTION_POPUP_TAG.into())
            .w(px(POPUP_WIDTH))
            .py(px(POPUP_PADDING))
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .suggestion_list(SuggestionList {
                name: suggestions.clone(),
                count: labels.len(),
                highlighted: popup.highlighted,
                spoken,
            })
            .child(div().px(px(4.)).child(label(suggestions)))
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
            .children(action_rows);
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
    use super::{MentionCandidate, drop_unwanted_everyone, kept_highlight, preselected_row};
    use teams_core::{PersonCandidate, PersonSource};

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
        let before = [bot("notes"), bot("wiki"), everyone()];
        let after = [bot("helper"), bot("notes"), bot("wiki"), everyone()];
        assert_eq!(kept_highlight(Some(1), &before, &after, ""), Some(2));
    }

    #[test]
    fn a_highlighted_everyone_stays_only_while_nobody_new_is_listed() {
        let ryan = || person("Ryan", PersonSource::NotInChat);
        let ada = || person("Ada", PersonSource::Member);
        for (before, after, kept) in [
            (vec![everyone()], vec![everyone()], Some(0)),
            (vec![everyone()], vec![ryan(), everyone()], None),
            (vec![ada(), everyone()], vec![everyone()], Some(0)),
            (vec![ada(), everyone()], vec![ada(), everyone()], Some(1)),
            (
                vec![ada(), everyone()],
                vec![ada(), ryan(), everyone()],
                None,
            ),
            (vec![ada(), everyone()], vec![ryan(), everyone()], None),
        ] {
            let row = Some(before.len() - 1);
            assert_eq!(
                kept_highlight(row, &before, &after, "ry"),
                kept,
                "{after:?}"
            );
        }
    }

    fn person(name: &str, source: PersonSource) -> MentionCandidate {
        MentionCandidate::Person(PersonCandidate {
            user_id: name.into(),
            display_name: name.into(),
            mail: None,
            job_title: None,
            source,
        })
    }

    #[test]
    fn enter_picks_everyone_only_when_its_name_is_typed_and_nobody_else_is_listed() {
        let member = || person("Eva", PersonSource::Member);
        let outsider = || person("Evan", PersonSource::NotInChat);
        for (rows, query, picked) in [
            (vec![], "ev", None),
            (vec![everyone()], "", None),
            (vec![everyone()], "nobody", None),
            (vec![everyone()], "ev", Some(0)),
            (vec![everyone()], "EVERYONE", Some(0)),
            (vec![everyone()], "ry", None),
            (vec![everyone()], "one", None),
            (
                vec![person("Ryan", PersonSource::NotInChat), everyone()],
                "ry",
                Some(0),
            ),
            (vec![member(), everyone()], "", Some(0)),
            (vec![member(), everyone()], "ev", Some(0)),
            (vec![bot("evolve"), everyone()], "ev", Some(0)),
            (vec![outsider(), everyone()], "evan", Some(0)),
            (vec![outsider(), everyone()], "ev", Some(0)),
            (vec![member(), outsider(), everyone()], "ev", Some(0)),
        ] {
            assert_eq!(preselected_row(&rows, query), picked, "{query:?} {rows:?}");
        }
    }

    #[test]
    fn everyone_leaves_an_edit_and_a_sentence_that_finds_nobody() {
        let eva = || person("Eva Example", PersonSource::Member);
        for (rows, query, editing, left) in [
            (vec![everyone()], "", false, 1),
            (vec![everyone()], "nobody", false, 1),
            (vec![everyone()], "5 pm", false, 0),
            (vec![eva(), everyone()], "eva ex", false, 2),
            (vec![eva(), everyone()], "eva ex", true, 1),
            (vec![everyone()], "ev", true, 0),
        ] {
            let mut rows = rows;
            drop_unwanted_everyone(&mut rows, query, editing);
            assert_eq!(rows.len(), left, "{query:?} editing: {editing}");
        }
    }

    #[test]
    fn a_displaced_mention_does_not_select_a_different_recipient() {
        let before = [bot("wiki"), bot("helper")];
        let after = [bot("wiki")];
        assert_eq!(kept_highlight(Some(1), &before, &after, ""), None);
        assert_eq!(kept_highlight(None, &before, &after, ""), Some(0));
        assert_eq!(kept_highlight(None, &before, &[everyone()], "nobody"), None);
    }
}

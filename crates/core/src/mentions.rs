use std::ops::Range;

use graph::{MentionTarget, OutgoingMention};
use serde::{Deserialize, Serialize};

use crate::draft::{Draft, LineKind, MarkKind};
use crate::error::{Error, Result};
use crate::markdown::escape_html;

/// `text` is the display name exactly as it appears after the `@` in the message text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionInput {
    pub target: MentionTarget,
    pub text: String,
    /// Drafts and outbox retries must distinguish a mention from identical literal text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    occurrence: Option<Occurrence>,
    /// Text touches the mention, as in `@田中さん`, so names inside words count as matches too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    joined: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Occurrence {
    before: usize,
    after: usize,
}

/// What may stand right before and after a mention.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edges {
    WholeWord,
    /// A whole word that can also start right after an inline image.
    WholeWordOrImage,
    /// Anything: the user picked this mention and wrote on without a space.
    Any,
}

impl Occurrence {
    fn at(draft: &Draft, name: &str, offset: usize, edges: Edges) -> Option<Self> {
        let mut spans = mention_spans(draft, name, false, edges);
        Some(Occurrence {
            before: spans.position(|span| span.start == offset)?,
            after: spans.count(),
        })
    }

    /// Don't guess if rendering changed the number of matches.
    fn select<T>(&self, mut matches: impl Iterator<Item = T>) -> Option<T> {
        let selected = matches.nth(self.before)?;
        (matches.count() == self.after).then_some(selected)
    }
}

impl MentionInput {
    /// Once restored, the live token tracks its own position as text changes.
    pub fn without_occurrence(mut self) -> Self {
        self.occurrence = None;
        self
    }

    /// Recompute each edit token's position, including mentions added during the edit.
    pub fn at_offset(mut self, draft: &Draft, offset: usize) -> Option<Self> {
        let whole_word = Occurrence::at(draft, &self.text, offset, Edges::WholeWordOrImage);
        self.joined = whole_word.is_none();
        self.occurrence =
            whole_word.or_else(|| Occurrence::at(draft, &self.text, offset, Edges::Any));
        self.occurrence.is_some().then_some(self)
    }

    fn edges(&self) -> Edges {
        if self.joined {
            Edges::Any
        } else if self.occurrence.is_some() {
            Edges::WholeWordOrImage
        } else {
            Edges::WholeWord
        }
    }

    pub fn draft_range(&self, draft: &Draft, cursor: usize) -> Option<Range<usize>> {
        let mut spans = mention_spans(draft, &self.text, false, self.edges());
        match &self.occurrence {
            Some(at) => at.select(spans).filter(|span| span.start >= cursor),
            None => spans.find(|span| span.start >= cursor),
        }
    }

    /// A member of a chat by its id, which can be a bot.
    pub fn user(user_id: &str, text: &str) -> Self {
        if let Some(bot_id) = user_id.strip_prefix(store::BOT_MRI_PREFIX) {
            return Self::bot(bot_id, None, text);
        }
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::User {
                user_id: user_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn contact(user_id: &str, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Contact {
                user_id: user_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn channel(channel_id: &str, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Channel {
                channel_id: channel_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn team(team_id: &str, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Team {
                team_id: team_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn everyone(chat_id: &str, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Everyone {
                chat_id: chat_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn tag(tag_id: &str, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Tag {
                tag_id: tag_id.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    pub fn bot(bot_id: &str, app_id: Option<&str>, text: &str) -> Self {
        MentionInput {
            occurrence: None,
            joined: false,
            target: MentionTarget::Bot {
                bot_id: bot_id.to_owned(),
                app_id: app_id.map(str::to_owned),
            },
            text: text.to_owned(),
        }
    }
}

fn same_char(expected: char, actual: char, ignore_case: bool) -> bool {
    expected == actual || (ignore_case && expected.to_lowercase().eq(actual.to_lowercase()))
}

fn word_char(character: Option<char>) -> bool {
    character.is_some_and(char::is_alphanumeric)
}

/// An `@` opens a mention only at the start, after whitespace or after opening punctuation: not in `ops@acme.com` or `medium.com/@ada`.
fn opens_mention(before: Option<char>, inline_images_open: bool) -> bool {
    before.is_none_or(|character| {
        character.is_whitespace()
            || (inline_images_open && character == crate::draft::OBJECT_MARK)
            || "([{\"'<,:;".contains(character)
    })
}

/// Byte length of the text that spells `name`, compared character by character.
fn spelled_len(text: &str, name: &str, ignore_case: bool) -> Option<usize> {
    let mut characters = text.char_indices();
    let mut length = 0;
    for expected in name.chars() {
        let (offset, actual) = characters.next()?;
        if !same_char(expected, actual, ignore_case) {
            return None;
        }
        length = offset + actual.len_utf8();
    }
    (length > 0).then_some(length)
}

fn in_plain_run(draft: &Draft, span: &Range<usize>) -> bool {
    let marks_allow = draft.marks().iter().all(|mark| {
        let touches = mark.range.start < span.end && span.start < mark.range.end;
        !touches
            || (!matches!(mark.kind, MarkKind::Link(_) | MarkKind::Code)
                && mark.range.start <= span.start
                && mark.range.end >= span.end)
    });
    let in_code_block = [span.start, span.end.saturating_sub(1)]
        .into_iter()
        .any(|offset| {
            matches!(
                draft.lines().get(draft.line_at(offset)),
                Some(LineKind::Code(_))
            )
        });
    marks_allow && !in_code_block
}

/// Every `@name` a mention may sit on: whole word on both sides, in plain text, not in a link, code or half-formatted.
pub fn plain_mention_spans(draft: &Draft, name: &str, ignore_case: bool) -> Vec<Range<usize>> {
    mention_spans(draft, name, ignore_case, Edges::WholeWord).collect()
}

fn mention_spans<'a>(
    draft: &'a Draft,
    name: &'a str,
    ignore_case: bool,
    edges: Edges,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let text = draft.text();
    text.match_indices('@').filter_map(move |(start, _)| {
        let end = start + 1 + spelled_len(&text[start + 1..], name, ignore_case)?;
        let edges_ok = edges == Edges::Any
            || (opens_mention(
                text[..start].chars().next_back(),
                edges == Edges::WholeWordOrImage,
            ) && !word_char(text[end..].chars().next()));
        (edges_ok && in_plain_run(draft, &(start..end))).then_some(start..end)
    })
}

struct TextChar {
    character: char,
    start: usize,
    end: usize,
    plain: bool,
}

const NAMED_ENTITIES: [(&str, char); 4] = [
    ("&amp;", '&'),
    ("&lt;", '<'),
    ("&gt;", '>'),
    ("&quot;", '"'),
];

fn decode_entity(rest: &str) -> Option<(char, usize)> {
    if let Some((entity, character)) = NAMED_ENTITIES
        .iter()
        .find(|(entity, _)| rest.starts_with(entity))
    {
        return Some((*character, entity.len()));
    }
    let numeric = rest.strip_prefix("&#")?;
    let end = numeric.bytes().take(10).position(|byte| byte == b';')?;
    let digits = &numeric[..end];
    let code = match digits.strip_prefix(['x', 'X']) {
        Some(hex) if !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            u32::from_str_radix(hex, 16).ok()?
        }
        None if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            digits.parse().ok()?
        }
        _ => return None,
    };
    Some((char::from_u32(code)?, 2 + end + 1))
}

/// The characters of the text nodes with their HTML offsets; `plain` is false inside a, code and pre.
fn text_characters(html: &str, positioned: bool) -> Vec<TextChar> {
    let mut characters = Vec::new();
    let mut depth = 0usize;
    let mut offset = 0;
    while offset < html.len() {
        let rest = &html[offset..];
        if rest.starts_with('<')
            && let Some(close) = rest.find('>')
        {
            let tag = rest[1..close].trim();
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|character| character.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if (matches!(name.as_str(), "a" | "code" | "pre") || (positioned && name == "table"))
                && !tag.ends_with('/')
            {
                depth = if closing {
                    depth.saturating_sub(1)
                } else {
                    depth + 1
                };
            }
            let tag_start = offset;
            offset += close + 1;
            // Match a real inline image to the draft's object boundary. Emoji
            // images must keep the same non-opening boundary as their glyphs.
            if positioned && matches!(name.as_str(), "img" | "video") && !closing {
                let emoji =
                    chatsvc::graph_events::attribute(tag, "itemtype").is_some_and(|itemtype| {
                        matches!(
                            itemtype,
                            "http://schema.skype.com/Emoji" | crate::emoticon_tags::CUSTOM_ITEMTYPE
                        )
                    });
                characters.push(TextChar {
                    character: if emoji {
                        crate::draft::CUSTOM_EMOJI_MARK
                    } else {
                        crate::draft::OBJECT_MARK
                    },
                    start: tag_start,
                    end: offset,
                    plain: false,
                });
            } else if matches!(
                name.as_str(),
                "br" | "p"
                    | "div"
                    | "li"
                    | "ul"
                    | "ol"
                    | "blockquote"
                    | "pre"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "hr"
                    | "table"
                    | "tr"
                    | "td"
                    | "th"
                    | "figure"
            ) {
                characters.push(TextChar {
                    character: ' ',
                    start: offset,
                    end: offset,
                    plain: true,
                });
            }
            continue;
        }
        let (character, length) = decode_entity(rest).unwrap_or_else(|| {
            let character = rest.chars().next().unwrap_or_default();
            (character, character.len_utf8())
        });
        characters.push(TextChar {
            character,
            start: offset,
            end: offset + length,
            plain: depth == 0,
        });
        offset += length;
    }
    characters
}

fn spelled_at(characters: &[TextChar], at: usize, name: &[char], joined: bool) -> bool {
    let Some(span) = characters.get(at..at + 1 + name.len()) else {
        return false;
    };
    let spelled = span[0].character == '@'
        && span
            .iter()
            .zip(std::iter::once(&'@').chain(name))
            .all(|(found, expected)| found.character == *expected && found.plain)
        && span.windows(2).all(|pair| pair[0].end == pair[1].start);
    let before = at.checked_sub(1).map(|before| characters[before].character);
    let after = characters
        .get(at + 1 + name.len())
        .map(|after| after.character);
    spelled && (joined || (opens_mention(before, true) && !word_char(after)))
}

/// Match in order in plain text runs. Edit tokens identify their own occurrence;
/// other inputs take the first match after the previous one.
pub fn apply_mentions(html: &str, inputs: &[MentionInput]) -> (String, Vec<OutgoingMention>) {
    if inputs.is_empty() {
        return (html.to_owned(), Vec::new());
    }
    // Positioned inputs follow editor boundaries. Older records depend on
    // matching the original HTML stream, where images did not add a boundary.
    let positioned = inputs.iter().any(|input| input.occurrence.is_some());
    let characters = text_characters(html, positioned);
    let mut output = String::with_capacity(html.len());
    let mut outgoing = Vec::new();
    let mut cursor = 0;
    for input in inputs {
        let name: Vec<char> = input.text.chars().collect();
        let matches =
            |at: &usize| !name.is_empty() && spelled_at(&characters, *at, &name, input.joined);
        let at = match &input.occurrence {
            Some(expected) => expected
                .select((0..characters.len()).filter(matches))
                .filter(|at| characters[*at].start >= cursor),
            None => (characters.partition_point(|character| character.start < cursor)
                ..characters.len())
                .find(matches),
        };
        let Some(at) = at else {
            continue;
        };
        let last = &characters[at + name.len()];
        let id = outgoing.len() as u32;
        output.push_str(&html[cursor..characters[at].start]);
        output.push_str(&format!(
            "<at id=\"{id}\">{}</at>",
            escape_html(&input.text)
        ));
        cursor = last.end;
        outgoing.push(OutgoingMention {
            id,
            text: input.text.clone(),
            target: input.target.clone(),
        });
    }
    output.push_str(&html[cursor..]);
    (output, outgoing)
}

pub(crate) fn ensure_allowed_in_chat(inputs: &[MentionInput]) -> Result<()> {
    if inputs.iter().any(|input| {
        !matches!(
            input.target,
            MentionTarget::User { .. }
                | MentionTarget::Contact { .. }
                | MentionTarget::Everyone { .. }
                | MentionTarget::Bot { .. }
        )
    }) {
        return Err(Error::Unsupported(
            "a channel, team or tag mention in a chat",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_that_is_a_bot_is_mentioned_as_a_bot() {
        assert_eq!(
            MentionInput::user("28:helper", "Helper"),
            MentionInput::bot("helper", None, "Helper")
        );
    }

    #[test]
    fn a_mention_right_after_a_heading_or_rule_is_still_a_mention() {
        for html in ["<h2>Plan</h2>@Ada please", "a<hr>@Ada please"] {
            let (_, mentions) = apply_mentions(html, &[MentionInput::user("u1", "Ada")]);
            assert_eq!(mentions.len(), 1, "{html}");
        }
    }

    #[test]
    fn mentions_become_at_tags_with_sequential_ids() {
        let (html, mentions) = apply_mentions(
            "hi @Ada Example and @Bo, see @General",
            &[
                MentionInput::user("u1", "Ada Example"),
                MentionInput::user("u2", "Bo"),
                MentionInput::channel("19:c", "General"),
            ],
        );
        assert_eq!(
            html,
            "hi <at id=\"0\">Ada Example</at> and <at id=\"1\">Bo</at>, see <at id=\"2\">General</at>"
        );
        assert_eq!(
            mentions
                .iter()
                .map(|mention| mention.id)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    fn spans(markdown: &str, name: &str, ignore_case: bool) -> Vec<String> {
        let draft = Draft::from_markdown(markdown);
        plain_mention_spans(&draft, name, ignore_case)
            .into_iter()
            .map(|span| draft.text()[span].to_owned())
            .collect()
    }

    fn placed(markdown: &str, name: &str) -> usize {
        let html = Draft::from_markdown(markdown).to_html();
        apply_mentions(&html, &[MentionInput::user("u1", name)])
            .1
            .len()
    }

    #[test]
    fn a_mention_never_matches_inside_a_longer_name_or_after_a_word() {
        assert_eq!(spans("@Adam and @Ada!", "Ada", false), ["@Ada"]);
        assert!(spans("@Adam", "Ada", false).is_empty());
        assert!(spans("ops@Ada.example", "Ada", false).is_empty());
        assert!(spans("mail ops@acme.com", "acme", false).is_empty());
        assert_eq!(placed("ops@Ada x", "Ada"), 0);
        assert_eq!(placed("@Adam then @Ada", "Ada"), 1);
    }

    #[test]
    fn mentions_stay_out_of_links_code_and_half_formatted_names() {
        for markdown in [
            "[docs](https://example.com/@Ada)",
            "see `@Ada` here",
            "```\n@Ada\n```",
            "read medium.com/@Ada today",
            "@**Ada**",
            "[@Ada](https://example.com)",
        ] {
            assert!(spans(markdown, "Ada", false).is_empty(), "{markdown}");
            assert_eq!(placed(markdown, "Ada"), 0, "{markdown}");
        }
        for markdown in ["**@Ada** hi", "link https://example.com/@Ada and @Ada"] {
            assert_eq!(spans(markdown, "Ada", false), ["@Ada"], "{markdown}");
            assert_eq!(placed(markdown, "Ada"), 1, "{markdown}");
        }
        let html = Draft::from_markdown("https://example.com/@Ada then @Ada").to_html();
        let (tagged, _) = apply_mentions(&html, &[MentionInput::user("u1", "Ada")]);
        assert!(tagged.contains("example.com/@Ada"));
        assert!(tagged.ends_with("then <at id=\"0\">Ada</at></p>"));
    }

    #[test]
    fn mentions_after_line_breaks_and_block_edges_work_in_both_rules() {
        for (markdown, name, expected) in [
            ("Hi team\n@Ada please", "Ada", 1),
            ("@Ada\nthanks", "Ada", 1),
            ("- @Ada\n- @Bo", "Bo", 1),
            ("- @Ada\n- @Bo", "Ada", 1),
            ("> x\n@Ada", "Ada", 1),
            ("@O'Brien hi", "O'Brien", 1),
            ("say @\"Ada\" now", "\"Ada\"", 1),
        ] {
            assert_eq!(spans(markdown, name, false).len(), expected, "{markdown}");
            assert_eq!(placed(markdown, name), expected, "{markdown}");
        }
    }

    #[test]
    fn numeric_entities_decode_like_named_ones() {
        assert_eq!(decode_entity("&#x27;rest"), Some(('\'', 6)),);
        assert_eq!(decode_entity("&#39;"), Some(('\'', 5)));
        assert_eq!(decode_entity("&#zz;"), None);
        assert_eq!(decode_entity("&#+39;"), None);
        assert_eq!(decode_entity("&#x+27;"), None);
        assert_eq!(decode_entity("&#-1;"), None);
        assert_eq!(decode_entity("&#;"), None);
        assert_eq!(decode_entity("&#1234567890123;"), None);
        assert_eq!(decode_entity("&amp;"), Some(('&', 5)));
    }

    #[test]
    fn case_insensitive_matching_keeps_offsets_after_wide_letters() {
        let draft = Draft::from_markdown("\u{130} @ADA");
        let found = plain_mention_spans(&draft, "ada", true);
        assert_eq!(found.len(), 1);
        assert_eq!(&draft.text()[found[0].clone()], "@ADA");
        assert!(plain_mention_spans(&draft, "ada", false).is_empty());
    }

    #[test]
    fn repeated_names_are_matched_left_to_right() {
        let (html, mentions) = apply_mentions(
            "@Ada then @Ada",
            &[
                MentionInput::user("u1", "Ada"),
                MentionInput::user("u2", "Ada"),
            ],
        );
        assert_eq!(html, "<at id=\"0\">Ada</at> then <at id=\"1\">Ada</at>");
        assert_eq!(mentions.len(), 2);
    }

    #[test]
    fn emoji_images_preserve_edit_token_boundaries_on_both_sides() {
        use crate::emoticon_tags::{EmoticonTag, emoticon_tags};

        for (text, offset) in [
            ("@Ada then 👍@Ada", 0),
            ("👍@Ada then @Ada", "👍@Ada then ".len()),
            ("@Ada👍word then @Ada", 0),
        ] {
            let draft = Draft::plain(text);
            let token = MentionInput::user("u1", "Ada")
                .at_offset(&draft, offset)
                .unwrap();
            let rendered = emoticon_tags(draft.text(), |glyph| {
                (glyph == "👍").then(|| EmoticonTag {
                    id: "like".into(),
                    title: "Like".into(),
                    image_url: "https://example.test/like.png".into(),
                })
            });
            assert!(rendered.contains("<img "));
            let mut expected = rendered.clone();
            let start = if offset == 0 {
                0
            } else {
                expected.rfind("@Ada").unwrap()
            };
            expected.replace_range(start..start + 4, r#"<at id="0">Ada</at>"#);
            let (html, placed) = apply_mentions(&rendered, &[token]);
            assert_eq!(html, expected, "{text}");
            assert_eq!(placed.len(), 1);
            assert_eq!(
                placed[0].target,
                MentionTarget::User {
                    user_id: "u1".into()
                }
            );
        }
    }

    #[test]
    fn legacy_mentions_keep_their_match_when_restored_or_replayed() {
        let input = MentionInput::user("u1", "Ada");
        let draft = Draft::plain("word\u{fffc}@Ada then @Ada");
        let start = draft.text().rfind("@Ada").unwrap();
        assert_eq!(
            plain_mention_spans(&draft, "Ada", false),
            [start..start + 4]
        );
        assert_eq!(input.draft_range(&draft, 0), Some(start..start + 4));

        let prefix = r#"word<img src="../hostedContents/1/$value">@Ada then "#;
        let (html, placed) = apply_mentions(&format!("{prefix}@Ada"), &[input.clone()]);
        assert_eq!(html, format!(r#"{prefix}<at id="0">Ada</at>"#));
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].target, input.target);
    }

    #[test]
    fn a_positioned_mention_can_start_immediately_after_an_inline_image() {
        let draft = Draft::plain("\u{FFFC}@Ada");
        let token = MentionInput::user("u1", "Ada")
            .at_offset(&draft, crate::draft::OBJECT_MARK.len_utf8())
            .unwrap();
        let image = r#"<img src="https://example.test/schema.skype.com/Emoji.gif" alt="schema.skype.com/CustomEmoji">"#;
        let (html, placed) = apply_mentions(&format!("{image}@Ada"), &[token]);
        assert_eq!(html, format!(r#"{image}<at id="0">Ada</at>"#));
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].target, MentionInput::user("u1", "Ada").target);
    }

    #[test]
    fn a_picked_mention_survives_text_written_right_next_to_it() {
        for (text, name, tagged) in [
            (
                "ask @Marası now",
                "Mara",
                r#"ask <at id="0">Mara</at>sı now"#,
            ),
            ("@田中さん", "田中", r#"<at id="0">田中</at>さん"#),
            ("cc@Ada", "Ada", r#"cc<at id="0">Ada</at>"#),
            ("@Bo@Ada", "Ada", r#"@Bo<at id="0">Ada</at>"#),
            ("@Ada or @Adas", "Ada", r#"@Ada or <at id="0">Ada</at>s"#),
        ] {
            let draft = Draft::plain(text);
            let offset = text.rfind('@').unwrap();
            let picked = MentionInput::user("u1", name)
                .at_offset(&draft, offset)
                .unwrap();
            let stored = serde_json::to_string(&picked).unwrap();
            let restored: MentionInput = serde_json::from_str(&stored).unwrap();
            assert_eq!(restored.draft_range(&draft, 0).unwrap().start, offset);
            let (html, placed) = apply_mentions(&draft.to_html(), &[restored]);
            assert_eq!(html, format!("<p>{tagged}</p>"));
            assert_eq!(placed.len(), 1, "{text}");
        }
    }

    #[test]
    fn a_whole_word_mention_does_not_count_longer_names() {
        let draft = Draft::plain("@Adam and @Ada");
        let picked = MentionInput::user("u1", "Ada")
            .at_offset(&draft, 10)
            .unwrap();
        assert_eq!(
            serde_json::to_value(&picked).unwrap()["occurrence"],
            serde_json::json!({"before": 0, "after": 0})
        );
    }

    #[test]
    fn mixed_mention_matching_skips_table_literals_and_accepts_inline_images() {
        let draft = Draft::plain("@Ada");
        let ada = MentionInput::user("u1", "Ada")
            .at_offset(&draft, 0)
            .unwrap();
        let bo = MentionInput::user("u2", "Bo");
        let prefix = concat!(
            r#"<table><tr><td>@Bo</td></tr></table> <img itemtype="http://schema.skype.com/Emoji">@Bo "#,
            r#"text<img src="../hostedContents/1/$value">"#,
        );
        let (html, placed) = apply_mentions(&format!("@Ada{prefix}@Bo"), &[ada, bo]);
        assert_eq!(
            html,
            format!(r#"<at id="0">Ada</at>{prefix}<at id="1">Bo</at>"#)
        );
        assert_eq!(placed.len(), 2);
    }

    #[test]
    fn an_edit_token_ignores_identical_text_in_table_cells() {
        let draft = Draft::plain("@Ada asked @Ada");
        let token = MentionInput::user("u1", "Ada")
            .at_offset(&draft, 11)
            .unwrap();
        let table = "<table><tr><td>@Ada</td></tr></table>";
        let (html, placed) = apply_mentions(&format!("{table}@Ada asked @Ada{table}"), &[token]);
        assert_eq!(
            html,
            format!(r#"{table}@Ada asked <at id="0">Ada</at>{table}"#)
        );
        assert_eq!(placed.len(), 1);
    }

    #[test]
    fn an_edit_token_never_falls_back_to_a_literal_when_html_matches_change() {
        let draft = Draft::plain("@Ada asked @Ada");
        let token = MentionInput::user("u1", "Ada")
            .at_offset(&draft, 11)
            .unwrap();
        for html in ["@Ada asked", "@Ada asked @Ada and @Ada"] {
            let (tagged, placed) = apply_mentions(html, std::slice::from_ref(&token));
            assert_eq!(tagged, html);
            assert!(placed.is_empty());
        }
    }

    #[test]
    fn unmatched_mentions_are_dropped_and_ids_stay_dense() {
        let (html, mentions) = apply_mentions(
            "@Bo only",
            &[
                MentionInput::user("u1", "Ada"),
                MentionInput::user("u2", "Bo"),
            ],
        );
        assert_eq!(html, "<at id=\"0\">Bo</at> only");
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].id, 0);
    }

    #[test]
    fn names_are_html_escaped_like_the_body() {
        let (html, mentions) = apply_mentions(
            &crate::markdown_to_html("ping @Ada & Co <x>"),
            &[MentionInput::user("u1", "Ada & Co")],
        );
        assert_eq!(html, "ping <at id=\"0\">Ada &amp; Co</at> &lt;x&gt;");
        assert_eq!(mentions[0].text, "Ada & Co");
    }

    #[test]
    fn mentions_inside_formatted_draft_html_become_at_tags() {
        let (html, mentions) = apply_mentions(
            &crate::Draft::from_markdown("**hi @Ada** and `@Bo`").to_html(),
            &[MentionInput::user("u1", "Ada")],
        );
        assert_eq!(
            html,
            "<p><b>hi <at id=\"0\">Ada</at></b> and <code>@Bo</code></p>"
        );
        assert_eq!(mentions.len(), 1);
    }

    #[test]
    fn chats_take_no_team_or_tag_mentions() {
        assert!(ensure_allowed_in_chat(&[MentionInput::user("u", "A")]).is_ok());
        assert!(ensure_allowed_in_chat(&[MentionInput::bot("b", None, "Wiki")]).is_ok());
        assert!(ensure_allowed_in_chat(&[MentionInput::everyone("19:g", "Everyone")]).is_ok());
        assert!(ensure_allowed_in_chat(&[MentionInput::team("t", "Squad")]).is_err());
        assert!(ensure_allowed_in_chat(&[MentionInput::tag("tag-1", "Design")]).is_err());
    }
}

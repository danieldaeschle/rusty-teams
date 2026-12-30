//! What a screen reader hears about the messages of a chat and the posts of a channel.

use std::rc::Rc;

use app_ui_kit::spoken::{counted, joined};
use store::MessageImportance;
use teams_core::{BotNotes, FileCard, FileKind, ImageRef};

use super::attachments::file_subtitle;
use super::call_notice::expiry_words;
use super::message_row::{deleted_text, policy_texts};
use super::translation_line::translation_words;
use crate::data::Directory;
use crate::i18n::{tr, tr_with};
use crate::reaction_model::chip_tooltip;
use crate::render::blocks::Block;
use crate::rows::{
    CallCard, Delivery, MessageRow, ReactionChip, RecapCard, Receipt, RepliedIn, ScheduledState,
    ThreadSummary, reaction_text,
};

/// What is said about a message that its row does not hold.
#[derive(Default)]
pub(super) struct SpokenMarks {
    pub saved: bool,
    pub pinned: bool,
    pub new_post: bool,
    pub reminder: Option<String>,
}

/// `cards`: the text of each card, empty for one without words.
pub(super) fn message_label(
    row: &MessageRow,
    author: &str,
    time: String,
    marks: SpokenMarks,
    cards: Vec<String>,
    directory: &Directory,
) -> String {
    let new_post = when(marks.new_post, "message_row.new");
    let start = joined([separators(row), new_post, author.to_owned(), time]);
    if row.deleted {
        return joined([start, deleted_text(row)]);
    }
    joined([
        start,
        content(row, cards, directory),
        reactions(row),
        state(row),
        marks_words(marks),
    ])
}

pub(super) fn call_label(row: &MessageRow, call: &CallCard) -> String {
    let notice = &call.notice;
    let event = match &notice.emphasis {
        Some(emphasis) => format!("{} {emphasis}", notice.text),
        None => notice.text.clone(),
    };
    let recap = call.recap.as_ref().map(recap_words);
    joined([
        separators(row),
        notice.stamp.clone(),
        event,
        recap.unwrap_or_default(),
    ])
}

fn recap_words(recap: &RecapCard) -> String {
    let expiry = recap.recording.expires_in_days.map(expiry_words);
    joined([
        recap.title.clone(),
        recap.date_line.clone(),
        expiry.unwrap_or_default(),
    ])
}

/// The lines above a message that name its day and mark the first new one.
fn separators(row: &MessageRow) -> String {
    joined([
        row.day_header.clone().unwrap_or_default(),
        when(row.new_marker, "message_row.new"),
    ])
}

fn content(row: &MessageRow, cards: Vec<String>, directory: &Directory) -> String {
    if let Some(call) = &row.call {
        return joined([call.title.clone(), call.detail.clone()]);
    }
    let replied = row.replied_in.as_deref().map(replied_label);
    joined([
        policy_words(row),
        row.bot_notes.as_ref().map(bot_words).unwrap_or_default(),
        importance_words(row.importance),
        when(row.forwarded, "message_row.forwarded"),
        replied.unwrap_or_default(),
        (row.banner.as_ref()).map_or_else(String::new, |banner| banner.title.clone()),
        row.subject.clone().unwrap_or_default(),
        blocks_words(&row.blocks),
        attachments(row, cards, directory),
    ])
}

pub(super) fn replied_label(replied: &RepliedIn) -> String {
    let intro = tr("state.replies.replied_in_thread");
    format!("{intro} {}", replied.preview)
}

/// The rule of the organization or of Teams that stopped the message or warns about it.
fn policy_words(row: &MessageRow) -> String {
    let text = row.policy_mark.map(|mark| policy_texts(mark, row.own).0);
    text.map(tr).unwrap_or_default()
}

fn bot_words(notes: &BotNotes) -> String {
    let sensitivity = notes.sensitivity.as_ref();
    joined([
        when(notes.only_me, "message_row.only_you"),
        when(notes.ai, "composer.rewrite.ai_generated"),
        sensitivity.map_or_else(String::new, |sensitivity| sensitivity.title.clone()),
    ])
}

fn importance_words(importance: MessageImportance) -> String {
    match importance {
        MessageImportance::Normal => String::new(),
        MessageImportance::High => tr("state.delivery.important"),
        MessageImportance::Urgent => tr("state.delivery.urgent"),
    }
}

fn blocks_words(blocks: &[Block]) -> String {
    lines(blocks.iter().map(block_words), "\n")
}

fn block_words(block: &Block) -> String {
    match block {
        Block::Paragraph(inline) | Block::Heading { inline, .. } => inline.spoken_text(),
        Block::Code { code, .. } | Block::CodeLine { code } => code.clone(),
        Block::Quote(children) | Block::Indent { children, .. } => blocks_words(children),
        Block::Reply { children, .. } => quoted_message(children),
        Block::List {
            ordered,
            start,
            items,
        } => {
            let items = items.iter().zip(*start..).map(|(item, number)| {
                let words = blocks_words(item);
                if *ordered {
                    format!("{number}. {words}")
                } else {
                    words
                }
            });
            lines(items, "\n")
        }
        Block::Table { rows, .. } => {
            let rows = rows
                .iter()
                .map(|row| lines(row.iter().map(|cell| cell.inline.spoken_text()), ", "));
            lines(rows, "\n")
        }
        Block::Rule | Block::Image { .. } => String::new(),
    }
}

/// Teams puts the author of the quoted message in bold on its first line.
fn quoted_message(children: &[Block]) -> String {
    let words = blocks_words(children);
    if !starts_bold(children) {
        return words;
    }
    let (author, message) = words.split_once('\n').unwrap_or((&words, ""));
    let intro = tr_with("composer.render.replying_to", &[("name", author)]);
    joined([intro, message.to_owned()])
}

fn starts_bold(blocks: &[Block]) -> bool {
    let Some(Block::Paragraph(first_line)) = blocks.first() else {
        return false;
    };
    let name = first_line.segments.first();
    name.is_some_and(|segment| segment.style.bold)
}

fn lines(lines: impl Iterator<Item = String>, between: &str) -> String {
    let lines: Vec<String> = lines
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    lines.join(between)
}

fn attachments(row: &MessageRow, cards: Vec<String>, directory: &Directory) -> String {
    let local_images = row.local_images.iter().map(|_| tr("state.notify.image"));
    let cards = cards.into_iter().map(|words| {
        if words.is_empty() {
            tr("sidebar.preview.card")
        } else {
            words
        }
    });
    let link = (row.link_preview.as_ref())
        .map(|preview| preview.title.clone().unwrap_or_else(|| preview.domain()));
    joined(
        (row.images.iter().map(image_label))
            .chain(local_images)
            .chain(
                row.files
                    .iter()
                    .map(|file| file_words(file, loop_of(file, directory).as_deref())),
            )
            .chain(row.voice_notes.iter().map(|_| tr("sidebar.preview.audio")))
            .chain(cards)
            .chain(link),
    )
}

pub(super) fn image_label(image: &ImageRef) -> String {
    let described = image.alt.clone().filter(|alt| describes_the_image(alt));
    described.unwrap_or_else(|| {
        tr(if image.video_url().is_some() {
            "attachments.kind_video"
        } else {
            "attachments.kind_image"
        })
    })
}

/// Teams and this app write "image" for a picture without a description.
fn describes_the_image(alt: &str) -> bool {
    let alt = alt.trim();
    !alt.is_empty() && !alt.eq_ignore_ascii_case("image")
}

/// The file, and the text of a Loop component, which the message shows below its name.
fn file_words(file: &FileCard, component: Option<&Vec<Block>>) -> String {
    let text = component.map(|blocks| blocks_words(blocks));
    joined([file_label(file), text.unwrap_or_default()])
}

fn loop_of(file: &FileCard, directory: &Directory) -> Option<Rc<Vec<Block>>> {
    let is_loop = file.kind == FileKind::Loop;
    is_loop.then(|| directory.loops.get(&file.open_url))?
}

pub(super) fn file_label(file: &FileCard) -> String {
    let kind = file_subtitle(file);
    if file.name == kind {
        return kind;
    }
    joined([file.name.clone(), kind])
}

fn reactions(row: &MessageRow) -> String {
    joined(row.reactions.iter().map(reaction_count))
}

fn reaction_count(chip: &ReactionChip) -> String {
    counted(&reaction_text(&chip.reaction_type), chip.count)
}

pub(super) fn reaction_label(chip: &ReactionChip) -> String {
    joined([reaction_count(chip), chip_tooltip(chip)])
}

fn state(row: &MessageRow) -> String {
    let delivery = match &row.delivery {
        Delivery::Sending => tr("common.sending"),
        Delivery::Failed(_) => tr("message_row.send_failed"),
        Delivery::Scheduled(ScheduledState::DeliveryFailed) => tr("message_row.scheduled_failed"),
        Delivery::Scheduled(ScheduledState::ChangeFailed) => {
            tr("message_row.scheduled_change_failed")
        }
        Delivery::Scheduled(ScheduledState::Waiting) => String::new(),
        Delivery::Delivered if row.own && row.receipt != Receipt::Hidden => {
            row.receipt_label.clone().unwrap_or_default()
        }
        Delivery::Delivered => String::new(),
    };
    let translation = row.translation.as_ref().map(translation_words);
    joined([
        translation.unwrap_or_default(),
        when(row.edited, "message_row.edited"),
        delivery,
    ])
}

fn marks_words(marks: SpokenMarks) -> String {
    joined([
        when(marks.pinned, "sidebar.pinned"),
        when(marks.saved, "sidebar.quick_view.saved"),
        marks.reminder.unwrap_or_default(),
    ])
}

/// The button below a message that opens its thread.
pub(super) fn thread_label(summary: &ThreadSummary) -> String {
    joined([
        summary.count_label.clone(),
        when(summary.is_new, "message_row.new"),
        summary.last_reply_label.clone().unwrap_or_default(),
    ])
}

fn when(shown: bool, key: &str) -> String {
    if shown { tr(key) } else { String::new() }
}

#[cfg(test)]
mod tests {
    use teams_core::{AdaptiveCard, PolicyMark, PolicyRule, VoiceNote, html_to_spans};

    use super::*;
    use crate::i18n::locale_test_lock;
    use crate::reaction_model::Reactor;
    use crate::render::blocks::layout_blocks;
    use crate::translation::TranslationLine;
    use crate::views::message_row::empty_row;

    fn label(row: &MessageRow) -> String {
        let cards = row.adaptive_cards.iter().map(AdaptiveCard::plain_text);
        message_label(
            row,
            "Mara",
            "9:00 AM".to_owned(),
            SpokenMarks::default(),
            cards.map(Option::unwrap_or_default).collect(),
            &Directory::default(),
        )
    }

    fn row_of(html: &str) -> MessageRow {
        MessageRow {
            blocks: layout_blocks(&html_to_spans(html)),
            ..empty_row()
        }
    }

    /// What is read after the sender and the time.
    fn content_of(row: &MessageRow) -> String {
        let spoken = label(row);
        let content = spoken.strip_prefix("Mara, 9:00 AM").expect("sender first");
        content.trim_start_matches(", ").to_owned()
    }

    fn file(name: &str, kind: FileKind) -> FileCard {
        FileCard {
            name: name.to_owned(),
            kind,
            content_type: None,
            size: None,
            open_url: String::new(),
        }
    }

    fn picture(alt: &str) -> ImageRef {
        ImageRef {
            id: "1".to_owned(),
            url: "https://example.com/1.png".to_owned(),
            width: None,
            height: None,
            alt: Some(alt.to_owned()),
        }
    }

    fn hearts() -> ReactionChip {
        let reactor = |name: &str| Reactor {
            user_id: None,
            name: name.to_owned(),
            is_own: false,
            created_at: None,
        };
        ReactionChip {
            reaction_type: "heart".to_owned(),
            label: String::new(),
            click_glyph: String::new(),
            count: 2,
            mine: false,
            reactors: vec![reactor("Jonas"), reactor("Lea")],
        }
    }

    #[test]
    fn the_text_is_read_without_its_formatting() {
        let _english = locale_test_lock();
        let reply = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1"><strong itemprop="mri">Jonas</strong><p itemprop="preview">Is it out?</p></blockquote><p>Yes</p>"#;
        let empty_quote = reply.replace("Is it out?", "");
        let empty_quote = empty_quote.as_str();
        for (html, spoken) in [
            ("<p>One <b>two</b></p><p>three</p>", "One two\nthree"),
            ("<ul><li>Tag</li><li>Build</li></ul>", "Tag\nBuild"),
            (
                r#"<ol start="3"><li>Tag</li><li>Build</li></ol>"#,
                "3. Tag\n4. Build",
            ),
            (
                "<table><tr><td>Area</td><td>Owner</td></tr><tr><td>Sync</td><td></td></tr></table>",
                "Area, Owner\nSync",
            ),
            ("<blockquote>Measure twice</blockquote>", "Measure twice"),
            ("<p>Before</p><hr><p>after</p>", "Before\nafter"),
            (reply, "Replying to Jonas, Is it out?\nYes"),
            (empty_quote, "Replying to Jonas\nYes"),
            (
                r#"<p>It is <img itemtype="http://schema.skype.com/CustomEmoji" src="https://example.com/p.png" alt="parrot"> now</p>"#,
                "It is :parrot: now",
            ),
        ] {
            assert_eq!(content_of(&row_of(html)), spoken, "{html}");
        }
    }

    #[test]
    fn a_message_without_text_says_what_it_holds() {
        let _english = locale_test_lock();
        let card = |body: &str| {
            let json = format!(r#"{{"type":"AdaptiveCard","body":[{body}]}}"#);
            vec![AdaptiveCard::parse(&json).expect("a card")]
        };
        let chart = r#"{"type":"Chart.Donut","data":[{"legend":"A","value":1}]}"#;
        let voice = VoiceNote {
            url: String::new(),
            seconds: 3,
        };
        let rows = [
            (
                MessageRow {
                    files: vec![file("Plan.pdf", FileKind::Pdf)],
                    ..empty_row()
                },
                "Plan.pdf, PDF document",
            ),
            (
                MessageRow {
                    files: vec![file("Loop component", FileKind::Loop)],
                    ..empty_row()
                },
                "Loop component",
            ),
            (
                MessageRow {
                    images: vec![picture("A red door"), picture(" "), picture("image")],
                    ..empty_row()
                },
                "A red door, Image, Image",
            ),
            (
                MessageRow {
                    voice_notes: vec![voice],
                    ..empty_row()
                },
                "🎙 Audio message",
            ),
            (
                MessageRow {
                    adaptive_cards: card(r#"{"type":"TextBlock","text":"Build failed"}"#),
                    ..empty_row()
                },
                "Build failed",
            ),
            (
                MessageRow {
                    adaptive_cards: card(chart),
                    ..empty_row()
                },
                "Sent a card",
            ),
        ];
        for (row, spoken) in rows {
            assert_eq!(content_of(&row), spoken);
        }
    }

    #[test]
    fn everything_around_the_text_has_its_place() {
        let _english = locale_test_lock();
        let mut row = row_of("<p>Ship it</p>");
        row.day_header = Some("Today".to_owned());
        row.new_marker = true;
        row.importance = MessageImportance::Urgent;
        row.forwarded = true;
        row.subject = Some("Release".to_owned());
        row.files = vec![file("Plan.pdf", FileKind::Pdf)];
        row.reactions = vec![hearts()];
        row.edited = true;
        row.receipt = Receipt::Read;
        row.receipt_label = Some("Seen".to_owned());
        let marks = SpokenMarks {
            saved: true,
            pinned: true,
            new_post: false,
            reminder: Some("Reminder at 3:00 PM".to_owned()),
        };
        assert_eq!(
            message_label(
                &row,
                "Mara",
                "9:00 AM".to_owned(),
                marks,
                Vec::new(),
                &Directory::default()
            ),
            "Today, New, Mara, 9:00 AM, Urgent, Forwarded, Release, Ship it, Plan.pdf, PDF document, \
             ❤: 2, Edited, Seen, Pinned, Saved, Reminder at 3:00 PM"
        );
    }

    #[test]
    fn the_state_of_a_message_is_read() {
        let _english = locale_test_lock();
        let sent = |own, receipt| MessageRow {
            own,
            receipt,
            receipt_label: Some("Seen".to_owned()),
            ..row_of("<p>Hi</p>")
        };
        let delivery = |delivery| MessageRow {
            delivery,
            ..sent(true, Receipt::Read)
        };
        for (row, state) in [
            (sent(true, Receipt::Read), "Hi, Seen"),
            (sent(true, Receipt::Hidden), "Hi"),
            (sent(false, Receipt::Read), "Hi"),
            (delivery(Delivery::Sending), "Hi, Sending..."),
            (
                delivery(Delivery::Failed("offline".to_owned())),
                "Hi, Failed to send.",
            ),
            (delivery(Delivery::Scheduled(ScheduledState::Waiting)), "Hi"),
        ] {
            assert_eq!(content_of(&row), state);
        }
    }

    #[test]
    fn a_translated_message_says_so() {
        let _english = locale_test_lock();
        let mut row = row_of("<p>Hello</p>");
        for (line, spoken) in [
            (
                TranslationLine::Translated {
                    language: Some("German".to_owned()),
                    showing_original: false,
                },
                "Hello, Translated from German",
            ),
            (
                TranslationLine::Offer {
                    language_code: "de".to_owned(),
                    language: "German".to_owned(),
                },
                "Hello",
            ),
        ] {
            row.translation = Some(line);
            assert_eq!(content_of(&row), spoken);
        }
    }

    #[test]
    fn a_message_that_the_organization_blocked_says_so() {
        let _english = locale_test_lock();
        let mut row = row_of("");
        row.own = false;
        row.policy_mark = Some(PolicyMark {
            rule: PolicyRule::Organization,
            blocked: true,
            reported: false,
            has_case: false,
        });
        assert_eq!(content_of(&row), tr("message_row.policy.blocked"));
    }

    #[test]
    fn a_loop_component_is_read_with_its_text() {
        let _english = locale_test_lock();
        let component = file("Loop component", FileKind::Loop);
        let text = row_of("<p>Agenda</p>").blocks;
        assert_eq!(
            file_words(&component, Some(&text)),
            "Loop component, Agenda"
        );
    }

    #[test]
    fn a_deleted_message_does_not_give_its_old_content() {
        let _english = locale_test_lock();
        let mut row = row_of("<p>Secret</p>");
        row.deleted = true;
        row.subject = Some("Secret".to_owned());
        row.reactions = vec![hearts()];
        assert_eq!(content_of(&row), "Message deleted");
        row.expired = true;
        assert_eq!(
            content_of(&row),
            "This post has been deleted because of a retention policy."
        );
    }

    #[test]
    fn a_reaction_button_names_who_reacted() {
        let _english = locale_test_lock();
        assert_eq!(reaction_label(&hearts()), "❤: 2, Jonas and Lea");
    }
}

use app_ui_kit::key_stops::with_key_stops;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::adaptive_card::{cards_text, cards_view};
use super::announcement_banner::announcement_banner;
use super::attachments::{
    FileActions, ImageActions, attachments_view, message_body_with_table_layouts, table_image_width,
};
use super::avatar::{bot_avatar, person_avatar, with_presence};
use super::bot_feedback::{feedback_buttons, feedback_form};
use super::call_card::{CallActions, call_card_row};
use super::composer::markdown::Place;
use super::email_post::{email_avatar, original_button, recipients_line};
use super::jumbo_emoji::jumbo_row;
use super::jump_highlight::{JumpHighlight, jump_news, jump_tint};
use super::link_preview::{link_preview_card, meeting_join_chip};
use super::message_actions::{MessageMenu, ReactionAdder, message_toolbar};
use super::message_appear::{Appear, appear};
use super::message_keys::{MessageKeys, content_with_keys};
use super::policy_dialog::open_policy_dialog;
use super::profile_card::{opens_profile_by_name, opens_profile_on_avatar};
use super::reaction_picker::PickHandler;
use super::reaction_pills::{ReactionControls, reaction_pills};
use super::reaction_proposal_pill::{ReactionPill, reaction_pill};
use super::scheduled_toolbar::{ScheduledMenu, scheduled_toolbar};
use super::spoken::{SpokenMarks, call_label, message_label};
use super::toolbar_placement::{HoverChange, TimelineBounds, ToolbarOverflow, placed_toolbar};
use super::translation_line::{TranslationActions, translation_line};
use super::widgets::{icon, symbol};
use crate::agents::{AgentRun, run_chip};
use crate::app_state::AppState;
use crate::card_state::BotIdentity;
use crate::chat_settings_actions::StatusIcons;
use crate::data::Directory;
use crate::i18n::tr;
use crate::importance::importance_label;
use crate::render::{Block, TableLayout, measure_table};
use crate::rows::{
    Corners, Delivery, MessageRow, Receipt, ScheduledState, Series, Skeleton, bubble_corners,
};
use crate::sidebar_model::deleted_preview;
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::layout::{COMFY_RUNWAY_WIDTH, ROW_PADDING};

pub type RowAction = Option<Box<dyn Fn(&mut App)>>;
pub type SharedRowAction = Option<std::rc::Rc<dyn Fn(&mut App)>>;

pub const BUBBLE_META_TAGS: [&str; 12] = [
    "message-bubble/0/meta",
    "message-bubble/1/meta",
    "message-bubble/2/meta",
    "message-bubble/3/meta",
    "message-bubble/4/meta",
    "message-bubble/5/meta",
    "message-bubble/6/meta",
    "message-bubble/7/meta",
    "message-bubble/8/meta",
    "message-bubble/9/meta",
    "message-bubble/10/meta",
    "message-bubble/11/meta",
];
pub const BUBBLE_TAGS: [&str; 12] = [
    "message-bubble/0",
    "message-bubble/1",
    "message-bubble/2",
    "message-bubble/3",
    "message-bubble/4",
    "message-bubble/5",
    "message-bubble/6",
    "message-bubble/7",
    "message-bubble/8",
    "message-bubble/9",
    "message-bubble/10",
    "message-bubble/11",
];
pub const BOT_NOTES_TAG: &str = "message-bot-notes";
pub const POLICY_LINE_TAG: &str = "message-policy-line";
pub const POLICY_LINK_TAG: &str = "message-policy-link";
pub const IMPORTANCE_LABEL_TAG: &str = "message-importance-label";
pub const SUBJECT_TAG: &str = "message-subject";
/// Teams draws the title of a post in a bubble larger than its text.
const BUBBLE_SUBJECT_SIZE: f32 = 18.;
pub const MENTION_MARK_TAG: &str = "message-mention-mark";
pub(super) const AVATAR_SIZE: f32 = 28.;
pub(super) const AVATAR_GAP: f32 = 8.;
const SERIES_START_GAP: f32 = 8.;
const SERIES_GAP: f32 = 2.;
const COMPACT_SERIES_START_GAP: f32 = 4.;
const COMPACT_SERIES_GAP: f32 = 1.;
const COMPACT_BUBBLE_PADDING_Y: f32 = 4.;
pub(super) const BODY_SIZE: f32 = 13.5;
const MAX_WIDTH_RATIO: f32 = 0.7;
/// A message with a table may take nearly the whole row before the table wraps, as in Teams.
const TABLE_WIDTH_RATIO: f32 = 0.9;
const NARROW_BUBBLE_WIDTH: f32 = 300.;
const BUBBLE_PADDING_Y: f32 = 8.;
const META_BOTTOM_INSET: f32 = 4.;
const META_RIGHT_INSET: f32 = 8.;
const META_SIZE: f32 = 11.;
const META_CHECK_SIZE: f32 = 15.;
const SAVED_MARK_SIZE: f32 = 12.;
pub const REMINDER_MARK_TAG: &str = "message-reminder-mark";
const FORWARDED_SIZE: f32 = 11.;
const MENTION_MARK_SIZE: f32 = 16.;
const MENTION_MARK_GAP: f32 = 6.;
/// Centres the mark on the first line of text, below the bubble's border and padding.
const MENTION_MARK_DROP: f32 = 2.8;
const IMPORTANCE_LABEL_SIZE: f32 = 12.;
const IMPORTANCE_LINE_HEIGHT: f32 = 16.;
const COMPACT_IMPORTANCE_LINE_HEIGHT: f32 = 14.;
pub(super) const BUBBLE_PADDING_X: f32 = 12.;
/// Advance of the no-break space that reserves the time's room: 489/2000 em in Google Sans Flex Regular at `BODY_SIZE`.
const TIME_ROOM_WIDTH: f32 = 3.3;
const PULSE_PERIOD: Duration = Duration::from_millis(1600);
const RECEIPT_FADE_PERIOD: Duration = Duration::from_millis(600);
const SKELETON_LINE_HEIGHT: f32 = 20.;
pub const SELECT_BOX_SIZE: f32 = 16.;
pub const SELECT_GAP: f32 = 12.;
const SELECT_CHECK_SIZE: f32 = 12.;
const SELECT_BOX_RADIUS: f32 = 4.;
const SELECT_BLOCKED_OPACITY: f32 = 0.4;
const SELECTED_TINT: f32 = 0.08;
pub fn select_box_selector(index: usize) -> String {
    format!("forward-check/{index}")
}

pub struct DeliveryActions {
    pub retry: RowAction,
    pub delete: RowAction,
    pub send_now: RowAction,
}

pub struct RowSelect {
    pub checked: bool,
    pub blocked: Option<String>,
    pub toggle: std::rc::Rc<dyn Fn(&mut App)>,
}

pub struct RowActions {
    pub keys: MessageKeys,
    pub select: Option<RowSelect>,
    pub bot: Option<BotIdentity>,
    pub delivery: DeliveryActions,
    pub reply: RowAction,
    pub open_context: Option<RightClickMenu>,
    pub right_press: RightPress,
    pub context_menu: Option<AnyElement>,
    pub hovered: Option<HoverChange>,
    pub menu: Option<MessageMenu>,
    pub scheduled_menu: Option<ScheduledMenu>,
    pub react: Option<PickHandler>,
    pub reaction_controls: Option<ReactionControls>,
    pub add_reaction: Option<ReactionAdder>,
    pub files: Option<FileActions>,
    /// The original of a post that came by email.
    pub email: Option<FileActions>,
    pub open_image: Option<ImageActions>,
    pub voice: Vec<AnyElement>,
    pub highlight: Option<JumpHighlight>,
    pub saved: bool,
    /// When a local reminder is set: the tooltip of its clock mark.
    pub reminder: Option<SharedString>,
    pub pinned: bool,
    /// Only for a post of a channel, which shows this itself.
    pub new_post: bool,
    /// A screen reader is running.
    pub read_aloud: bool,
    pub translation: Option<TranslationActions>,
    pub timeline: TimelineBounds,
    pub agent_run: Option<AgentRun>,
    pub call: CallActions,
    pub reaction_proposal: Option<ReactionPill>,
    pub undo_delete: SharedRowAction,
    pub compact: bool,
    pub status_icons: StatusIcons,
    pub appear: Option<Appear>,
    /// A line under the name of the author, above the bubble: "Replied in thread".
    pub under_author: Option<AnyElement>,
}

/// The menu of a right click. Without `always` it opens only on selected text, to copy it.
pub struct RightClickMenu {
    pub always: bool,
    pub open: OpenMessageContext,
}

/// The message a right press landed on. Where right-click acts on the release (see `on_right_click`),
/// it acts only over that same message, so moving off before releasing cancels it.
#[derive(Clone, Default)]
pub struct RightPress(Rc<RefCell<Option<String>>>);

impl RightPress {
    pub fn clear(&self) {
        self.0.borrow_mut().take();
    }

    fn arm(&self, key: &str) {
        *self.0.borrow_mut() = Some(key.to_owned());
    }

    fn clear_if(&self, key: &str) {
        let mut armed = self.0.borrow_mut();
        if armed.as_deref() == Some(key) {
            armed.take();
        }
    }

    fn take(&self) -> Option<String> {
        self.0.borrow_mut().take()
    }

    /// Any press drops an arm a lost release left behind: capture for presses inside the
    /// timeline (it runs before the pressed row arms itself), out for presses elsewhere.
    pub fn clear_on_any_press<E: InteractiveElement>(&self, element: E) -> E {
        let (inside, outside) = (self.clone(), self.clone());
        element
            .capture_any_mouse_down(move |_, _, _| inside.clear())
            .on_mouse_down_out(move |_, _, _| outside.clear())
    }
}

pub type OpenMessageContext = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>;

pub fn on_right_click<E: InteractiveElement>(
    element: E,
    key: &str,
    press: RightPress,
    open_context: Option<RightClickMenu>,
    reply: RowAction,
) -> E {
    let (menu, act): (bool, OpenMessageContext) = match (open_context, reply) {
        (Some(menu), _) if menu.always => (true, menu.open),
        (Some(menu), reply) => (
            false,
            Rc::new(move |position, window, cx| {
                let selected =
                    gpui_kit::base::TextSelection::selected_text_at(position, window, cx);
                if selected.is_some_and(|text| !text.trim().is_empty()) {
                    (menu.open)(position, window, cx);
                } else if let Some(reply) = &reply {
                    reply(cx);
                }
            }),
        ),
        (None, Some(reply)) => (false, Rc::new(move |_, _, cx| reply(cx))),
        (None, None) => return element,
    };
    // Teams on Windows opens the message menu on the release (the browser's contextmenu event); macOS and Linux
    // open context menus on the press. A reply acts on the release so moving off cancels it, except on macOS: a
    // Ctrl-click arrives as a right press but its release may come as a left one, which would leave the reply
    // armed and never fire, so macOS keeps replying on the press.
    let on_release = if menu {
        cfg!(windows)
    } else {
        !cfg!(target_os = "macos")
    };
    if !on_release {
        return element.on_mouse_down(MouseButton::Right, move |event, window, cx| {
            if menu {
                cx.stop_propagation();
            }
            act(event.position, window, cx)
        });
    }
    let (pressed, released, released_out) = (press.clone(), press.clone(), press);
    let (armed_key, own_key, out_key) = (key.to_owned(), key.to_owned(), key.to_owned());
    // Images and reaction pills stop the right press before it bubbles up here, so they
    // never arm the row. Stale arms are dropped by the timeline (RightPress::clear_on_any_press).
    element
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            if menu {
                cx.stop_propagation();
            }
            pressed.arm(&armed_key);
        })
        .on_mouse_up(MouseButton::Right, move |event, window, cx| {
            if released.take().as_deref() == Some(own_key.as_str()) {
                if menu {
                    cx.stop_propagation();
                }
                act(event.position, window, cx);
            }
        })
        .on_mouse_up_out(MouseButton::Right, move |_, _, _| {
            released_out.clear_if(&out_key)
        })
}

pub fn is_right_aligned(own: bool, compact: bool) -> bool {
    own && !compact
}

pub fn row_bubble_corners(own: bool, compact: bool, series: Series) -> Corners {
    bubble_corners(is_right_aligned(own, compact), series)
}

pub fn row_spacing(has_previous: bool, compact: bool) -> f32 {
    match (has_previous, compact) {
        (true, false) => SERIES_GAP,
        (true, true) => COMPACT_SERIES_GAP,
        (false, false) => SERIES_START_GAP,
        (false, true) => COMPACT_SERIES_START_GAP,
    }
}

pub fn bubble_padding_y(compact: bool) -> f32 {
    if compact {
        COMPACT_BUBBLE_PADDING_Y
    } else {
        BUBBLE_PADDING_Y
    }
}

pub const TOOLBAR_RIGHT_INSET: f32 = 0.;

fn separator_pill(label: &str, fill: Hsla, text_color: Hsla) -> Div {
    h_flex()
        .w_full()
        .justify_center()
        .mt(px(12.))
        .mb(px(6.))
        .child(
            div()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(12.))
                .bg(fill)
                .text_size(theme::text_caption())
                .text_color(text_color)
                .child(label.to_owned()),
        )
}

pub(super) fn day_separator(label: &str) -> Div {
    separator_pill(label, theme::row_hover(), theme::text_muted())
}

/// The "Last read" line: a line of the accent color across the conversation with the label in the
/// middle, as Teams draws it above the first message that was not read.
pub(super) fn new_marker() -> Div {
    let line = || div().flex_1().h(px(1.)).bg(theme::accent());
    h_flex()
        .w_full()
        .items_center()
        .gap(px(12.))
        .mt(px(12.))
        .mb(px(6.))
        .child(line())
        .child(
            div()
                .flex_none()
                .text_size(theme::text_caption())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(tr("message_row.last_read")),
        )
        .child(line())
}

/// What stands in place of a message that is gone.
pub(super) fn deleted_text(row: &MessageRow) -> String {
    if row.expired {
        tr("conversation.deleted_by_retention")
    } else {
        deleted_preview()
    }
}

pub(super) fn deleted_tombstone(row: &MessageRow, undo_delete: SharedRowAction) -> Div {
    let line =
        h_flex()
            .gap(px(8.))
            .items_baseline()
            .text_size(theme::text_label())
            .child(div().italic().text_color(theme::text_muted()).child(
                if undo_delete.is_some() {
                    tr("conversation.deleted_tombstone")
                } else {
                    deleted_text(row)
                },
            ));
    match undo_delete {
        Some(undo) => line.child(
            div()
                .id(ElementId::Name(format!("undo-delete-{}", row.key).into()))
                .cursor_pointer()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .hover(|link| link.underline())
                .child(tr("conversation.undo_delete"))
                .button_named(tr("conversation.undo_delete"))
                .on_press(move |_, _, cx| undo(cx)),
        ),
        None => line,
    }
}

fn bubble_max_width(
    row: &MessageRow,
    timeline: &TimelineBounds,
    reserved: f32,
    compact: bool,
    directory: &Directory,
    cx: &App,
) -> (Length, Vec<Option<TableLayout>>) {
    let has_table = row
        .blocks
        .iter()
        .any(|block| matches!(block, Block::Table { .. }));
    let Some(bounds) = timeline.get() else {
        let ratio = if has_table {
            TABLE_WIDTH_RATIO
        } else {
            MAX_WIDTH_RATIO
        };
        return (relative(ratio).into(), Vec::new());
    };
    let mut table_layouts = Vec::new();
    let mut table_width: Option<f32> = None;
    if has_table {
        let image_width = |url: &str| {
            table_image_width(
                url,
                &row.images,
                &row.local_images,
                &row.sent_previews,
                directory,
            )
        };
        table_layouts = row
            .blocks
            .iter()
            .map(|block| match block {
                Block::Table { header, rows } => {
                    let layout = measure_table(*header, rows, cx, &image_width);
                    let preferred = layout.preferred_width();
                    table_width = Some(table_width.map_or(preferred, |max| max.max(preferred)));
                    Some(layout)
                }
                _ => None,
            })
            .collect();
    }
    let runway = runway_width(f32::from(bounds.size.width), compact);
    let row_width = (runway - 2. * ROW_PADDING - reserved).max(0.);
    let mut width = row_width * MAX_WIDTH_RATIO;
    if let Some(table_width) = table_width {
        // A table may widen its bubble up to 90% of the row, as far as its columns need.
        let wanted = table_width + 2. * BUBBLE_PADDING_X + 2.;
        width = width.max(wanted.min(row_width * TABLE_WIDTH_RATIO));
    }
    let bubble_width = width.max(row_width.min(NARROW_BUBBLE_WIDTH));
    let mark_width = if row.mentions_me {
        MENTION_MARK_GAP + MENTION_MARK_SIZE
    } else {
        0.
    };
    (
        px((bubble_width + mark_width).min(row_width)).into(),
        table_layouts,
    )
}

pub fn runway_width(timeline_width: f32, compact: bool) -> f32 {
    if compact {
        timeline_width
    } else {
        timeline_width.min(COMFY_RUNWAY_WIDTH)
    }
}

fn bubble(
    row: &MessageRow,
    index: usize,
    own: bool,
    directory: &Directory,
    table_layouts: &[Option<TableLayout>],
    mut extras: BubbleExtras,
    cx: &App,
) -> Stateful<Div> {
    let right_aligned = is_right_aligned(own, extras.compact);
    let corners = row_bubble_corners(own, extras.compact, row.series);
    let jumbo = row.jumbo.as_deref().filter(|_| {
        !row.deleted && matches!(row.delivery, Delivery::Delivered | Delivery::Sending)
    });
    let mut element = div()
        .id(ElementId::Name(format!("bubble-{}", row.key).into()))
        .when_some(extras.hover.clone(), |element, hover| {
            element.on_hover(move |is_hovered, _, cx| hover(*is_hovered, cx))
        })
        .relative()
        .max_w_full()
        .when_some(BUBBLE_TAGS.get(index).copied(), |element, tag| {
            element.debug_selector(|| tag.into())
        })
        .when(jumbo.is_none(), |element| {
            rounded(element, corners)
                .px(px(BUBBLE_PADDING_X))
                .py(px(bubble_padding_y(extras.compact)))
        })
        .text_size(px(BODY_SIZE))
        .line_height(relative(1.45));
    if row.deleted {
        return element
            .border_1()
            .border_color(theme::border_strong())
            .py(px(6.))
            .child(deleted_tombstone(row, extras.undo_delete))
            .children(super::cross_post::cross_post_failure(row));
    }
    let failed = matches!(row.delivery, Delivery::Failed(_));
    let scheduled = matches!(row.delivery, Delivery::Scheduled(_));
    element = element
        .when(!scheduled && jumbo.is_none(), |bubble| {
            bubble
                .bg(if own && !failed {
                    theme::bubble_own()
                } else {
                    theme::bubble_other()
                })
                .contrast_outline()
        })
        .when(failed, |bubble| {
            bubble.border_1().border_color(theme::red())
        })
        .when(row.mentions_me, |bubble| {
            bubble.border_1().border_color(theme::red_soft())
        })
        .when(scheduled, |bubble| {
            bubble.border_1().border_color(
                if row.delivery == Delivery::Scheduled(ScheduledState::DeliveryFailed) {
                    theme::red()
                } else {
                    theme::accent()
                },
            )
        });
    element = element.when_some(extras.highlight, |bubble, highlight| {
        bubble.child(jump_tint(rounded(div(), corners), highlight, cx))
    });
    let has_reactions = !row.reactions.is_empty();
    let saved = extras.saved;
    let reminder = extras.reminder.as_ref();
    let mut content = v_flex().gap(px(6.));
    content = content.children(row.policy_mark.map(|mark| policy_line(row, mark)));
    content = content.children(
        row.bot_notes
            .as_ref()
            .and_then(|notes| bot_notes_line(&row.key, notes)),
    );
    content = content.children(recipients_line(row));
    content = content.children(super::cross_post::cross_post_line(row));
    content = content.children(super::cross_post::cross_post_failure(row));
    content = content.children(importance_header(row.importance, extras.compact));
    content = content.children(
        row.banner
            .as_ref()
            .filter(|_| !row.deleted)
            .map(|banner| announcement_banner(banner, directory)),
    );
    content = content.children(
        row.subject
            .clone()
            .filter(|_| !row.deleted)
            .map(|subject| subject_heading(subject, BUBBLE_SUBJECT_SIZE)),
    );
    if row.forwarded {
        content = content.child(forwarded_header());
    }
    let attachments = attachments_view(
        &row.blocks,
        &row.images,
        &row.local_images,
        &row.sent_previews,
        &row.files,
        &format!("message-{}", row.key),
        directory,
        extras.files.as_ref(),
        extras.open_image.as_ref(),
    );
    let cards = cards_view(
        &row.adaptive_cards,
        &row.conversation_id,
        &row.key,
        extras
            .open_image
            .as_ref()
            .and_then(|actions| actions.share.clone()),
        cx,
    );
    let original = original_button(row, extras.email.as_ref());
    let trailing_content = attachments.is_some()
        || original.is_some()
        || !extras.voice.is_empty()
        || row.meeting_link.is_some()
        || row.link_preview.is_some()
        || feedback_form(row).is_some()
        || !cards.is_empty();
    let trailing_room = (!has_reactions
        && !trailing_content
        && jumbo.is_none()
        && row.blocks.last().is_some_and(Block::has_trailing_inline))
    .then(|| meta_room(row, own, saved, reminder.is_some()));
    let meta_inline = has_text(row) && trailing_room.is_some();
    // The trailing room sits at the logical end of the text, which is the visual left of a right-to-left
    // line, so the time goes to the bottom left there instead of over the first letters.
    let meta_left = meta_inline && row.blocks.last().is_some_and(Block::ends_rtl) != mirrored();
    if let Some(jumbo) = jumbo {
        content = content.child(jumbo_row(&row.key, jumbo, right_aligned, directory, cx));
    } else if has_text(row) {
        content = content.children(message_body_with_table_layouts(
            &row.blocks,
            &row.images,
            &row.local_images,
            &row.sent_previews,
            &format!("message-{}", row.key),
            own,
            trailing_room,
            table_layouts,
            directory,
            extras.open_image.as_ref(),
            cx,
        ));
    }
    content = content.children(attachments);
    content = content.children(std::mem::take(&mut extras.voice));
    content = content.children(
        row.meeting_link
            .clone()
            .map(|url| meeting_join_chip(format!("message-{}-join", row.key), url)),
    );
    content = content.children(row.link_preview.as_ref().map(|preview| {
        link_preview_card(
            preview,
            format!("message-{}-link", row.key),
            directory,
            false,
            None,
        )
    }));
    content = content.children(cards);
    content = content.children(original);
    let feedback = feedback_buttons(row, cx);
    if has_reactions {
        content = content.children(feedback);
        let pills = reaction_pills(
            &row.reactions,
            own,
            directory,
            extras.react.clone(),
            extras.controls.as_ref(),
        );
        content = content.child(
            h_flex()
                .gap(px(8.))
                .items_end()
                .when(jumbo.is_some() && right_aligned, |line| line.justify_end())
                .child(if jumbo.is_some() {
                    pills
                } else {
                    pills.flex_auto()
                })
                .child(shifted_right(
                    h_flex()
                        .flex_none()
                        .mb(px(META_BOTTOM_INSET - bubble_padding_y(extras.compact)))
                        .child(bubble_meta(
                            row,
                            index,
                            own,
                            saved,
                            reminder,
                            extras.status_icons,
                        )),
                    jumbo.is_some(),
                )),
        );
    } else if !meta_inline {
        content = content.child(shifted_right(
            h_flex()
                .gap(px(8.))
                .justify_end()
                .children(feedback.map(|feedback| {
                    div()
                        .flex_1()
                        .relative()
                        .left(px(meta_right_shift(jumbo.is_some()).min(0.)))
                        .child(feedback)
                }))
                .child(bubble_meta(
                    row,
                    index,
                    own,
                    saved,
                    reminder,
                    extras.status_icons,
                )),
            jumbo.is_some(),
        ));
    }
    element = element.child(content);
    if meta_inline {
        let placed = div().absolute().bottom(px(META_BOTTOM_INSET));
        let placed = if meta_left {
            placed.left(px(META_RIGHT_INSET))
        } else {
            placed.right(px(META_RIGHT_INSET))
        };
        element = element.child(placed.child(bubble_meta(
            row,
            index,
            own,
            saved,
            reminder,
            extras.status_icons,
        )));
    }
    let toolbar_overflow = if right_aligned {
        ToolbarOverflow::Left
    } else {
        ToolbarOverflow::Right
    };
    if let Some(menu) = extras.menu {
        element = element.child(placed_toolbar(
            message_toolbar(menu, cx),
            extras.timeline.clone(),
            TOOLBAR_RIGHT_INSET,
            toolbar_overflow,
        ));
    }
    if let Some(menu) = extras.scheduled_menu {
        element = element.child(placed_toolbar(
            scheduled_toolbar(menu),
            extras.timeline.clone(),
            TOOLBAR_RIGHT_INSET,
            toolbar_overflow,
        ));
    }
    element
}

#[derive(Default)]
struct BubbleExtras {
    hover: Option<HoverChange>,
    menu: Option<MessageMenu>,
    scheduled_menu: Option<ScheduledMenu>,
    react: Option<PickHandler>,
    controls: Option<ReactionControls>,
    files: Option<FileActions>,
    email: Option<FileActions>,
    open_image: Option<ImageActions>,
    voice: Vec<AnyElement>,
    saved: bool,
    reminder: Option<SharedString>,
    translation: Option<TranslationActions>,
    timeline: TimelineBounds,
    agent_run: Option<AgentRun>,
    reaction_proposal: Option<ReactionPill>,
    undo_delete: SharedRowAction,
    compact: bool,
    highlight: Option<JumpHighlight>,
    status_icons: StatusIcons,
    under_author: Option<AnyElement>,
}

fn agent_chip(run: Option<AgentRun>) -> Option<Div> {
    run.map(|run| {
        div()
            .max_w_full()
            .py(px(2.))
            .child(run_chip(&run, theme::row_hover()))
    })
}

/// Above the text: only you see it, AI wrote it, how sensitive it is.
pub(super) fn bot_notes_line(key: &str, notes: &teams_core::BotNotes) -> Option<Div> {
    if !notes.ai && !notes.only_me && notes.sensitivity.is_none() {
        return None;
    }
    let label = |name: &str, text: String, hint: Option<String>| {
        div()
            .id(ElementId::Name(format!("{key}-{name}").into()))
            .px(px(6.))
            .rounded(px(4.))
            .bg(theme::row_hover())
            .child(text)
            .when_some(hint, |label, hint| {
                label.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(window, cx)
                })
            })
    };
    Some(
        h_flex()
            .debug_selector(|| BOT_NOTES_TAG.into())
            .flex_wrap()
            .gap(px(6.))
            .text_size(theme::text_caption())
            .text_color(theme::text_muted())
            .when(notes.only_me, |line| line.child(tr("message_row.only_you")))
            .when(notes.ai, |line| {
                line.child(label(
                    "ai",
                    tr("composer.rewrite.ai_generated"),
                    Some(tr("composer.rewrite.disclaimer")),
                ))
            })
            .children(notes.sensitivity.as_ref().map(|sensitivity| {
                label(
                    "sensitivity",
                    sensitivity.title.clone(),
                    sensitivity.description.clone(),
                )
            })),
    )
}

/// Above the text, or in place of it: which rule stopped the message or warns about it.
pub(super) fn policy_line(row: &MessageRow, mark: teams_core::PolicyMark) -> Div {
    let (key, own) = (&row.key, row.own);
    let asks = own && mark.has_case && !mark.reported;
    let asks = asks && mark.rule == teams_core::PolicyRule::Organization;
    let ids = (row.conversation_id.clone(), row.key.clone());
    let (text, link_text, link) = policy_texts(mark, own);
    let symbol = if mark.blocked {
        IconName::Ban
    } else {
        IconName::TriangleAlert
    };
    let color = if own || mark.rule != teams_core::PolicyRule::Organization {
        theme::red_soft()
    } else {
        theme::text_muted()
    };
    h_flex()
        .debug_selector(|| POLICY_LINE_TAG.into())
        .items_start()
        .gap(px(6.))
        .text_size(theme::text_label())
        .text_color(color)
        .child(
            div()
                .flex_none()
                .pt(px(3.))
                .child(self::icon(symbol, 14., color)),
        )
        .child(
            h_flex()
                .min_w_0()
                .flex_wrap()
                .gap_x(px(6.))
                .child(tr(text))
                .children(link_text.map(|link_text| {
                    let link_text = if asks {
                        "message_row.policy.what_can_i_do"
                    } else {
                        link_text
                    };
                    div()
                        .debug_selector(|| POLICY_LINK_TAG.into())
                        .id(ElementId::Name(format!("{key}-policy").into()))
                        .cursor_pointer()
                        .text_color(theme::accent_text())
                        .hover(|link| link.underline())
                        .child(tr(link_text))
                        .button_named(tr(link_text))
                        .on_press(move |_, window, cx| {
                            cx.stop_propagation();
                            if asks {
                                let (conversation, message) = ids.clone();
                                open_policy_dialog(conversation, message, link, window, cx);
                            } else {
                                app_ui_kit::render::hooks::open_link(link, cx);
                            }
                        })
                })),
        )
}

/// The text, and the words and address of its link.
pub(super) fn policy_texts(
    mark: teams_core::PolicyMark,
    own: bool,
) -> (&'static str, Option<&'static str>, &'static str) {
    use teams_core::PolicyRule;
    const LEARN_MORE: Option<&str> = Some("message_row.policy.learn_more");
    const FILES_AND_LINKS: &str = "https://go.microsoft.com/fwlink/?linkid=2293545";
    const DLP: &str = "https://go.microsoft.com/fwlink/?LinkId=2132837";
    match mark.rule {
        PolicyRule::HarmfulContent => (
            "message_row.policy.harmful_content",
            LEARN_MORE,
            "https://aka.ms/AAinvpp",
        ),
        PolicyRule::FileType => ("message_row.policy.file_type", LEARN_MORE, FILES_AND_LINKS),
        PolicyRule::HarmfulLink => (
            "message_row.policy.harmful_link",
            LEARN_MORE,
            FILES_AND_LINKS,
        ),
        PolicyRule::Phishing => (
            "message_row.policy.phishing",
            Some("message_row.policy.phishing_help"),
            "https://support.microsoft.com/en-us/teams/chat/phishing-content-detection-microsoft-teams",
        ),
        PolicyRule::Organization if !own => (
            "message_row.policy.blocked",
            Some("message_row.policy.what_is_this"),
            DLP,
        ),
        PolicyRule::Organization => match (mark.blocked, mark.reported) {
            (true, false) => ("message_row.policy.own_blocked", LEARN_MORE, DLP),
            (true, true) => ("message_row.policy.own_blocked_reported", None, DLP),
            (false, false) => ("message_row.policy.own_flagged", LEARN_MORE, DLP),
            (false, true) => ("message_row.policy.own_flagged_reported", None, DLP),
        },
    }
}

/// Teams: bold "Important!" / "Urgent!" in capitals above the message text.
pub(super) fn importance_header(
    importance: store::MessageImportance,
    compact: bool,
) -> Option<Div> {
    let label = importance_label(importance)?;
    Some(
        div()
            .debug_selector(|| IMPORTANCE_LABEL_TAG.into())
            .text_size(px(IMPORTANCE_LABEL_SIZE))
            .line_height(px(if compact {
                COMPACT_IMPORTANCE_LINE_HEIGHT
            } else {
                IMPORTANCE_LINE_HEIGHT
            }))
            .font_weight(FontWeight::BOLD)
            .text_color(theme::red())
            .child(label),
    )
}

/// The title of a channel post, bold above its text.
pub(super) fn subject_heading(subject: String, size: f32) -> Div {
    div()
        .debug_selector(|| SUBJECT_TAG.into())
        .text_size(px(size))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::text())
        .child(subject)
}

/// Teams: a red @ beside a message that mentions the signed-in user.
pub(super) fn mention_mark() -> Div {
    div()
        .debug_selector(|| MENTION_MARK_TAG.into())
        .flex_none()
        .child(symbol(
            "alternate_email",
            MENTION_MARK_SIZE,
            theme::red_soft(),
        ))
}

fn with_mention_mark(bubble: Stateful<Div>, row: &MessageRow, compact: bool) -> AnyElement {
    if !row.mentions_me {
        return bubble.into_any_element();
    }
    h_flex()
        .max_w_full()
        .items_start()
        .gap(px(MENTION_MARK_GAP))
        .child(div().min_w_0().child(bubble))
        .child(mention_mark().mt(px(bubble_padding_y(compact) + MENTION_MARK_DROP)))
        .into_any_element()
}

pub(super) fn forwarded_header() -> Div {
    h_flex()
        .gap(px(4.))
        .items_center()
        .text_size(px(FORWARDED_SIZE))
        .text_color(theme::text_muted())
        .child(icon(IconName::Forward, FORWARDED_SIZE, theme::text_muted()))
        .child(tr("message_row.forwarded"))
}

/// Every time and tick ends `META_RIGHT_INSET` from the bubble edge, inside a padded bubble or under a big emoji.
fn meta_right_shift(jumbo: bool) -> f32 {
    if jumbo {
        META_RIGHT_INSET
    } else {
        META_RIGHT_INSET - BUBBLE_PADDING_X
    }
}

/// A negative margin drops the whole row from taffy's max-content width, so the meta moves into the padding by offset.
fn shifted_right(meta: Div, jumbo: bool) -> Div {
    let shift = meta_right_shift(jumbo);
    if shift < 0. {
        let into_padding = shift.abs();
        meta.relative().left(px(into_padding))
    } else {
        meta.mr(px(shift))
    }
}

/// Teams: an alarm clock beside the time of a message with a reminder; hovering shows when it is due.
pub(super) fn reminder_mark(
    key: &str,
    label: SharedString,
    size: f32,
    color: Hsla,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(format!("{key}-reminder").into()))
        .debug_selector(|| REMINDER_MARK_TAG.into())
        .child(symbol("alarm", size, color))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
        })
}

fn bubble_meta(
    row: &MessageRow,
    index: usize,
    own: bool,
    saved: bool,
    reminder: Option<&SharedString>,
    status_icons: StatusIcons,
) -> Div {
    let tint = if own {
        theme::own_meta()
    } else {
        theme::text_muted()
    };
    h_flex()
        .when_some(BUBBLE_META_TAGS.get(index).copied(), |meta, tag| {
            meta.debug_selector(|| tag.into())
        })
        .gap(px(4.))
        .items_center()
        .text_size(px(META_SIZE))
        .line_height(px(14.))
        .italic()
        .text_color(tint)
        .when(row.edited, |meta| meta.child(tr("message_row.edited")))
        .when(saved, |meta| {
            meta.child(icon(
                IconName::Bookmark,
                SAVED_MARK_SIZE,
                theme::accent_text(),
            ))
        })
        .when_some(reminder.cloned(), |meta, label| {
            meta.child(reminder_mark(
                &row.key,
                label,
                SAVED_MARK_SIZE + 1.,
                theme::accent_text(),
            ))
        })
        .child(time_with_day(row))
        .when(own && row.delivery == Delivery::Sending, |meta| {
            meta.child(symbol("schedule", META_CHECK_SIZE, tint))
        })
        .when(matches!(row.delivery, Delivery::Scheduled(_)), |meta| {
            meta.child(symbol("schedule", META_SIZE + 3., tint))
        })
        .when(own && row.delivery == Delivery::Delivered, |meta| {
            let Some(check) = receipt_icon(row, status_icons, tint) else {
                return meta;
            };
            let holder = div()
                .id(ElementId::Name(format!("{}-receipt", row.key).into()))
                .child(check);
            meta.child(match row.receipt_label.clone() {
                Some(label) => holder.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                }),
                None => holder,
            })
        })
}

const PULSE_FPS: f32 = 12.;

fn pulse<E: IntoElement + Styled + 'static>(id: &'static str, element: E) -> AnimationElement<E> {
    element.with_animation(
        id,
        Animation::new(PULSE_PERIOD)
            .repeat_synced()
            .with_max_fps(PULSE_FPS)
            .with_easing(pulsating_between(0.35, 1.)),
        |element, opacity| element.opacity(opacity),
    )
}

fn rounded<E: Styled>(element: E, corners: Corners) -> E {
    element
        .rounded_tl(px(corners.top_left))
        .rounded_tr(px(corners.top_right))
        .rounded_br(px(corners.bottom_right))
        .rounded_bl(px(corners.bottom_left))
}

fn receipt_symbol(receipt: Receipt, status_icons: StatusIcons) -> Option<&'static str> {
    match receipt {
        Receipt::Hidden => None,
        Receipt::Sent => Some(status_icons.sent_symbol()),
        Receipt::Read | Receipt::ReadLive => Some(status_icons.seen_symbol()),
    }
}

fn receipt_icon(row: &MessageRow, status_icons: StatusIcons, tint: Hsla) -> Option<AnyElement> {
    let name = receipt_symbol(row.receipt, status_icons)?;
    let tint = match row.receipt {
        Receipt::Read | Receipt::ReadLive => theme::own_read(),
        Receipt::Hidden | Receipt::Sent => tint,
    };
    let icon = symbol(name, META_CHECK_SIZE, tint);
    Some(match row.receipt {
        Receipt::ReadLive => receipt_fade_in(&row.key, div().child(icon)).into_any_element(),
        _ => icon.into_any_element(),
    })
}

fn receipt_fade_in(message_key: &str, check: Div) -> AnimationElement<Div> {
    check.with_animation(
        SharedString::from(format!("receipt-fade/{message_key}")),
        Animation::new(RECEIPT_FADE_PERIOD).with_easing(ease_in_out),
        |check, delta| check.opacity(0.25 + 0.75 * delta),
    )
}

pub fn render_skeleton_row(skeleton: &Skeleton, index: usize, compact: bool) -> AnyElement {
    let right_aligned = is_right_aligned(skeleton.own, compact);
    let corners = row_bubble_corners(skeleton.own, compact, Default::default());
    let height = 14. + SKELETON_LINE_HEIGHT * f32::from(skeleton.lines);
    let shape = div()
        .w(relative(skeleton.width_ratio))
        .h(px(height))
        .rounded_tl(px(corners.top_left))
        .rounded_tr(px(corners.top_right))
        .rounded_br(px(corners.bottom_right))
        .rounded_bl(px(corners.bottom_left))
        .bg(if skeleton.own {
            theme::bubble_own().opacity(0.55)
        } else {
            theme::bubble_other()
        });
    let line = h_flex()
        .w_full()
        .when(right_aligned, |line| line.justify_end())
        .when(!right_aligned, |line| {
            line.gap(px(AVATAR_GAP)).child(
                div()
                    .size(px(AVATAR_SIZE))
                    .flex_none()
                    .rounded_full()
                    .bg(theme::bubble_other()),
            )
        })
        .child(shape);
    div()
        .id(ElementId::Name(format!("row-{index}").into()))
        .w_full()
        .px(px(ROW_PADDING))
        .pt(px(row_spacing(false, compact)))
        .child(pulse("skeleton", line))
        .into_any_element()
}

fn meta_room(row: &MessageRow, own: bool, saved: bool, reminder: bool) -> usize {
    let time_width: f32 = (time_with_day(row).chars())
        .map(|letter| if letter.is_ascii() { 6. } else { META_SIZE })
        .sum();
    let mut width = 12. + time_width;
    if saved {
        width += SAVED_MARK_SIZE + 4.;
    }
    if reminder {
        width += SAVED_MARK_SIZE + 5.;
    }
    if row.edited {
        width += 56.;
    }
    if own {
        width += META_CHECK_SIZE + 4.;
    }
    (width / TIME_ROOM_WIDTH).ceil() as usize
}

pub(super) fn has_text(row: &MessageRow) -> bool {
    !row.blocks.is_empty()
        || (row.images.is_empty()
            && row.local_images.is_empty()
            && row.files.is_empty()
            && row.adaptive_cards.is_empty())
}

fn delivery_link(key: &str, name: &str, label: String, action: RowAction) -> Stateful<Div> {
    div()
        .id(ElementId::Name(format!("{name}-{key}").into()))
        .cursor_pointer()
        .text_color(theme::red_tint())
        .underline()
        .button_named(label.clone())
        .child(label)
        .when_some(action, |link, action| {
            link.on_press(move |_, _, cx| action(cx))
        })
}

pub(super) fn delivery_note(row: &MessageRow, delivery: DeliveryActions) -> Option<AnyElement> {
    let DeliveryActions {
        retry,
        delete,
        send_now,
    } = delivery;
    let note = |text: String| {
        h_flex()
            .gap(px(4.))
            .text_size(theme::text_caption())
            .text_color(theme::red_soft())
            .child(text)
    };
    match &row.delivery {
        Delivery::Delivered | Delivery::Sending | Delivery::Scheduled(ScheduledState::Waiting) => {
            None
        }
        Delivery::Failed(_) => Some(
            note(tr("message_row.send_failed"))
                .child(delivery_link(&row.key, "retry", tr("common.retry"), retry))
                .child(delivery_link(
                    &row.key,
                    "delete",
                    tr("common.delete"),
                    delete,
                ))
                .into_any_element(),
        ),
        Delivery::Scheduled(ScheduledState::DeliveryFailed) => Some(
            note(tr("message_row.scheduled_failed"))
                .child(delivery_link(
                    &row.key,
                    "send-now",
                    tr("message_row.send_now"),
                    send_now,
                ))
                .child(delivery_link(
                    &row.key,
                    "delete",
                    tr("common.delete"),
                    delete,
                ))
                .into_any_element(),
        ),
        Delivery::Scheduled(ScheduledState::ChangeFailed) => Some(
            note(tr("message_row.scheduled_change_failed"))
                .child(delivery_link(&row.key, "retry", tr("common.retry"), retry))
                .into_any_element(),
        ),
    }
}

fn display_author(row: &MessageRow, directory: &Directory) -> String {
    if row.own
        && (row.delivery != Delivery::Delivered
            || row.author.is_empty()
            || row.author == crate::rows::unknown_author())
        && let Some(me) = &directory.me
    {
        return me.display_name.clone();
    }
    row.author.clone()
}

/// The time inside the bubble. The first message of a group from a past day names its day too.
fn time_with_day(row: &MessageRow) -> String {
    match row.group_day.as_ref().filter(|_| !row.series.has_prev) {
        Some(day) => format!("{day} {}", row.time),
        None => row.time.clone(),
    }
}

/// Not the position in the list: a new message moves the others, and a screen reader's press goes
/// to the element with this id.
pub(super) fn row_id(key: &str) -> ElementId {
    ElementId::Name(format!("row-{key}").into())
}

fn spoken_label(
    row: &MessageRow,
    actions: &RowActions,
    directory: &Directory,
    cx: &App,
) -> Option<String> {
    if !actions.read_aloud {
        return None;
    }
    let author = shown_author(row, actions.bot.as_ref(), directory);
    let marks = SpokenMarks {
        saved: actions.saved,
        pinned: actions.pinned,
        new_post: actions.new_post,
        reminder: actions.reminder.as_ref().map(ToString::to_string),
    };
    Some(message_label(
        row,
        &author,
        time_with_day(row),
        marks,
        cards_text(&row.adaptive_cards, &row.conversation_id, &row.key, cx),
        directory,
    ))
}

fn shown_author(row: &MessageRow, bot: Option<&BotIdentity>, directory: &Directory) -> String {
    bot.map_or_else(|| display_author(row, directory), |bot| bot.name.clone())
}

fn left_row(
    row: &MessageRow,
    index: usize,
    app: &Entity<AppState>,
    bot: Option<&BotIdentity>,
    delivery: DeliveryActions,
    mut extras: BubbleExtras,
    cx: &App,
) -> Div {
    let directory = &app.read(cx).directory;
    let own = row.own;
    let translation = extras.translation.take();
    let agent_run = extras.agent_run.take();
    let reaction_proposal = extras.reaction_proposal.take();
    let under_author = extras.under_author.take();
    let first = !row.series.has_prev;
    let author = shown_author(row, bot, directory);
    let profile_user = row.sender_id.as_deref().filter(|_| bot.is_none());
    let (max_width, table_layouts) = bubble_max_width(
        row,
        &extras.timeline,
        AVATAR_SIZE + AVATAR_GAP,
        extras.compact,
        directory,
        cx,
    );
    let mut column = v_flex()
        .gap(px(if extras.compact { 1. } else { 2. }))
        .flex_1()
        .min_w_0()
        .max_w(max_width)
        .items_start();
    if first {
        column = column.child(
            h_flex().gap(px(8.)).items_baseline().pl(px(2.)).child(
                opens_profile_by_name(
                    div().id(ElementId::Name(format!("author-{}", row.key).into())),
                    &author,
                    profile_user,
                )
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(author.clone()),
            ),
        );
    }
    column = column.children(under_author);
    let compact = extras.compact;
    let bubble = bubble(row, index, own, directory, &table_layouts, extras, cx);
    column = column.child(with_mention_mark(bubble, row, compact));
    column = column.children(agent_chip(agent_run));
    column = column.children(reaction_proposal.map(|pill| reaction_pill(pill, &row.key)));
    column = column.children(translation_line(row, translation.as_ref()));
    if let Some(note) = delivery_note(row, delivery) {
        column = column.child(note);
    }
    let lead = if let Some(bot) = bot.filter(|bot| first && bot.icon_url.is_some()) {
        bot_avatar(directory, row.avatar_id().as_deref(), bot, AVATAR_SIZE)
    } else if let Some(avatar) = email_avatar(row, AVATAR_SIZE).filter(|_| first) {
        avatar
    } else if first {
        let avatar = person_avatar(directory, row.avatar_id().as_deref(), &author, AVATAR_SIZE);
        match row.sender_id.as_deref() {
            Some(sender_id) => with_presence(
                avatar,
                directory.badge_presence_of(sender_id),
                AVATAR_SIZE,
                theme::surface(),
            )
            .into_any_element(),
            None => avatar,
        }
    } else {
        div().size(px(AVATAR_SIZE)).into_any_element()
    };
    h_flex()
        .w_full()
        .gap(px(AVATAR_GAP))
        .items_start()
        .child(
            opens_profile_on_avatar(
                div().id(ElementId::Name(format!("author-avatar-{index}").into())),
                app,
                profile_user.filter(|_| first),
            )
            .w(px(AVATAR_SIZE))
            .flex_none()
            .child(lead),
        )
        .child(column)
}

fn own_row(
    row: &MessageRow,
    index: usize,
    directory: &Directory,
    delivery: DeliveryActions,
    mut extras: BubbleExtras,
    cx: &App,
) -> Div {
    let translation = extras.translation.take();
    let agent_run = extras.agent_run.take();
    let reaction_proposal = extras.reaction_proposal.take();
    let under_author = extras.under_author.take();
    let mut column = v_flex().w_full().items_end().gap(px(2.));
    column = column.children(under_author);
    let (max_width, table_layouts) =
        bubble_max_width(row, &extras.timeline, 0., extras.compact, directory, cx);
    column = column.child(h_flex().w_full().justify_end().child(
        div().min_w_0().max_w(max_width).child(bubble(
            row,
            index,
            true,
            directory,
            &table_layouts,
            extras,
            cx,
        )),
    ));
    column = column.children(agent_chip(agent_run));
    column = column.children(reaction_proposal.map(|pill| reaction_pill(pill, &row.key)));
    column = column.children(translation_line(row, translation.as_ref()));
    if let Some(note) = delivery_note(row, delivery) {
        column = column.child(note);
    }
    column
}

pub fn render_message_row(
    row: &MessageRow,
    index: usize,
    actions: RowActions,
    app: &Entity<AppState>,
    cx: &App,
) -> AnyElement {
    with_key_stops(actions.keys.is_inside(), || {
        message_row(row, index, actions, app, cx)
    })
}

fn message_row(
    row: &MessageRow,
    index: usize,
    actions: RowActions,
    app: &Entity<AppState>,
    cx: &App,
) -> AnyElement {
    let directory = &app.read(cx).directory;
    if let Some(call) = &row.call {
        let selecting = actions.select.is_some();
        let spoken = actions.read_aloud.then(|| call_label(row, call));
        let news = jump_news(actions.highlight.as_ref(), spoken.as_deref());
        return div()
            .w_full()
            .when(selecting, |line| line.pl(px(SELECT_BOX_SIZE + SELECT_GAP)))
            .children(news)
            .child(call_card_row(
                row,
                call,
                directory,
                actions.call,
                actions.keys,
            ))
            .into_any_element();
    }
    let spoken = spoken_label(row, &actions, directory, cx);
    let RowActions {
        mut keys,
        select,
        bot,
        delivery,
        reply,
        open_context,
        right_press,
        context_menu,
        hovered,
        menu,
        scheduled_menu,
        react,
        reaction_controls,
        add_reaction: _,
        files,
        email,
        open_image,
        voice,
        highlight,
        saved,
        reminder,
        translation,
        timeline,
        agent_run,
        call: _,
        pinned: _,
        new_post: _,
        read_aloud: _,
        reaction_proposal,
        undo_delete,
        compact,
        status_icons,
        appear: entering,
        under_author,
    } = actions;
    let highlighted = highlight.is_some();
    let news = jump_news(highlight.as_ref(), spoken.as_deref());
    let extras = BubbleExtras {
        hover: hovered,
        menu,
        scheduled_menu,
        react,
        controls: reaction_controls,
        files,
        email,
        open_image,
        voice,
        saved,
        reminder,
        translation,
        timeline,
        agent_run,
        reaction_proposal,
        undo_delete,
        compact,
        highlight,
        status_icons,
        under_author,
    };
    let right_aligned = is_right_aligned(row.own, compact);
    let spacing = px(row_spacing(row.series.has_prev, compact));
    let mut container = v_flex().w_full().px(px(ROW_PADDING));
    if let Some(day) = &row.day_header {
        container = container.child(day_separator(day));
    }
    if row.new_marker {
        container = container.child(new_marker());
    }
    let body = if right_aligned {
        own_row(row, index, directory, delivery, extras, cx)
    } else {
        left_row(row, index, app, bot.as_ref(), delivery, extras, cx)
    };
    let checked = select.as_ref().is_some_and(|select| select.checked);
    let body = match select {
        Some(select) => selectable_body(select, index, body).into_any_element(),
        None => body.into_any_element(),
    };
    let body = content_with_keys(keys.inside.take(), body);
    let container = container.child(
        div()
            .id(row_id(&row.key))
            .role(Role::ListItem)
            .when_some(spoken, |element, spoken| element.aria_label(spoken))
            .map(|element| keys.mark(element))
            .mx(px(-ROW_PADDING))
            .px(px(ROW_PADDING))
            .pt(spacing)
            .when(checked && !highlighted, |element| {
                element.bg(theme::accent().opacity(SELECTED_TINT))
            })
            .map(|element| on_right_click(element, &row.key, right_press, open_context, reply))
            .children(context_menu)
            .children(news)
            .child(body),
    );
    match entering.filter(|_| !cx.reduce_motion()) {
        Some(entering) => appear(container, &row.key, entering).into_any_element(),
        None => container.into_any_element(),
    }
}

fn selectable_body(select: RowSelect, index: usize, body: impl IntoElement) -> Stateful<Div> {
    let RowSelect {
        checked,
        blocked,
        toggle,
    } = select;
    h_flex()
        .id(ElementId::Name(format!("forward-select-{index}").into()))
        .w_full()
        .items_center()
        .gap(px(SELECT_GAP))
        .child(select_box(checked, blocked.is_some(), index))
        .child(div().flex_1().min_w_0().child(body))
        .map(|row| match blocked {
            Some(reason) => row.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(reason.clone()).build(window, cx)
            }),
            None => row.cursor_pointer().on_click(move |_, _, cx| {
                cx.stop_propagation();
                toggle(cx)
            }),
        })
}

pub fn select_box(checked: bool, blocked: bool, index: usize) -> Div {
    div()
        .debug_selector(|| select_box_selector(index))
        .size(px(SELECT_BOX_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(SELECT_BOX_RADIUS))
        .map(|element| {
            if checked {
                element.bg(theme::accent()).child(icon(
                    IconName::Check,
                    SELECT_CHECK_SIZE,
                    theme::on_accent(),
                ))
            } else {
                element.bg(theme::border_strong())
            }
        })
        .when(blocked, |element| element.opacity(SELECT_BLOCKED_OPACITY))
}

/// A message on its own, for the preview of the message box.
pub fn preview_row(row: &MessageRow, place: Place, state: &AppState, cx: &App) -> AnyElement {
    if place == Place::Card {
        return super::post_card::post_text(row, &state.directory, None, cx).into_any_element();
    }
    let compact =
        state.account_chat_settings().message_density == teams_core::MessageDensity::Compact;
    let extras = BubbleExtras {
        compact,
        ..BubbleExtras::default()
    };
    // The tags of the rows are for the list, so the preview has an index that none has.
    let bubble = bubble(row, usize::MAX, true, &state.directory, &[], extras, cx);
    div().flex().w_full().child(bubble).into_any_element()
}

#[cfg(test)]
mod receipt_tests {
    use super::receipt_symbol;
    use crate::chat_settings_actions::StatusIcons;
    use crate::rows::Receipt;

    #[test]
    fn each_receipt_shows_the_icon_of_the_chosen_style() {
        for (icons, sent, seen) in [
            (StatusIcons::Teams, "check_circle", "visibility"),
            (StatusIcons::Ticks, "done", "done_all"),
        ] {
            assert_eq!(receipt_symbol(Receipt::Hidden, icons), None);
            assert_eq!(receipt_symbol(Receipt::Sent, icons), Some(sent));
            assert_eq!(receipt_symbol(Receipt::Read, icons), Some(seen));
            assert_eq!(receipt_symbol(Receipt::ReadLive, icons), Some(seen));
        }
    }
}

/// A message of mine without any content.
#[cfg(test)]
pub(super) fn empty_row() -> MessageRow {
    use crate::rows::{Delivery, Receipt, unknown_author};
    use chrono::Utc;
    use store::MessageImportance;

    MessageRow {
        key: "k1".to_owned(),
        conversation_id: "c1".to_owned(),
        author: unknown_author(),
        sender_id: Some("me".to_owned()),
        application_id: None,
        created_at: Utc::now(),
        series: Series::default(),
        time: "09:00".to_owned(),
        day_header: None,
        group_day: None,
        blocks: Vec::new(),
        mentions_me: false,
        jumbo: None,
        edited: false,
        deleted: false,
        expired: false,
        reactions: Vec::new(),
        images: Vec::new(),
        local_images: Vec::new(),
        sent_previews: Vec::new(),
        files: Vec::new(),
        voice_notes: Vec::new(),
        thread: None,
        replied_in: None,
        link_preview: None,
        meeting_link: None,
        adaptive_cards: Vec::new(),
        subject: None,
        banner: None,
        importance: MessageImportance::Normal,
        new_marker: false,
        reply_root: None,
        delivery: Delivery::Delivered,
        own: true,
        receipt: Receipt::Hidden,
        receipt_label: None,
        forwarded: false,
        bot_notes: None,
        policy_mark: None,
        cross_post: None,
        replies_limited: false,
        email: None,
        translation: None,
        call: None,
    }
}

#[cfg(test)]
mod density_tests {
    use super::{
        META_BOTTOM_INSET, bubble_padding_y, empty_row, is_right_aligned, row_bubble_corners,
        row_spacing, runway_width,
    };
    use crate::rows::{MessageRow, Series};

    #[test]
    fn compact_density_tightens_gaps_and_bubble_padding() {
        assert!(row_spacing(false, true) < row_spacing(false, false));
        assert!(row_spacing(true, true) < row_spacing(true, false));
        assert!(bubble_padding_y(true) < bubble_padding_y(false));
        assert!(META_BOTTOM_INSET - bubble_padding_y(true) >= 0.);
    }

    #[test]
    fn comfy_density_caps_the_runway_like_teams_and_compact_uses_the_full_width() {
        assert_eq!(runway_width(2400., false), 1060.);
        assert_eq!(runway_width(800., false), 800.);
        assert_eq!(runway_width(2400., true), 2400.);
    }

    #[test]
    fn compact_density_aligns_own_messages_and_series_corners_left() {
        assert!(is_right_aligned(true, false));
        assert!(!is_right_aligned(false, false));
        assert!(!is_right_aligned(true, true));
        assert!(!is_right_aligned(false, true));

        let series = Series {
            has_prev: true,
            has_next: true,
        };
        let comfy_own = row_bubble_corners(true, false, series);
        assert!(comfy_own.top_right < comfy_own.top_left);
        assert!(comfy_own.bottom_right < comfy_own.bottom_left);

        let compact_own = row_bubble_corners(true, true, series);
        let compact_other = row_bubble_corners(false, true, series);
        assert_eq!(compact_own, compact_other);
        assert!(compact_own.top_left < compact_own.top_right);
        assert!(compact_own.bottom_left < compact_own.bottom_right);
    }

    #[test]
    fn a_row_names_its_author_and_its_day() {
        use super::display_author;
        use crate::data::{Directory, Person};
        use crate::rows::Delivery;

        let mut directory = Directory::default();
        directory.me = Some(Person {
            user_id: "me".to_owned(),
            display_name: "Dana Demo".to_owned(),
        });
        let base = empty_row();

        let mut past = base.clone();
        past.group_day = Some("Wed".to_owned());
        assert_eq!(super::time_with_day(&past), "Wed 09:00");
        past.series.has_prev = true;
        assert_eq!(super::time_with_day(&past), "09:00", "once per group");
        assert_eq!(display_author(&base, &directory), "Dana Demo");

        let sending = MessageRow {
            author: "You".to_owned(),
            delivery: Delivery::Sending,
            ..base
        };
        assert_eq!(display_author(&sending, &directory), "Dana Demo");
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod right_click_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::{
        App, Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
        ParentElement as _, Pixels, Point, Render, Styled as _, TestAppContext, VisualTestContext,
        Window, div, point, px,
    };

    use super::{RightPress, on_right_click};

    const ROW_HEIGHT: f32 = 40.;
    const IMAGE_LEFT: f32 = 100.;

    /// Two message rows in a timeline; row A holds an image that keeps the right press for itself.
    struct Rows {
        press: RightPress,
        replies: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Rows {
        fn row(&self, key: &'static str) -> gpui_kit::Div {
            let replies = self.replies.clone();
            let reply: super::RowAction =
                Some(Box::new(move |_: &mut App| replies.borrow_mut().push(key)));
            on_right_click(
                div().w(px(200.)).h(px(ROW_HEIGHT)),
                key,
                self.press.clone(),
                None,
                reply,
            )
        }
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let image = div()
                .absolute()
                .left(px(IMAGE_LEFT))
                .top_0()
                .size(px(ROW_HEIGHT))
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
            self.press.clear_on_any_press(
                div()
                    .size_full()
                    .child(self.row("a").relative().child(image))
                    .child(self.row("b")),
            )
        }
    }

    fn on_a() -> Point<Pixels> {
        point(px(10.), px(ROW_HEIGHT / 2.))
    }

    fn on_b() -> Point<Pixels> {
        point(px(10.), px(ROW_HEIGHT * 1.5))
    }

    fn on_image() -> Point<Pixels> {
        point(px(IMAGE_LEFT + 10.), px(ROW_HEIGHT / 2.))
    }

    fn rows(cx: &mut TestAppContext) -> (Rc<RefCell<Vec<&'static str>>>, &mut VisualTestContext) {
        let replies = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let replies = replies.clone();
            move |_, _| Rows {
                press: RightPress::default(),
                replies,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (replies, cx)
    }

    fn press(cx: &mut VisualTestContext, at: Point<Pixels>, button: MouseButton) {
        cx.simulate_mouse_move(at, None, Modifiers::default());
        cx.simulate_mouse_down(at, button, Modifiers::default());
    }

    fn release(cx: &mut VisualTestContext, at: Point<Pixels>, button: MouseButton) {
        cx.simulate_mouse_move(at, button, Modifiers::default());
        cx.simulate_mouse_up(at, button, Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn right_press_on_one_row_and_release_on_another_does_nothing(cx: &mut TestAppContext) {
        let (replies, cx) = rows(cx);
        press(cx, on_a(), MouseButton::Right);
        release(cx, on_b(), MouseButton::Right);
        assert!(replies.borrow().is_empty());
        // Nothing stays armed: a release on A afterwards does not reply either.
        release(cx, on_a(), MouseButton::Right);
        assert!(replies.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn right_release_on_the_pressed_row_replies_once(cx: &mut TestAppContext) {
        let (replies, cx) = rows(cx);
        press(cx, on_a(), MouseButton::Right);
        release(cx, on_a(), MouseButton::Right);
        assert_eq!(*replies.borrow(), ["a"]);
        release(cx, on_a(), MouseButton::Right);
        assert_eq!(*replies.borrow(), ["a"]);
    }

    #[gpui_kit::test]
    fn a_lost_release_is_cleared_by_the_next_press(cx: &mut TestAppContext) {
        let (replies, cx) = rows(cx);
        // The right release never arrives (e.g. it went to another window).
        press(cx, on_a(), MouseButton::Right);
        press(cx, on_b(), MouseButton::Left);
        release(cx, on_b(), MouseButton::Left);
        release(cx, on_a(), MouseButton::Right);
        assert!(replies.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn a_right_press_on_an_image_does_not_arm_its_row(cx: &mut TestAppContext) {
        let (replies, cx) = rows(cx);
        press(cx, on_image(), MouseButton::Right);
        release(cx, on_a(), MouseButton::Right);
        assert!(replies.borrow().is_empty());
    }
}

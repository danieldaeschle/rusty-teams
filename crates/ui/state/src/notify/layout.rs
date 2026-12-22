use super::platform::WorkArea;
use super::rules::Corner;
use super::stack::{ReplyState, ToastModel};

pub const TOAST_WIDTH: f32 = 360.;
pub const HIDE_ALL_HEIGHT: f32 = 36.;
pub const SIDE_MARGIN: f32 = 16.;
pub const EDGE_MARGIN: f32 = 12.;
pub const STACK_GAP: f32 = 8.;
pub const ACTION_BUTTON: f32 = 28.;
pub const REACTION_PICKER_HEIGHT: f32 = 152.;
const BASE_HEIGHT: f32 = 62.;
const PREVIEW_LINE: f32 = 18.;
pub const PREVIEW_SIZE: f32 = 13.;
pub const PREVIEW_MAX_LINES: usize = 2;
pub const TOAST_PADDING: f32 = 12.;
pub const AVATAR_SIZE: f32 = 40.;
pub const AVATAR_GAP: f32 = 12.;
pub const PREVIEW_WIDTH: f32 = TOAST_WIDTH - 2. * TOAST_PADDING - AVATAR_SIZE - AVATAR_GAP;
const ACTION_ROW_SPACING: f32 = 4.;
const CONFIRM_HEIGHT: f32 = 56.;
const AGENT_CHROME_HEIGHT: f32 = 116.;
pub const AGENT_BODY_WIDTH: f32 = TOAST_WIDTH - 2. * TOAST_PADDING;
const RING_BASE_HEIGHT: f32 = 120.;
pub const MEETING_HEIGHT: f32 = 112.;
const RING_NOTE_HEIGHT: f32 = 18.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn show_reply_controls(model: &ToastModel) -> bool {
    matches!(
        model.reply,
        ReplyState::Closed | ReplyState::Open | ReplyState::Sending
    ) && model.agent.is_none()
        && !model.status_change
        && !model.watched()
}

pub fn show_message_reactions(model: &ToastModel, stacked: bool) -> bool {
    show_reply_controls(model)
        && model.reply != ReplyState::Sending
        && (!stacked || model.hovered || model.reaction_picker_open)
}

pub fn toast_height(model: &ToastModel, preview_lines: usize, show_reactions: bool) -> f32 {
    if model.agent.is_some() {
        return AGENT_CHROME_HEIGHT
            + preview_lines.clamp(1, PREVIEW_MAX_LINES) as f32 * PREVIEW_LINE;
    }
    let base = BASE_HEIGHT + preview_lines.clamp(1, PREVIEW_MAX_LINES) as f32 * PREVIEW_LINE;
    match model.reply {
        ReplyState::Sent | ReplyState::Failed => CONFIRM_HEIGHT,
        _ if show_reply_controls(model) => {
            let row_height = ACTION_ROW_SPACING + ACTION_BUTTON;
            let action_height = if show_reactions {
                2. * row_height
            } else {
                row_height
            };
            let picker_height = if model.reaction_picker_open {
                REACTION_PICKER_HEIGHT
            } else {
                0.
            };
            base + action_height + picker_height
        }
        _ => base,
    }
}

pub fn ring_height(ends_current_call: bool) -> f32 {
    if ends_current_call {
        RING_BASE_HEIGHT + RING_NOTE_HEIGHT
    } else {
        RING_BASE_HEIGHT
    }
}

pub struct StackSlots {
    pub toasts: Vec<Slot>,
    pub pill: Option<Slot>,
}

pub fn stack_slots(area: WorkArea, corner: Corner, heights: &[f32], with_pill: bool) -> StackSlots {
    let scale = area.scale;
    let physical = |value: f32| (value * scale).round() as i32;
    let width = physical(TOAST_WIDTH);
    let x = if corner.is_right() {
        area.right - physical(SIDE_MARGIN) - width
    } else {
        area.left + physical(SIDE_MARGIN)
    };
    let gap = physical(STACK_GAP);
    let mut rows: Vec<(i32, i32)> = Vec::new();
    if with_pill {
        rows.push((width, physical(HIDE_ALL_HEIGHT)));
    }
    rows.extend(heights.iter().map(|height| (width, physical(*height))));
    let total: i32 = rows.iter().map(|(_, height)| height).sum::<i32>()
        + gap * rows.len().saturating_sub(1) as i32;
    let mut y = if corner.is_bottom() {
        area.bottom - physical(EDGE_MARGIN) - total
    } else {
        area.top + physical(EDGE_MARGIN)
    };
    let mut slots = Vec::new();
    for (row_width, height) in rows {
        let row_x = if corner.is_right() {
            x + width - row_width
        } else {
            x
        };
        slots.push(Slot {
            x: row_x,
            y,
            width: row_width,
            height,
        });
        y += height + gap;
    }
    let pill = if with_pill && !slots.is_empty() {
        Some(slots.remove(0))
    } else {
        None
    };
    StackSlots {
        toasts: slots,
        pill,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(scale: f32) -> WorkArea {
        WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
            scale,
        }
    }

    #[test]
    fn bottom_right_stack_hugs_corner_newest_at_bottom() {
        let slots = stack_slots(area(1.), Corner::BottomRight, &[80., 98.], false);
        assert_eq!(slots.toasts.len(), 2);
        let newest = slots.toasts[1];
        assert_eq!(newest.x, 1920 - 16 - 360);
        assert_eq!(newest.y + newest.height, 1032 - 12);
        let older = slots.toasts[0];
        assert_eq!(older.y + older.height + 8, newest.y);
    }

    #[test]
    fn pill_sits_above_oldest_toast() {
        let slots = stack_slots(area(1.), Corner::BottomRight, &[80., 80., 80.], true);
        let pill = slots.pill.unwrap();
        assert_eq!(pill.height, 36);
        assert_eq!(pill.y + pill.height + 8, slots.toasts[0].y);
        assert_eq!(
            (pill.x, pill.width),
            (slots.toasts[0].x, slots.toasts[0].width)
        );
    }

    #[test]
    fn top_left_anchors_to_top_edge() {
        let slots = stack_slots(area(1.), Corner::TopLeft, &[80.], false);
        assert_eq!((slots.toasts[0].x, slots.toasts[0].y), (16, 12));
    }

    #[test]
    fn scale_applies_to_all_distances() {
        let slots = stack_slots(area(1.5), Corner::BottomRight, &[80.], false);
        let toast = slots.toasts[0];
        assert_eq!(toast.width, 540);
        assert_eq!(toast.height, 120);
        assert_eq!(toast.y + toast.height, 1032 - 18);
    }

    #[test]
    fn ring_toasts_sit_below_the_message_toasts_next_to_the_corner() {
        let heights = [80., ring_height(false)];
        let slots = stack_slots(area(1.), Corner::BottomRight, &heights, false);
        assert_eq!(slots.toasts[1].y + slots.toasts[1].height, 1032 - 12);
        assert_eq!(slots.toasts[1].height, 120);
        assert!(slots.toasts[0].y + slots.toasts[0].height < slots.toasts[1].y);
    }

    #[test]
    fn the_second_call_note_makes_the_ring_toast_taller() {
        assert!(ring_height(true) > ring_height(false));
    }

    #[test]
    fn heights_stay_in_board_range() {
        use super::super::rules::{ChatKind, Preview};
        use super::super::stack::{ReplyState, ToastTimer};
        let model = |text: &str| ToastModel {
            id: 1,
            conversation_id: "a".into(),
            message_id: "m".into(),
            kind: ChatKind::Direct,
            chat_title: "T".into(),
            sender_id: None,
            sender_name: "S".into(),
            preview: Preview::Text(text.into()),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(std::time::Instant::now(), false),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reaction_picker_open: false,
            hovered: false,
            time: String::new(),
            queued: false,
            dismissed: false,
            fade: super::super::stack::Fade::shown(std::time::Instant::now()),
            agent: None,
            status_change: false,
            urgent: false,
            org: None,
            source: None,
        };
        assert_eq!(toast_height(&model("Hi"), 1, false), 112.);
        assert_eq!(toast_height(&model("Hi"), 2, false), 130.);
        assert_eq!(toast_height(&model("Hi"), 5, false), 130.);
        assert_eq!(toast_height(&model("Hi"), 0, false), 112.);
        assert_eq!(toast_height(&model("Hi"), 2, true), 162.);
        let mut expanded = model("Hi");
        assert!(show_reply_controls(&expanded));
        assert!(!expanded.holds_open());
        assert!(!show_message_reactions(&expanded, true));
        expanded.hovered = true;
        assert!(show_message_reactions(&expanded, true));
        expanded.hovered = false;
        expanded.reply = ReplyState::Open;
        assert_eq!(toast_height(&expanded, 2, false), 130.);
        assert!(expanded.holds_open());
        expanded.reply = ReplyState::Closed;
        expanded.reaction_picker_open = true;
        assert_eq!(
            toast_height(&expanded, 2, true),
            162. + REACTION_PICKER_HEIGHT
        );
        assert!(expanded.holds_open());
        assert!(!expanded.takes_new_messages());
        let mut agent = model("Hi");
        agent.agent = Some(super::super::stack::AgentToast {
            kind: super::super::stack::AgentToastKind::Proposal {
                proposal_id: "p".into(),
            },
            header: String::new(),
            title: String::new(),
            body: "Hi".into(),
        });
        assert_eq!(toast_height(&agent, 1, false), 134.);
        assert_eq!(toast_height(&agent, 2, true), 152.);
        assert_eq!(toast_height(&agent, 6, false), 152.);
    }
}

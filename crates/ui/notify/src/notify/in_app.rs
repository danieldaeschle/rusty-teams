use std::collections::HashMap;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::center::{CallToast, NotificationCenter};
use super::layout::{EDGE_MARGIN, HIDE_ALL_HEIGHT, SIDE_MARGIN, STACK_GAP, TOAST_WIDTH};
use super::meeting_view::MeetingToastView;
use super::ring_view::RingView;
use super::toast::{PillView, ToastView};
use crate::theme;

/// The notification stack drawn over the main window, for "keep notifications inside the app":
/// the same cards the notification windows show, stacked in the chosen corner.
pub struct InAppNotifications {
    center: Entity<NotificationCenter>,
    toasts: HashMap<u64, Entity<ToastView>>,
    rings: HashMap<u64, Entity<RingView>>,
    meetings: HashMap<u64, Entity<MeetingToastView>>,
    pill: Option<Entity<PillView>>,
    _subscription: Subscription,
}

impl InAppNotifications {
    pub fn new(center: Entity<NotificationCenter>, cx: &mut Context<Self>) -> Self {
        let mut drawn = false;
        let subscription = cx.observe(&center, move |_, center, cx| {
            let draws = center.read(cx).draws_in_app();
            // Cards in windows of their own must not redraw the whole main window. Once more
            // after the last one here, to take them off.
            if draws || drawn {
                cx.notify();
            }
            drawn = draws;
        });
        InAppNotifications {
            center,
            toasts: HashMap::new(),
            rings: HashMap::new(),
            meetings: HashMap::new(),
            pill: None,
            _subscription: subscription,
        }
    }

    fn forget_all(&mut self) {
        self.toasts.clear();
        self.rings.clear();
        self.meetings.clear();
        self.pill = None;
    }
}

/// Toasts are the first to go when the stack outgrows the window.
const TOAST_PRIORITY: u8 = 2;

fn card(height: f32, content: impl IntoElement) -> Div {
    div()
        .w(px(TOAST_WIDTH))
        .h(px(height))
        .flex_none()
        .occlude()
        .shadow(theme::toast_shadow())
        .child(content)
}

impl Render for InAppNotifications {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cards = self.center.update(cx, |center, cx| center.in_app_cards(cx));
        let Some(cards) = cards else {
            self.forget_all();
            return div().into_any_element();
        };
        let center = self.center.clone();
        // (priority, height, card): when the stack outgrows the window, the highest priority
        // number goes first. Calls need an answer, so they are the last to go.
        let mut column: Vec<(u8, f32, Div)> = Vec::new();
        if cards.hide_all {
            let pill = self
                .pill
                .get_or_insert_with(|| cx.new(|cx| PillView::new(center.clone(), cx)))
                .clone();
            column.push((1, HIDE_ALL_HEIGHT, card(HIDE_ALL_HEIGHT, pill)));
        } else {
            self.pill = None;
        }
        let first_toast = column.len();
        self.toasts
            .retain(|id, _| cards.toasts.iter().any(|(shown, _)| shown == id));
        for (id, height) in &cards.toasts {
            let view = self
                .toasts
                .entry(*id)
                .or_insert_with(|| {
                    cx.new(|cx| ToastView::new(center.clone(), *id, window, cx).embedded())
                })
                .clone();
            column.push((TOAST_PRIORITY, *height, card(*height, view)));
        }
        self.rings.retain(|id, _| {
            cards
                .calls
                .iter()
                .any(|(key, _)| *key == CallToast::Ring(*id))
        });
        self.meetings.retain(|id, _| {
            cards
                .calls
                .iter()
                .any(|(key, _)| *key == CallToast::Meeting(*id))
        });
        for (key, height) in &cards.calls {
            let view = match *key {
                CallToast::Ring(id) => self
                    .rings
                    .entry(id)
                    .or_insert_with(|| {
                        cx.new(|cx| RingView::new(center.clone(), id, cx).embedded())
                    })
                    .clone()
                    .into_any_element(),
                CallToast::Meeting(id) => self
                    .meetings
                    .entry(id)
                    .or_insert_with(|| {
                        cx.new(|cx| MeetingToastView::new(center.clone(), id, cx).embedded())
                    })
                    .clone()
                    .into_any_element(),
            };
            column.push((0, *height, card(*height, view)));
        }
        let room = f32::from(window.viewport_size().height) - 2. * EDGE_MARGIN;
        let used = |column: &[(u8, f32, Div)]| {
            column.iter().map(|(_, height, _)| height).sum::<f32>()
                + STACK_GAP * column.len().saturating_sub(1) as f32
        };
        while column.len() > 1 && used(&column) > room {
            let worst = column
                .iter()
                .map(|(priority, ..)| *priority)
                .max()
                .unwrap_or(0);
            if let Some(at) = column.iter().rposition(|(priority, ..)| *priority == worst) {
                column.remove(at);
                if worst == TOAST_PRIORITY {
                    // A card that is not drawn never hears that the pointer left it, and a
                    // hovered card stops the timers of all others.
                    let (id, _) = cards.toasts[at - first_toast];
                    let center = center.clone();
                    cx.defer(move |cx| {
                        center.update(cx, |center, cx| center.set_hover(id, false, cx))
                    });
                }
            }
        }
        if column.is_empty() {
            return div().into_any_element();
        }
        let (bottom, right) = (cards.corner.is_bottom(), cards.corner.is_right());
        h_flex()
            .absolute()
            .when(bottom, |stack| stack.bottom(px(EDGE_MARGIN)))
            .when(!bottom, |stack| stack.top(px(EDGE_MARGIN)))
            .when(right, |stack| stack.right(px(SIDE_MARGIN)))
            .when(!right, |stack| stack.left(px(SIDE_MARGIN)))
            .child(
                v_flex()
                    .gap(px(STACK_GAP))
                    .children(column.into_iter().map(|(.., card)| card)),
            )
            .into_any_element()
    }
}

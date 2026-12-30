//! Conversations that Teams does not let anybody copy out of.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

type Notice = Rc<dyn Fn(&mut App)>;

#[derive(Default)]
struct CopyGuard(HashMap<EntityId, (WindowId, Notice)>);

impl Global for CopyGuard {}

/// Text inside this view and pictures in its window cannot be copied until [`allow`]. `notice`
/// tells the user why.
pub fn block(view: EntityId, window: WindowId, notice: impl Fn(&mut App) + 'static, cx: &mut App) {
    cx.default_global::<CopyGuard>()
        .0
        .insert(view, (window, Rc::new(notice)));
}

pub fn allow(view: EntityId, cx: &mut App) {
    if cx.has_global::<CopyGuard>() {
        cx.global_mut::<CopyGuard>().0.remove(&view);
    }
}

pub fn is_blocked(view: EntityId, cx: &App) -> bool {
    cx.try_global::<CopyGuard>()
        .is_some_and(|guard| guard.0.contains_key(&view))
}

/// Whether the window in front shows such a conversation. Tells the user when it does.
pub fn refused(cx: &mut App) -> bool {
    let Some(window) = cx.active_window().map(|window| window.window_id()) else {
        return false;
    };
    let notice = cx.try_global::<CopyGuard>().and_then(|guard| {
        guard
            .0
            .values()
            .find(|(shown, _)| *shown == window)
            .map(|(_, notice)| notice.clone())
    });
    let Some(notice) = notice else {
        return false;
    };
    notice(cx);
    true
}

/// The views an element sits in, outermost first.
pub(crate) fn views_of(element: &GlobalElementId) -> Vec<EntityId> {
    element
        .iter()
        .filter_map(|id| match id {
            ElementId::View(view) => Some(*view),
            _ => None,
        })
        .collect()
}

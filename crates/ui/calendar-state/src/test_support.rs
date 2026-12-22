use std::sync::Arc;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use store::Store;

use crate::app_state::{AppState, Mode};
use crate::{CalendarState, calendar};

pub(crate) fn calendar_with(
    store: Arc<Store>,
    mode: Mode,
    cx: &mut TestAppContext,
) -> (Entity<AppState>, Entity<CalendarState>) {
    cx.update(|cx| {
        let app = cx.new(|_| AppState::new(store, mode));
        let calendar = calendar(&app, cx);
        (app, calendar)
    })
}

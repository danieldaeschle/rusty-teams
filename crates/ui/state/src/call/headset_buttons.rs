//! Whether the mute button of a USB headset mutes the call, "Sync device buttons" in Teams.
//! Windows only, and on by default as there.

use gpui_kit::Context;

use crate::app_state::AppState;

const META_KEY: &str = "call_headset_buttons";
const OFF: &str = "off";

pub fn load_headset_buttons(store: &store::Store) -> bool {
    store.meta(META_KEY).ok().flatten().as_deref() != Some(OFF)
}

impl AppState {
    /// Counts for the running call at once.
    pub fn set_headset_buttons(&mut self, on: bool, cx: &mut Context<Self>) {
        let _ = self.store.set_meta(META_KEY, if on { "on" } else { OFF });
        self.headset_buttons = on;
        self.follow_headset(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn it_is_on_until_the_user_turns_it_off_in_any_org(cx: &mut TestAppContext) {
        let home_store = Arc::new(Store::open_in_memory().unwrap());
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        guest_store.take_app_settings_from(home_store.clone());
        let home = cx.new(|_| AppState::new(home_store.clone(), Mode::default()));
        let guest = cx.new(|_| AppState::new(guest_store, Mode::default()));
        assert!(home.read_with(cx, |state, _| state.headset_buttons));
        guest.update(cx, |state, cx| state.set_headset_buttons(false, cx));
        home.update(cx, |state, cx| {
            state.set_shown(true, cx);
            assert!(!state.headset_buttons);
        });
        let reopened = cx.new(|_| AppState::new(home_store, Mode::default()));
        assert!(!reopened.read_with(cx, |state, _| state.headset_buttons));
    }
}

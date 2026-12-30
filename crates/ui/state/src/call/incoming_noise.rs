//! Whether the app removes background noise from what the other people send. Teams has no such
//! switch, so it is off until the user turns it on.

use gpui_kit::Context;

use crate::app_state::AppState;

const META_KEY: &str = "call_incoming_noise";
const ON: &str = "on";

pub fn load_incoming_noise(store: &store::Store) -> bool {
    store.meta(META_KEY).ok().flatten().as_deref() == Some(ON)
}

impl AppState {
    /// Counts for the running call at once.
    pub fn set_incoming_noise(&mut self, on: bool, cx: &mut Context<Self>) {
        let _ = self.store.set_meta(META_KEY, if on { ON } else { "off" });
        self.incoming_noise = on;
        calling::set_incoming_noise_suppression(on);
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
    fn it_is_off_until_the_user_turns_it_on_in_any_org(cx: &mut TestAppContext) {
        let home_store = Arc::new(Store::open_in_memory().unwrap());
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        guest_store.take_app_settings_from(home_store.clone());
        let home = cx.new(|_| AppState::new(home_store.clone(), Mode::default()));
        let guest = cx.new(|_| AppState::new(guest_store, Mode::default()));
        assert!(!home.read_with(cx, |state, _| state.incoming_noise));
        guest.update(cx, |state, cx| state.set_incoming_noise(true, cx));
        home.update(cx, |state, cx| {
            state.set_shown(true, cx);
            assert!(state.incoming_noise);
        });
        let reopened = cx.new(|_| AppState::new(home_store, Mode::default()));
        assert!(reopened.read_with(cx, |state, _| state.incoming_noise));
    }
}

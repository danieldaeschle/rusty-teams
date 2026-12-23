//! The device that rings on incoming calls next to the call output.

pub use app_desktop::notify::second_ringer::SecondRinger;
use calling::{DeviceChoice, DeviceEntry};
use gpui_kit::Context;

use crate::app_state::AppState;

const META_KEY: &str = "call_second_ringer";

pub fn ringer_from_entry(entry: &DeviceEntry) -> Option<SecondRinger> {
    let DeviceChoice::Device(key) = &entry.choice else {
        return None;
    };
    Some(SecondRinger {
        id: app_desktop::notify::platform::stable_output_id(key),
        name: entry.label.clone(),
    })
}

pub fn load_second_ringer(store: &store::Store) -> Option<SecondRinger> {
    let stored = store.meta(META_KEY).ok().flatten()?;
    serde_json::from_str(&stored).ok()
}

impl AppState {
    pub fn select_second_ringer(&mut self, ringer: Option<SecondRinger>, cx: &mut Context<Self>) {
        let stored = ringer
            .as_ref()
            .and_then(|ringer| serde_json::to_string(ringer).ok())
            .unwrap_or_default();
        let _ = self.store.set_meta(META_KEY, &stored);
        self.second_ringer = ringer;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::{SecondRinger, load_second_ringer};
    use crate::app_state::{AppState, Mode};

    fn speakers() -> SecondRinger {
        SecondRinger {
            id: "speakers-id".into(),
            name: "Speakers".into(),
        }
    }

    #[gpui_kit::test]
    fn it_is_kept_and_can_be_turned_off(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        for ringer in [Some(speakers()), None] {
            app.update(cx, |state, cx| {
                state.select_second_ringer(ringer.clone(), cx)
            });
            let reopened = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            assert_eq!(
                reopened.read_with(cx, |state, _| state.second_ringer.clone()),
                ringer
            );
        }
    }

    #[gpui_kit::test]
    fn every_org_uses_the_same_one(cx: &mut TestAppContext) {
        let home_store = Arc::new(Store::open_in_memory().unwrap());
        let guest_store = Arc::new(Store::open_in_memory().unwrap());
        guest_store.take_app_settings_from(home_store.clone());
        let home = cx.new(|_| AppState::new(home_store.clone(), Mode::default()));
        let guest = cx.new(|_| AppState::new(guest_store, Mode::default()));
        guest.update(cx, |state, cx| {
            state.select_second_ringer(Some(speakers()), cx)
        });
        assert_eq!(load_second_ringer(&home_store), Some(speakers()));
        home.update(cx, |state, cx| {
            state.set_shown(true, cx);
            assert_eq!(state.second_ringer, Some(speakers()));
        });
    }
}

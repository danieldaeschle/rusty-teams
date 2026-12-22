use store::Store;

/// Local setting (Teams has no such setting): ask before quitting during a call.
const CONFIRM_KEY: &str = "confirm_quit_in_call";

pub fn load_confirm(store: &Store) -> bool {
    store.meta(CONFIRM_KEY).ok().flatten().as_deref() != Some("0")
}

pub fn save_confirm(store: &Store, confirm: bool) {
    if let Err(error) = store.set_meta(CONFIRM_KEY, if confirm { "1" } else { "0" }) {
        log::warn!("saving {CONFIRM_KEY} failed: {error}");
    }
}

pub use app_base::ui_locale::ActiveLocale;
use app_base::ui_locale::{self, LocalePreference};
use gpui_kit::base::input::{InputBaseState, InputModeKind, InputState};
use gpui_kit::*;
use store::Store;

pub fn install(store: &Store, cx: &mut App) {
    let preference = ui_locale::load(store);
    ui_locale::apply_locale(ui_locale::effective_locale(preference));
    cx.set_global(ActiveLocale { preference });
}

pub fn current_preference(cx: &App) -> LocalePreference {
    cx.try_global::<ActiveLocale>()
        .map(|active| active.preference)
        .unwrap_or_default()
}

pub fn set_preference(pref: LocalePreference, store: &Store, cx: &mut App) {
    ui_locale::save(store, pref);
    ui_locale::apply_locale(ui_locale::effective_locale(pref));
    cx.set_global(ActiveLocale { preference: pref });
    cx.refresh_windows();
}

/// A text box whose placeholder follows the app language.
pub fn localized_input(
    placeholder: impl Fn() -> String + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder()));
    let follower = follow_placeholder(&input, placeholder, window, cx);
    // Detached instead, it would outlive a closed box until the next language change.
    cx.observe_release(&input, |_, _| drop(follower)).detach();
    input
}

/// Sets `placeholder` again after every language change, while the subscription lives.
pub fn follow_placeholder<M: InputModeKind>(
    input: &Entity<InputBaseState<M>>,
    placeholder: impl Fn() -> String + 'static,
    window: &Window,
    cx: &mut App,
) -> Subscription {
    input.update(cx, |_, cx| {
        cx.observe_global_in::<ActiveLocale>(window, move |state, window, cx| {
            state.set_placeholder(placeholder(), window, cx);
        })
    })
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use app_base::ui_locale::{LocalePreference, tr};
    use gpui_kit::{AppContext as _, Empty, TestAppContext};
    use store::Store;

    use super::{follow_placeholder, localized_input, set_preference};

    #[gpui_kit::test]
    fn a_placeholder_follows_the_language_and_the_typed_text_stays(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        let input = cx.update(|window, cx| {
            let input = localized_input(|| tr("common.search"), window, cx);
            input.update(cx, |input, cx| input.set_value("typed", window, cx));
            input
        });
        let mut shown_in = |language| {
            cx.update(|_, cx| set_preference(LocalePreference::Fixed(language), &store, cx));
            input.read_with(cx, |input, _| {
                assert_eq!(input.value().as_ref(), "typed");
                input.presentation().placeholder().to_string()
            })
        };
        assert_eq!(shown_in("de"), "Suchen");
        assert_eq!(shown_in("en"), "Search");
    }

    #[gpui_kit::test]
    fn a_closed_text_box_leaves_no_observer_behind(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        let text: Rc<str> = "Search".into();
        let held = text.clone();
        let input = cx.update(|window, cx| localized_input(move || held.to_string(), window, cx));
        assert_eq!(Rc::strong_count(&text), 2);
        cx.update(|_, _| drop(input));
        cx.run_until_parked();
        assert_eq!(Rc::strong_count(&text), 1);
    }

    #[gpui_kit::test]
    fn a_dropped_subscription_leaves_the_placeholder_to_the_next_one(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        let (input, _follower) = cx.update(|window, cx| {
            let input = cx.new(|cx| gpui_kit::base::input::TextareaState::new(window, cx));
            drop(follow_placeholder(
                &input,
                || tr("common.search"),
                window,
                cx,
            ));
            let follower = follow_placeholder(&input, || tr("common.cancel"), window, cx);
            (input, follower)
        });
        cx.update(|_, cx| set_preference(LocalePreference::Fixed("de"), &store, cx));
        let placeholder = input.read_with(cx, |input, _| {
            input.presentation().placeholder().to_string()
        });
        assert_eq!(placeholder, "Abbrechen");
        cx.update(|_, cx| set_preference(LocalePreference::Fixed("en"), &store, cx));
    }
}

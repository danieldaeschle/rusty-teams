//! The user's own keys for shortcuts, kept on this device like the other app settings. Teams keeps
//! them in the account, in a format of its own keyboard map that this app cannot read.

use std::cell::RefCell;
use std::collections::BTreeMap;

use gpui_kit::{App, Keystroke};
use store::Store;

use super::shortcuts::{SHORTCUTS, Scope, Shortcut, bind_again, may_share_keys};

const SETTING: &str = "shortcuts";

/// The label of a shortcut and its keys, empty when it has none.
type CustomKeys = BTreeMap<String, String>;

thread_local! {
    /// Only the UI thread binds and shows keys, also where no `App` is at hand.
    static CUSTOM: RefCell<CustomKeys> = RefCell::default();
}

/// What Teams web reserves, and on a Mac the keys of the menu bar.
const RESERVED: &[&str] = if cfg!(target_os = "macos") {
    &[
        "cmd-c",
        "cmd-v",
        "cmd-shift-v",
        "cmd-x",
        "cmd-z",
        "cmd-shift-z",
        "cmd-a",
        "cmd-w",
        "cmd-shift-w",
        "cmd-+",
        "cmd-=",
        "shift-cmd-+",
        "shift-cmd-=",
        "cmd--",
        "cmd-_",
        "cmd-0",
        "cmd-q",
        "cmd-h",
        "alt-cmd-h",
        "cmd-m",
        "cmd-,",
        "ctrl-cmd-f",
        "f1",
        "f5",
        "f6",
        "f10",
        "f11",
        "f12",
        "shift-f10",
    ]
} else {
    &[
        "ctrl-c",
        "ctrl-v",
        "ctrl-shift-v",
        "ctrl-x",
        "ctrl-z",
        "ctrl-shift-z",
        "ctrl-y",
        "ctrl-a",
        "ctrl-w",
        "ctrl-shift-w",
        "ctrl-+",
        "ctrl-=",
        "ctrl-shift-+",
        "ctrl-shift-=",
        "ctrl--",
        "ctrl-_",
        "ctrl-shift--",
        "ctrl-shift-_",
        "ctrl-0",
        "alt-f4",
        "f1",
        "f5",
        "f6",
        "f10",
        "f11",
        "f12",
        "shift-f10",
    ]
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyProblem {
    Reserved,
    /// A key that types something needs Ctrl, Alt or Cmd.
    NoModifier,
}

/// Why the keys cannot be a shortcut. `None` also for keys that are in use: saving takes them over.
pub fn problem_of(keys: &Keystroke) -> Option<KeyProblem> {
    let reserved = RESERVED
        .iter()
        .filter_map(|reserved| Keystroke::parse(reserved).ok())
        .any(|reserved| reserved.modifiers == keys.modifiers && reserved.key == keys.key);
    if reserved {
        return Some(KeyProblem::Reserved);
    }
    let function_key = keys
        .key
        .strip_prefix('f')
        .is_some_and(|number| number.parse::<u8>().is_ok());
    let modifiers = keys.modifiers;
    let modified = modifiers.control || modifiers.alt || modifiers.platform;
    (!modified && !function_key).then_some(KeyProblem::NoModifier)
}

pub(super) fn custom_keys(label: &str) -> Option<String> {
    CUSTOM.with_borrow(|custom| custom.get(label).cloned())
}

pub fn is_custom(label: &str) -> bool {
    CUSTOM.with_borrow(|custom| custom.contains_key(label))
}

/// Whether the user gave `keys` to a shortcut.
pub(super) fn given(keys: &str) -> bool {
    CUSTOM.with_borrow(|custom| custom.values().any(|own| same_keys(own, keys)))
}

/// Whether the user gave `keys` to another shortcut that works where `shortcut` does.
pub(super) fn taken(shortcut: &Shortcut, keys: &str) -> bool {
    CUSTOM.with_borrow(|custom| {
        SHORTCUTS
            .iter()
            .filter(|other| {
                let own = custom.get(other.label);
                own.is_some_and(|own| same_keys(own, keys))
            })
            .any(|other| in_the_way(shortcut, other))
    })
}

/// The order of the modifiers does not count: what the user presses is saved as "alt-cmd-s", and
/// the list of shortcuts has "cmd-alt-s".
fn same_keys(first: &str, second: &str) -> bool {
    match (Keystroke::parse(first), Keystroke::parse(second)) {
        (Ok(first), Ok(second)) => first.modifiers == second.modifiers && first.key == second.key,
        _ => false,
    }
}

fn in_the_way(shortcut: &Shortcut, other: &Shortcut) -> bool {
    other.label != shortcut.label
        && !may_share_keys(shortcut, other)
        && share_a_place(shortcut.scope, other.scope)
}

pub fn any_custom() -> bool {
    CUSTOM.with_borrow(|custom| !custom.is_empty())
}

/// Reads the saved keys. Call before the shortcuts are bound.
pub fn load(store: &Store) {
    let saved = store.meta(SETTING).ok().flatten();
    let custom = saved.as_deref().map(parse).unwrap_or_default();
    CUSTOM.set(custom);
}

/// Leaves out what this version does not know or cannot bind.
fn parse(saved: &str) -> CustomKeys {
    let mut custom: CustomKeys = serde_json::from_str(saved).unwrap_or_default();
    custom.retain(|label, keys| {
        SHORTCUTS.iter().any(|shortcut| shortcut.label == label)
            && (keys.is_empty() || Keystroke::parse(keys).is_ok())
    });
    custom
}

/// The other shortcuts that `keys` would trigger where `shortcut` works too.
pub fn conflicts(shortcut: &Shortcut, keys: &str) -> Vec<&'static Shortcut> {
    let Ok(wanted) = Keystroke::parse(keys) else {
        return Vec::new();
    };
    SHORTCUTS
        .iter()
        .filter(|other| in_the_way(shortcut, other))
        .filter(|other| {
            other
                .bound_keys()
                .iter()
                .filter_map(|keys| Keystroke::parse(keys).ok())
                .any(|keys| keys.modifiers == wanted.modifiers && keys.key == wanted.key)
        })
        .collect()
}

/// The compose box, another text field, the calendar, the rest of the window and the meeting form.
/// The calendar's own shortcuts go first there, as in Teams, so they are not in the way of the
/// general ones.
fn places(scope: Scope) -> [bool; 6] {
    match scope {
        Scope::Global | Scope::GlobalOverTextFields => [true, true, false, true, true, true],
        Scope::OutsideComposer => [false, true, false, true, false, false],
        Scope::OutsideTextFields => [false, false, false, true, false, false],
        Scope::OutsideMacTextFields if cfg!(target_os = "macos") => {
            [false, false, false, true, false, false]
        }
        Scope::OutsideMacTextFields => [true, true, false, true, false, false],
        Scope::Calendar => [false, false, true, false, false, false],
        Scope::Composer => [true, false, false, false, false, false],
        Scope::MeetingForm => [false, false, false, false, true, false],
        Scope::EventDialog => [false, false, false, false, false, true],
    }
}

fn share_a_place(first: Scope, second: Scope) -> bool {
    let (first, second) = (places(first), places(second));
    first
        .iter()
        .zip(second)
        .any(|(first, second)| *first && second)
}

/// Gives `shortcut` these keys, or its default ones without. Another shortcut that had them has
/// none afterwards.
pub fn assign(shortcut: &Shortcut, keys: Option<&str>, store: Option<&Store>, cx: &mut App) {
    CUSTOM.with_borrow_mut(|custom| custom.remove(shortcut.label));
    let default = shortcut.keys_for_platform();
    let keys = keys.filter(|keys| *keys != default);
    // The default ones can be several: on a Mac, Ctrl+Shift+O works besides Cmd+Shift+O.
    let wanted = keys.map_or_else(|| shortcut.bound_keys(), |keys| vec![keys.into()]);
    let taken_from: Vec<_> = wanted
        .iter()
        .flat_map(|keys| conflicts(shortcut, keys))
        .collect();
    CUSTOM.with_borrow_mut(|custom| {
        for other in taken_from {
            custom.insert(other.label.to_owned(), String::new());
        }
        if let Some(keys) = keys {
            custom.insert(shortcut.label.to_owned(), keys.to_owned());
        }
    });
    apply(store, cx);
}

pub fn reset_all(store: Option<&Store>, cx: &mut App) {
    CUSTOM.take();
    apply(store, cx);
}

fn apply(store: Option<&Store>, cx: &mut App) {
    let saved = CUSTOM.with_borrow(|custom| serde_json::to_string(custom));
    if let (Some(store), Ok(saved)) = (store, saved)
        && let Err(error) = store.set_meta(SETTING, &saved)
    {
        app_base::diagnostics::record(format!("shortcuts not saved: {error}"));
    }
    bind_again(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shortcut(label: &str) -> &'static Shortcut {
        SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.label == label)
            .unwrap()
    }

    fn keys(text: &str) -> Keystroke {
        Keystroke::parse(text).unwrap()
    }

    #[test]
    fn labels_name_one_shortcut_each() {
        let labels: std::collections::HashSet<_> =
            SHORTCUTS.iter().map(|shortcut| shortcut.label).collect();
        assert_eq!(labels.len(), SHORTCUTS.len());
    }

    #[test]
    fn plain_and_reserved_keys_are_refused() {
        let copy = if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        };
        assert_eq!(problem_of(&keys(copy)), Some(KeyProblem::Reserved));
        assert_eq!(problem_of(&keys("f5")), Some(KeyProblem::Reserved));
        assert_eq!(problem_of(&keys("m")), Some(KeyProblem::NoModifier));
        assert_eq!(problem_of(&keys("shift-m")), Some(KeyProblem::NoModifier));
        assert_eq!(problem_of(&keys("f8")), None);
        assert_eq!(problem_of(&keys("ctrl-alt-m")), None);
    }

    #[test]
    fn only_shortcuts_that_work_in_the_same_place_are_in_the_way() {
        let labels = |label: &str, keys: &str| -> Vec<&str> {
            conflicts(shortcut(label), keys)
                .iter()
                .map(|other| other.label)
                .collect()
        };
        assert_eq!(labels("Go to search", "ctrl-shift-m"), ["Mute or unmute"]);
        assert_eq!(labels("Insert link", "ctrl-b"), ["Bold"]);
        assert_eq!(labels("Search and switch chats", "ctrl-b"), [""; 0]);
        assert_eq!(labels("Previous chat or channel", "alt-up"), [""; 0]);
        assert_eq!(labels("Go to today", "alt-n"), ["Create a new event"]);
        // Also the second keys of a shortcut.
        assert_eq!(labels("Go to search", "ctrl-tab"), ["Next chat or channel"]);
    }

    #[test]
    fn unknown_and_broken_entries_are_left_out() {
        let saved = r#"{"Bold":"ctrl-alt-b","Italic":"","Gone":"ctrl-1","Underline":"foo-bar-q"}"#;
        let kept: Vec<_> = parse(saved).into_keys().collect();
        assert_eq!(kept, ["Bold", "Italic"]);
        assert!(parse("no json").is_empty());
    }

    #[gpui_kit::test]
    fn own_keys_replace_the_default_and_take_over_used_ones(cx: &mut gpui_kit::TestAppContext) {
        let store = Store::open_in_memory().unwrap();
        cx.update(|cx| {
            let bound = |keys: &str, cx: &App| -> Vec<String> {
                let keymap = cx.key_bindings();
                let keymap = keymap.borrow();
                let wanted = [self::keys(keys)];
                keymap
                    .bindings()
                    .filter(|binding| binding.match_keystrokes(&wanted) == Some(false))
                    .map(|binding| binding.action().name().to_owned())
                    .collect()
            };
            let name = |label: &str| (shortcut(label).action)().name().to_owned();
            super::super::shortcuts::bind_scopes(cx, &[Scope::GlobalOverTextFields]);
            let mute = shortcut("Mute or unmute");

            assign(mute, Some("ctrl-shift-o"), Some(&store), cx);
            assert!(bound("ctrl-shift-m", cx).is_empty());
            let owners = bound("ctrl-shift-o", cx);
            assert!(!owners.is_empty() && owners.iter().all(|owner| *owner == name(mute.label)));
            assert_eq!(shortcut("Turn camera on or off").current_keys(), None);

            load(&store);
            assert_eq!(mute.current_keys().as_deref(), Some("ctrl-shift-o"));

            // The camera takes its default keys back.
            assign(shortcut("Turn camera on or off"), None, Some(&store), cx);
            assert_eq!(mute.current_keys(), None);

            // Also the ones that work besides those in the list.
            let search = shortcut("Go to search");
            assign(search, Some("ctrl-tab"), Some(&store), cx);
            assign(shortcut("Next chat or channel"), None, Some(&store), cx);
            assert_eq!(search.current_keys(), None);

            reset_all(Some(&store), cx);
            assert!(!any_custom());
            assert!(bound("ctrl-shift-m", cx).contains(&name(mute.label)));
        });
    }
}

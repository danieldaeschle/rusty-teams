use gpui_kit::{
    DummyKeyboardMapper, KeyContext, KeybindingKeystroke, Keystroke, Modifiers,
    PlatformKeyboardMapper, TestAppContext,
};
use rustc_hash::FxHashMap;

use crate::keyboard_layout::retranslate;
use crate::views::shell::bind_keys;

/// The number row and the `=` key of a Czech keyboard, translated the way the Windows mapper
/// does: the US key gives the virtual key, Shift picks that key's shifted character, and the
/// binding keeps the character without Shift.
struct CzechNumberRow;

/// US key, Czech character, Czech character with Shift.
const CZECH_KEYS: [(&str, &str, &str); 11] = [
    ("1", "+", "1"),
    ("2", "ě", "2"),
    ("3", "š", "3"),
    ("4", "č", "4"),
    ("5", "ř", "5"),
    ("6", "ž", "6"),
    ("7", "ý", "7"),
    ("8", "á", "8"),
    ("9", "í", "9"),
    ("0", "é", "0"),
    ("=", "=", "%"),
];

impl PlatformKeyboardMapper for CzechNumberRow {
    fn map_key_equivalent(
        &self,
        mut keystroke: Keystroke,
        use_key_equivalents: bool,
    ) -> KeybindingKeystroke {
        // On a US keyboard `+` is Shift and the `=` key.
        let (us_key, shifted) = match keystroke.key.as_str() {
            "+" => ("=", true),
            key => (key, false),
        };
        let czech = CZECH_KEYS.iter().find(|(us, _, _)| *us == us_key);
        if let (true, Some((_, plain, with_shift))) = (use_key_equivalents, czech) {
            let shift = shifted || keystroke.modifiers.shift;
            keystroke.key = (if shift { *with_shift } else { *plain }).to_owned();
            keystroke.modifiers = Modifiers {
                shift: false,
                ..keystroke.modifiers
            };
        }
        KeybindingKeystroke::from_keystroke(keystroke)
    }

    fn get_key_equivalents(&self) -> Option<&FxHashMap<char, char>> {
        None
    }
}

fn bound_action(cx: &mut TestAppContext, keys: &str) -> Option<String> {
    let keystroke = Keystroke::parse(keys).unwrap();
    let stack = [KeyContext::parse("Workspace").unwrap()];
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        let (bindings, _) = keymap.borrow().bindings_for_input(&[keystroke], &stack);
        bindings
            .first()
            .map(|binding| binding.action().name().to_owned())
    })
}

fn retranslate_for(cx: &mut TestAppContext, mapper: &dyn PlatformKeyboardMapper) {
    cx.update(|cx| retranslate(cx, mapper, true));
}

fn binding_count(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| cx.key_bindings().borrow().bindings().len())
}

#[gpui_kit::test]
fn the_number_row_reaches_its_shortcuts_on_a_czech_keyboard(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(bind_keys);
    retranslate_for(cx, &CzechNumberRow);
    let action = |cx: &mut TestAppContext, keys| bound_action(cx, keys);
    assert_eq!(action(cx, "ctrl-+").as_deref(), Some("teams::OpenActivity"));
    assert_eq!(action(cx, "ctrl-ě").as_deref(), Some("teams::OpenChatsTab"));
    assert_eq!(action(cx, "ctrl-é").as_deref(), Some("teams::ZoomReset"));
    assert_eq!(action(cx, "ctrl-č").as_deref(), Some("teams::OpenCalendar"));
    // Ctrl+Shift+4 is the 4 key with Shift, which types 4 on a Czech keyboard.
    assert_eq!(action(cx, "ctrl-4").as_deref(), Some("teams::OpenSaved"));
    // Ctrl+= and Ctrl+Shift+= keep zooming in.
    assert_eq!(action(cx, "ctrl-=").as_deref(), Some("teams::ZoomIn"));
    assert_eq!(action(cx, "ctrl-%").as_deref(), Some("teams::ZoomIn"));
}

#[gpui_kit::test]
fn number_pad_digits_keep_their_shortcuts_on_a_czech_keyboard(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(bind_keys);
    retranslate_for(cx, &CzechNumberRow);
    assert_eq!(
        bound_action(cx, "ctrl-1").as_deref(),
        Some("teams::OpenActivity")
    );
    assert_eq!(
        bound_action(cx, "ctrl-0").as_deref(),
        Some("teams::ZoomReset")
    );
}

#[gpui_kit::test]
fn switching_layouts_back_and_forth_restores_the_us_keymap(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(bind_keys);
    let us = binding_count(cx);
    retranslate_for(cx, &CzechNumberRow);
    let czech = binding_count(cx);
    assert!(czech > us, "no written keys kept beside the Czech ones");
    retranslate_for(cx, &CzechNumberRow);
    assert_eq!(binding_count(cx), czech);
    retranslate_for(cx, &DummyKeyboardMapper);
    assert_eq!(binding_count(cx), us);
    assert_eq!(
        bound_action(cx, "ctrl-1").as_deref(),
        Some("teams::OpenActivity")
    );
    assert_eq!(bound_action(cx, "ctrl-+").as_deref(), Some("teams::ZoomIn"));
}

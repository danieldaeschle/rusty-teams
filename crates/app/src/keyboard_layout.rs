//! Shortcuts with digits and punctuation use the Windows virtual key of a US keyboard: Ctrl+1 is
//! the key labelled 1 also where that key types `+` (Czech) or `&` (French). GPUI names a pressed
//! key by the character the active layout gives it, so on Windows the bindings are translated
//! through the layout's keyboard mapper, and translated again when the user switches layouts.
//! Letters keep following their label.

use gpui_kit::*;

/// Windows only: there the keyboard mapper turns US keys into the active layout's keys. The macOS
/// mapper has its own key equivalents, and Linux has no mapper.
const USE_KEY_EQUIVALENTS: bool = cfg!(windows);

/// Bindings made here carry `LAYOUT_META + index into LayoutBindings` as their meta, so a layout
/// change can find and translate them in place.
const LAYOUT_META: u32 = 0x4c00_0000;

/// One shortcut binding as written in the shortcut table, before it is translated to a layout.
#[derive(Clone, Copy)]
pub struct LayoutBinding {
    pub keys: &'static str,
    pub context: Option<&'static str>,
    pub action: fn() -> Box<dyn Action>,
}

#[derive(Default)]
struct LayoutBindings(Vec<LayoutBinding>);

impl Global for LayoutBindings {}

/// Binds `sources` for the active keyboard layout.
pub fn bind(cx: &mut App, sources: Vec<LayoutBinding>) {
    let mapper = cx.keyboard_mapper().clone();
    let first = cx.default_global::<LayoutBindings>().0.len();
    let bindings: Vec<KeyBinding> = sources
        .iter()
        .enumerate()
        .flat_map(|(offset, source)| {
            translate(source, first + offset, mapper.as_ref(), USE_KEY_EQUIVALENTS)
        })
        .collect();
    cx.global_mut::<LayoutBindings>().0.extend(sources);
    cx.bind_keys(bindings);
}

/// Translates the shortcuts again whenever the user switches keyboard layouts.
pub fn follow_layout_changes(cx: &mut App) {
    if !USE_KEY_EQUIVALENTS {
        return;
    }
    cx.on_keyboard_layout_change(|cx| {
        let mapper = cx.keyboard_mapper().clone();
        retranslate(cx, mapper.as_ref(), USE_KEY_EQUIVALENTS);
    })
    .detach();
}

/// Replaces the bindings of each shortcut with its translation for `mapper`, at the place of its
/// first binding in the keymap, so which binding wins stays the same.
fn retranslate(cx: &mut App, mapper: &dyn PlatformKeyboardMapper, use_key_equivalents: bool) {
    let Some(sources) = cx
        .try_global::<LayoutBindings>()
        .map(|sources| sources.0.clone())
    else {
        return;
    };
    let mut translated = vec![false; sources.len()];
    let keymap = cx.key_bindings();
    let bindings: Vec<KeyBinding> = keymap
        .borrow()
        .bindings()
        .flat_map(|binding| {
            let index = binding
                .meta()
                .and_then(|meta| meta.0.checked_sub(LAYOUT_META))
                .map(|index| index as usize)
                .filter(|index| *index < sources.len());
            match index {
                None => vec![binding.clone()],
                Some(index) if translated[index] => Vec::new(),
                Some(index) => {
                    translated[index] = true;
                    translate(&sources[index], index, mapper, use_key_equivalents)
                }
            }
        })
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

/// The binding for the active layout. When that differs from the keys as written, the written
/// keys stay bound first: number pad digits and `+` arrive under their own names on every layout.
/// The translated binding comes after it and wins where both match.
fn translate(
    source: &LayoutBinding,
    index: usize,
    mapper: &dyn PlatformKeyboardMapper,
    use_key_equivalents: bool,
) -> Vec<KeyBinding> {
    let load = |use_key_equivalents| {
        let context = source.context.map(|context| {
            KeyBindingContextPredicate::parse(context)
                .expect("shortcut context")
                .into()
        });
        KeyBinding::load(
            source.keys,
            (source.action)(),
            context,
            use_key_equivalents,
            None,
            mapper,
        )
        .expect("shortcut keys")
        .with_meta(KeyBindingMetaIndex(LAYOUT_META + index as u32))
    };
    let translated = load(use_key_equivalents);
    if !use_key_equivalents {
        return vec![translated];
    }
    let written = load(false);
    let same = written
        .keystrokes()
        .iter()
        .map(KeybindingKeystroke::inner)
        .eq(translated
            .keystrokes()
            .iter()
            .map(KeybindingKeystroke::inner));
    if same {
        vec![translated]
    } else {
        vec![written, translated]
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        DummyKeyboardMapper, KeyContext, KeybindingKeystroke, Keystroke, Modifiers,
        PlatformKeyboardMapper, TestAppContext,
    };
    use rustc_hash::FxHashMap;

    use super::retranslate;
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
        // Ctrl+Shift+4 is the 4 key with Shift, which types 4 on a Czech keyboard.
        assert_eq!(action(cx, "ctrl-4").as_deref(), Some("teams::OpenCalendar"));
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
}

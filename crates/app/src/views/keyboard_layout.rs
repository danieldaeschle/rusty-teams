//! Shortcuts follow the physical keys of a US keyboard, as in Teams: Ctrl+1 is the key labelled 1
//! also where that key types `+` (Czech) or `&` (French). GPUI names a pressed key by the
//! character the active layout gives it, so on Windows the bindings are translated through the
//! layout's keyboard mapper, and translated again when the user switches layouts.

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
        .map(|(offset, source)| {
            translate(source, first + offset, mapper.as_ref(), USE_KEY_EQUIVALENTS)
        })
        .collect();
    cx.global_mut::<LayoutBindings>().0.extend(sources);
    cx.bind_keys(bindings);
}

/// Translates the shortcuts again whenever the user switches keyboard layouts.
pub fn follow_layout_changes(cx: &mut App) {
    cx.on_keyboard_layout_change(|cx| {
        let mapper = cx.keyboard_mapper().clone();
        retranslate(cx, mapper.as_ref(), USE_KEY_EQUIVALENTS);
    })
    .detach();
}

/// Replaces each shortcut binding with its translation for `mapper`, keeping every binding at its
/// place in the keymap, so which binding wins stays the same.
fn retranslate(cx: &mut App, mapper: &dyn PlatformKeyboardMapper, use_key_equivalents: bool) {
    let Some(sources) = cx
        .try_global::<LayoutBindings>()
        .map(|sources| sources.0.clone())
    else {
        return;
    };
    let keymap = cx.key_bindings();
    let bindings: Vec<KeyBinding> = keymap
        .borrow()
        .bindings()
        .map(|binding| {
            binding
                .meta()
                .and_then(|meta| meta.0.checked_sub(LAYOUT_META))
                .and_then(|index| Some((index as usize, sources.get(index as usize)?)))
                .map_or_else(
                    || binding.clone(),
                    |(index, source)| translate(source, index, mapper, use_key_equivalents),
                )
        })
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

fn translate(
    source: &LayoutBinding,
    index: usize,
    mapper: &dyn PlatformKeyboardMapper,
    use_key_equivalents: bool,
) -> KeyBinding {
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
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        DummyKeyboardMapper, KeyContext, KeybindingKeystroke, Keystroke, PlatformKeyboardMapper,
        TestAppContext,
    };
    use rustc_hash::FxHashMap;

    use super::retranslate;
    use crate::views::shell::bind_keys;

    /// The number row of a Czech keyboard: unshifted it types `+ ě š č ř ž ý á í é`.
    struct CzechNumberRow;

    impl PlatformKeyboardMapper for CzechNumberRow {
        fn map_key_equivalent(
            &self,
            mut keystroke: Keystroke,
            use_key_equivalents: bool,
        ) -> KeybindingKeystroke {
            if use_key_equivalents {
                let czech = match keystroke.key.as_str() {
                    "1" => Some("+"),
                    "2" => Some("ě"),
                    "0" => Some("é"),
                    // `+` is Shift+= on a US keyboard; Shift+= types `%` on a Czech one.
                    "+" => Some("%"),
                    _ => None,
                };
                if let Some(czech) = czech {
                    keystroke.key = czech.to_owned();
                }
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

    fn bound_for(cx: &mut TestAppContext, mapper: &dyn PlatformKeyboardMapper) {
        cx.update(|cx| retranslate(cx, mapper, true));
    }

    #[gpui_kit::test]
    fn ctrl_and_the_key_labelled_1_opens_activity_on_a_czech_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_keys);
        bound_for(cx, &CzechNumberRow);
        assert_eq!(
            bound_action(cx, "ctrl-+").as_deref(),
            Some("teams::OpenActivity")
        );
        assert_eq!(
            bound_action(cx, "ctrl-ě").as_deref(),
            Some("teams::OpenChatsTab")
        );
        assert_eq!(
            bound_action(cx, "ctrl-é").as_deref(),
            Some("teams::ZoomReset")
        );
        assert_eq!(bound_action(cx, "ctrl-%").as_deref(), Some("teams::ZoomIn"));
    }

    #[gpui_kit::test]
    fn switching_back_to_a_us_layout_restores_the_us_keys(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_keys);
        let count = cx.update(|cx| cx.key_bindings().borrow().bindings().len());
        bound_for(cx, &CzechNumberRow);
        bound_for(cx, &DummyKeyboardMapper);
        assert_eq!(
            cx.update(|cx| cx.key_bindings().borrow().bindings().len()),
            count
        );
        assert_eq!(
            bound_action(cx, "ctrl-1").as_deref(),
            Some("teams::OpenActivity")
        );
        assert_eq!(bound_action(cx, "ctrl-+").as_deref(), Some("teams::ZoomIn"));
        assert_eq!(
            bound_action(cx, "ctrl-0").as_deref(),
            Some("teams::ZoomReset")
        );
    }
}

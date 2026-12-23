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
pub fn retranslate(cx: &mut App, mapper: &dyn PlatformKeyboardMapper, use_key_equivalents: bool) {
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

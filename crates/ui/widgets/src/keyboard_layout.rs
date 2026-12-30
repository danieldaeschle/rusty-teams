//! Shortcuts with digits and punctuation use the Windows virtual key of a US keyboard: Ctrl+1 is
//! the key labelled 1 also where that key types `+` (Czech) or `&` (French). GPUI names a pressed
//! key by the character the active layout gives it, so on Windows the bindings are translated
//! through the layout's keyboard mapper, and translated again when the user switches layouts.
//! Letters keep following their label.

use std::borrow::Cow;

use gpui_kit::*;

/// Windows only: there the keyboard mapper turns US keys into the active layout's keys. The macOS
/// mapper has its own key equivalents, and Linux has no mapper.
const USE_KEY_EQUIVALENTS: bool = cfg!(windows);

/// Bindings made here carry `LAYOUT_META + index into LayoutBindings` as their meta, so a layout
/// change can find and translate them in place.
const LAYOUT_META: u32 = 0x4c00_0000;

/// One shortcut binding as written in the shortcut table, before it is translated to a layout.
#[derive(Clone)]
pub struct LayoutBinding {
    pub keys: Cow<'static, str>,
    pub context: Option<&'static str>,
    pub action: fn() -> Box<dyn Action>,
    /// The user pressed these keys on their own layout, so they are not translated.
    pub as_pressed: bool,
}

/// One entry for each call of [`bind`]. A binding's index counts through all of them.
#[derive(Default)]
struct LayoutBindings(Vec<Vec<LayoutBinding>>);

impl LayoutBindings {
    fn batch_of(&self, index: usize) -> Option<usize> {
        let mut end = 0;
        self.0.iter().position(|batch| {
            end += batch.len();
            index < end
        })
    }
}

impl Global for LayoutBindings {}

/// Binds `sources` for the active keyboard layout.
pub fn bind(cx: &mut App, sources: Vec<LayoutBinding>) {
    let mapper = cx.keyboard_mapper().clone();
    let bound = cx.default_global::<LayoutBindings>();
    let first = bound.0.iter().map(Vec::len).sum();
    let bindings = translate_all(&sources, first, mapper.as_ref(), USE_KEY_EQUIVALENTS);
    cx.global_mut::<LayoutBindings>().0.push(sources);
    cx.bind_keys(bindings);
}

/// Replaces what every call of [`bind`] bound, in the order of those calls.
pub fn rebind(cx: &mut App, batches: Vec<Vec<LayoutBinding>>) {
    let mapper = cx.keyboard_mapper().clone();
    replace(cx, batches, mapper.as_ref(), USE_KEY_EQUIVALENTS);
}

fn translate_all(
    sources: &[LayoutBinding],
    first: usize,
    mapper: &dyn PlatformKeyboardMapper,
    use_key_equivalents: bool,
) -> Vec<KeyBinding> {
    sources
        .iter()
        .enumerate()
        .flat_map(|(offset, source)| translate(source, first + offset, mapper, use_key_equivalents))
        .collect()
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

/// Translates the bindings of every shortcut again, for `mapper`.
pub fn retranslate(cx: &mut App, mapper: &dyn PlatformKeyboardMapper, use_key_equivalents: bool) {
    let Some(bound) = cx.try_global::<LayoutBindings>() else {
        return;
    };
    let batches = bound.0.clone();
    replace(cx, batches, mapper, use_key_equivalents);
}

/// Each batch goes to the place of its first old binding in the keymap, so which binding wins stays
/// the same.
fn replace(
    cx: &mut App,
    batches: Vec<Vec<LayoutBinding>>,
    mapper: &dyn PlatformKeyboardMapper,
    use_key_equivalents: bool,
) {
    let mut first = 0;
    let mut translated: Vec<Option<Vec<KeyBinding>>> = batches
        .iter()
        .map(|batch| {
            let bindings = translate_all(batch, first, mapper, use_key_equivalents);
            first += batch.len();
            Some(bindings)
        })
        .collect();
    let keymap = cx.key_bindings();
    let old = cx.default_global::<LayoutBindings>();
    let mut bindings: Vec<KeyBinding> = keymap
        .borrow()
        .bindings()
        .flat_map(|binding| {
            let batch = binding
                .meta()
                .and_then(|meta| meta.0.checked_sub(LAYOUT_META))
                .and_then(|index| old.batch_of(index as usize));
            match batch {
                None => vec![binding.clone()],
                Some(batch) => translated
                    .get_mut(batch)
                    .and_then(Option::take)
                    .unwrap_or_default(),
            }
        })
        .collect();
    bindings.extend(translated.into_iter().flatten().flatten());
    old.0 = batches;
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
    let use_key_equivalents = use_key_equivalents && !source.as_pressed;
    let load = |use_key_equivalents| {
        let context = source.context.map(|context| {
            KeyBindingContextPredicate::parse(context)
                .expect("shortcut context")
                .into()
        });
        KeyBinding::load(
            &source.keys,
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

use crate::i18n::tr;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::PopoverState;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;

use super::customize_reactions::open_customize_reactions;
use super::skin_tone_choices::{tone_badge, tone_choices};
use super::widgets::icon;
use crate::app_state::{AppEvent, AppState};
use crate::emoji;
use crate::emoticons;
use crate::rows::{custom_emoji_image, reaction_glyph};
use crate::runtime;
use crate::theme;
use crate::views::image_memory::bounded;

const PICKER_QUICK: [&str; 6] = [
    "\u{1F44D}",
    "\u{2764}",
    "\u{1F602}",
    "\u{1F62E}",
    "\u{1F622}",
    "\u{1F64F}",
];
const FALLBACK_RECENT: [&str; 16] = [
    "\u{1F389}",
    "\u{1F525}",
    "\u{1F440}",
    "\u{2705}",
    "\u{1F4AF}",
    "\u{1F680}",
    "\u{1F605}",
    "\u{1F914}",
    "\u{1F44F}",
    "\u{1F64C}",
    "\u{1F60A}",
    "\u{1F4A1}",
    "\u{1F4CC}",
    "\u{1F41E}",
    "\u{1F9EA}",
    "\u{2615}",
];
const PICKER_WIDTH: f32 = 296.;
const CELL_SIZE: f32 = 32.;
const GRID_COLUMNS: usize = 8;
const GRID_LIMIT: usize = 32;
const ROW_HEIGHT: f32 = CELL_SIZE + 2.;
const CATALOG_REFRESH: Duration = Duration::from_secs(300);

pub type PickHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type DoneHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
struct PickTarget {
    on_pick: PickHandler,
    on_done: DoneHandler,
    popover: WeakEntity<PopoverState>,
}

pub struct ReactionPicker {
    app: Entity<AppState>,
    input: Entity<InputState>,
    query: String,
    custom: Vec<String>,
    custom_tab: bool,
    catalog_loaded: Option<Instant>,
    catalog_task: Option<Task<()>>,
    results: Vec<String>,
    scroll: UniformListScrollHandle,
    recent: Entity<emoji::Recent>,
    selected: HashSet<String>,
    target: Option<PickTarget>,
    skin_tone: u8,
    tone_menu: Option<(String, Point<Pixels>)>,
    customizing: bool,
    _subscriptions: [Subscription; 2],
}

impl ReactionPicker {
    pub fn new(
        app: Entity<AppState>,
        recent: Entity<emoji::Recent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        let images = cx.subscribe(&app, |this, _, event: &AppEvent, cx| {
            if this.target.is_some()
                && !this.custom.is_empty()
                && matches!(event, AppEvent::Images(_))
            {
                cx.notify();
            }
        });
        ReactionPicker {
            app,
            input,
            query: String::new(),
            custom: Vec::new(),
            custom_tab: false,
            catalog_loaded: None,
            catalog_task: None,
            results: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            recent,
            selected: HashSet::new(),
            target: None,
            skin_tone: 0,
            tone_menu: None,
            customizing: false,
            _subscriptions: [subscription, images],
        }
    }

    pub fn for_customizing(mut self) -> Self {
        self.customizing = true;
        self
    }

    pub fn set_target(
        &mut self,
        on_pick: PickHandler,
        on_done: DoneHandler,
        popover: WeakEntity<PopoverState>,
        selected: HashSet<String>,
    ) {
        self.target = Some(PickTarget {
            on_pick,
            on_done,
            popover,
        });
        self.selected = selected
            .iter()
            .map(|glyph| emoticons::without_tone(glyph))
            .collect();
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        self.skin_tone = teams_core::skin_tone(&store);
        self.tone_menu = None;
        self.recent.update(cx, |recent, cx| {
            recent.reload(&store);
            cx.notify();
        });
        self.query.clear();
        self.custom_tab = false;
        self.load_custom_emoji(cx);
        self.refresh_results(cx);
        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.set_placeholder(tr("fun_picker.search_emoji"), window, cx);
            state.focus(window, cx);
        });
    }

    fn load_custom_emoji(&mut self, cx: &mut Context<Self>) {
        if self.customizing
            || self.catalog_task.is_some()
            || self
                .catalog_loaded
                .is_some_and(|time| time.elapsed() < CATALOG_REFRESH)
        {
            return;
        }
        let state = self.app.read(cx);
        if state.mode.demo {
            self.custom = crate::demo::CUSTOM_REACTIONS.map(str::to_owned).to_vec();
            return;
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        let receiver = runtime::spawn(async move {
            chatsvc::custom_emojis::reaction_keys(engine.remote().session()).await
        });
        self.catalog_task = Some(cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                this.catalog_task = None;
                if let Ok(Ok(keys)) = result {
                    this.catalog_loaded = Some(Instant::now());
                    this.custom = keys;
                    this.custom_tab &= !this.custom.is_empty();
                }
                this.refresh_results(cx);
            })
            .ok();
        }));
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.query = input.read(cx).value().trim().to_owned();
                self.refresh_results(cx);
            }
            InputEvent::PressEnter { .. } => {
                if let Some(first) = self.results.first().cloned() {
                    self.pick(&first, false, window, cx);
                }
            }
            _ => {}
        }
    }

    fn refresh_results(&mut self, cx: &mut Context<Self>) {
        self.results = self.results(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn results(&self, cx: &App) -> Vec<String> {
        let recent = self.recent.read(cx).reaction_glyphs(&self.custom);
        if self.query.is_empty() {
            if self.custom_tab {
                return self.custom.clone();
            }
            let fill = FALLBACK_RECENT
                .iter()
                .map(|glyph| (*glyph).to_owned())
                .filter(|glyph| !recent.contains(glyph));
            return recent
                .iter()
                .cloned()
                .chain(fill)
                .take(GRID_LIMIT)
                .collect();
        }
        search_reactions(&self.query, &recent, &self.custom)
    }

    fn pick(&mut self, glyph: &str, keep_open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = if keep_open {
            self.target.clone()
        } else {
            self.target.take()
        };
        let Some(target) = target else {
            return;
        };
        self.tone_menu = None;
        let normalized = emoticons::without_tone(&reaction_glyph(glyph));
        if !self.selected.remove(&normalized) {
            self.selected.insert(normalized);
        }
        (target.on_pick)(glyph, window, cx);
        if keep_open {
            cx.notify();
            return;
        }
        target
            .popover
            .update(cx, |state, cx| state.dismiss(window, cx))
            .ok();
        (target.on_done)(window, cx);
    }

    fn pick_tone(&mut self, glyph: &str, tone: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.skin_tone = tone;
        if !self.customizing {
            self.app
                .update(cx, |state, cx| state.set_skin_tone(tone, cx));
        }
        self.pick(&emoticons::with_tone(glyph, tone), false, window, cx);
    }

    fn open_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.target.take() {
            target
                .popover
                .update(cx, |state, cx| state.dismiss(window, cx))
                .ok();
            (target.on_done)(window, cx);
        }
        open_customize_reactions(self.app.clone(), window, cx);
    }

    fn customize_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!self.customizing).then(|| {
            div()
                .id("customize-reactions-trigger")
                .size(px(CELL_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|button| button.bg(theme::popup_hover()))
                .child(icon(IconName::Settings, 16., theme::text_soft()))
                .tooltip(|window, cx| {
                    Tooltip::new(tr("reactions.customize_tooltip")).build(window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| this.open_customize(window, cx)))
                .into_any_element()
        })
    }

    fn tone_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (base, position) = self.tone_menu.clone()?;
        let (pick_view, dismiss_view) = (cx.entity().downgrade(), cx.entity().downgrade());
        let glyph = base.clone();
        Some(tone_choices(
            "reaction-picker-tones",
            position,
            &glyph,
            self.skin_tone,
            Rc::new(move |tone, window, cx| {
                pick_view
                    .update(cx, |this, cx| this.pick_tone(&base, tone, window, cx))
                    .ok();
            }),
            Rc::new(move |_, cx| {
                dismiss_view
                    .update(cx, |this, cx| {
                        this.tone_menu = None;
                        cx.notify();
                    })
                    .ok();
            }),
        ))
    }

    fn cell(
        &self,
        glyph: String,
        index: usize,
        toned: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let toneable = toned && emoticons::is_toneable(&glyph);
        let shown = if toneable {
            emoticons::with_tone(&glyph, self.skin_tone)
        } else {
            glyph.clone()
        };
        let picked = shown.clone();
        let selected = self
            .selected
            .contains(&emoticons::without_tone(&reaction_glyph(&glyph)));
        div()
            .id(("reaction-picker-cell", index))
            .relative()
            .size(px(CELL_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .text_size(px(20.))
            .font_family(theme::EMOJI_FONT_FAMILY)
            .cursor_pointer()
            .when(selected, |cell| cell.bg(theme::reaction_on_own()))
            .hover(|cell| cell.bg(theme::popup_hover()))
            .map(|cell| {
                let Some(emoji) = chatsvc::custom_emoji(&shown) else {
                    return cell.child(emoticons::emoji_presentation(&shown));
                };
                let label = format!(":{}:", emoji.name);
                let cell =
                    cell.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
                match self.app.read(cx).directory.image(&emoji.image_url()) {
                    Some(image) => cell.child(
                        img(bounded(image.path.clone()))
                            .size(px(22.))
                            .object_fit(ObjectFit::Contain),
                    ),
                    None => cell.child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .child(emoji.name.to_owned()),
                    ),
                }
            })
            .when(toneable, |cell| {
                let base = glyph.clone();
                cell.child(tone_badge()).on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.tone_menu = Some((base.clone(), event.position));
                        cx.notify();
                    }),
                )
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.pick(&picked, event.modifiers().shift, window, cx)
            }))
    }

    fn grid_rows(&self, range: std::ops::Range<usize>, cx: &mut Context<Self>) -> Vec<Div> {
        let mut images = Vec::new();
        let rows = range
            .map(|row| {
                let start = row * GRID_COLUMNS;
                let end = (start + GRID_COLUMNS).min(self.results.len());
                let cells = (start..end).map(|index| {
                    let glyph = &self.results[index];
                    if let Some(image) = custom_emoji_image(glyph)
                        && self.app.read(cx).directory.image(&image.url).is_none()
                    {
                        images.push(image);
                    }
                    self.cell(glyph.clone(), index, true, cx)
                });
                h_flex().h(px(ROW_HEIGHT)).gap(px(2.)).children(cells)
            })
            .collect();
        if !images.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| app.update(cx, |state, cx| state.request_images(images, cx)));
        }
        rows
    }

    fn category(&self, custom: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(if custom {
                "custom-reactions"
            } else {
                "recent-reactions"
            })
            .cursor_pointer()
            .when(self.custom_tab == custom, |tab| {
                tab.text_color(theme::accent_text())
            })
            .hover(|tab| tab.text_color(theme::text()))
            .child(tr(if custom {
                "fun_picker.custom"
            } else {
                "fun_picker.recent"
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.custom_tab = custom;
                this.refresh_results(cx);
            }))
    }
}

fn search_reactions(query: &str, recent: &[String], custom: &[String]) -> Vec<String> {
    let query = query.trim_matches(':').to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = custom
        .iter()
        .filter_map(|key| {
            let name = chatsvc::custom_emoji(key)?.name.to_lowercase();
            let start = name.find(&query)?;
            Some(((name != query, start != 0), key))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(rank, _)| *rank);
    let mut results: Vec<_> = emoji::search(&query, recent, GRID_LIMIT)
        .into_iter()
        .map(|found| found.glyph.to_owned())
        .collect();
    // Keep custom matches in reach even when a short query fills the built-in grid.
    let first_row = results.len().min(GRID_COLUMNS);
    let split = matches.partition_point(|((partial, _), _)| !partial);
    results.splice(
        first_row..first_row,
        matches[split..].iter().map(|(_, key)| (*key).clone()),
    );
    results.splice(0..0, matches[..split].iter().map(|(_, key)| (*key).clone()));
    results
}

impl Render for ReactionPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .gap(px(12.))
            .text_size(px(11.))
            .text_color(theme::text_muted());
        let header = if self.query.is_empty() && !self.custom.is_empty() {
            header
                .child(self.category(false, cx))
                .child(self.category(true, cx))
        } else {
            header.child(if self.query.is_empty() {
                tr("fun_picker.recent")
            } else if self.results.is_empty() && self.catalog_task.is_some() {
                tr("new_chat.searching")
            } else if self.results.is_empty() {
                tr("fun_picker.no_emoji_found")
            } else {
                tr("fun_picker.results")
            })
        };
        let quick = PICKER_QUICK
            .iter()
            .enumerate()
            .map(|(index, glyph)| {
                self.cell((*glyph).to_owned(), self.results.len() + index, false, cx)
            })
            .collect::<Vec<_>>();
        let row_count = self.results.len().div_ceil(GRID_COLUMNS);
        v_flex()
            .w(px(PICKER_WIDTH))
            .gap(px(8.))
            .p(px(8.))
            .child(h_flex().gap(px(2.)).children(quick))
            .child(
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .h(px(32.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(8.))
                            .bg(theme::popup_hover())
                            .child(Input::new(&self.input).appearance(false).bordered(false)),
                    )
                    .children(self.customize_button(cx)),
            )
            .child(header)
            .when(row_count > 0, |picker| {
                picker.child(
                    uniform_list(
                        "reaction-grid",
                        row_count,
                        cx.processor(|this, range, _, cx| this.grid_rows(range, cx)),
                    )
                    .track_scroll(&self.scroll)
                    .w_full()
                    .h(px(
                        ROW_HEIGHT * row_count.min(GRID_LIMIT / GRID_COLUMNS) as f32
                    )),
                )
            })
            .children(self.tone_menu(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{GRID_COLUMNS, search_reactions};

    #[test]
    fn search_by_name_returns_the_full_key_for_enter_and_never_matches_the_object_id() {
        let custom = ["party;0-demo-abc", "party-hat;0-demo-xyz"].map(str::to_owned);
        let hits = search_reactions(":PARTY:", &[], &custom);
        assert_eq!(hits[0], custom[0]);
        assert!(hits.contains(&custom[1]));
        assert!(hits.iter().any(|hit| chatsvc::custom_emoji(hit).is_none()));
        assert!(search_reactions("0-demo", &[], &custom).is_empty());
        assert!(search_reactions(":", &[], &custom).is_empty());
    }

    #[test]
    fn custom_matches_are_reachable_with_a_full_grid_of_builtin_hits() {
        let custom: Vec<_> = (0..50).map(|i| format!("team-{i};0-demo-{i}")).collect();
        let hits = search_reactions("a", &[], &custom);
        assert!(hits[..=GRID_COLUMNS].contains(&custom[0]));
        assert!(hits.contains(&custom[49]));
    }
}

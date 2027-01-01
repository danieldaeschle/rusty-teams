use app_ui_kit::settings_rows::switch;
use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_extras::confirm_record_action;
use super::call_transcript::TranscriptPanel;
use super::spoken_language::{language_section, language_select, on_language};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{
    CallModel, CaptionAttribution, CaptionColor, CaptionHeight, CaptionPosition, CaptionSize,
    RecordBlock, RecordFeature, record_actions,
};
use crate::i18n::tr;
use crate::theme;

const SETTINGS_WIDTH: f32 = 460.;
const CHIP_HEIGHT: f32 = 30.;
const SECTION_GAP: f32 = 14.;
const BLOCKED_WIDTH: f32 = 236.;
const LOCK_SIZE: f32 = 13.;
const REASON_SIZE: f32 = 11.;

pub fn record_items(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    if model.record_hidden() {
        return popup;
    }
    match model.record_menu_block() {
        Some((block, feature)) => blocked_items(
            popup,
            tr("calls.record.label"),
            Some(IconName::Video),
            block,
            feature,
        ),
        None => record_submenu(popup, window, cx, app, model),
    }
}

fn record_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    let actions: Vec<_> = record_actions(model.recording, model.transcribing)
        .into_iter()
        .map(|(action, label)| (action, label, model.action_block(action)))
        .collect();
    let app = app.clone();
    popup.submenu_with_icon(
        Some(Icon::new(IconName::Video)),
        tr("calls.record.label"),
        window,
        cx,
        move |mut menu, _, _| {
            for (action, label, blocked) in actions.clone() {
                if let Some((block, feature)) = blocked {
                    menu = blocked_items(menu, label, None, block, feature);
                    continue;
                }
                let app = app.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    confirm_record_action(&app, action, window, cx)
                }));
            }
            menu
        },
    )
}

fn blocked_items(
    mut popup: PopupMenu,
    label: impl Into<SharedString>,
    icon_name: Option<IconName>,
    block: RecordBlock,
    feature: RecordFeature,
) -> PopupMenu {
    let label: SharedString = label.into();
    let reason = block.reason(feature);
    let spoken_label = label.clone();
    let title = PopupMenuItem::element(move |_, _| {
        h_flex()
            .w(px(BLOCKED_WIDTH))
            .items_center()
            .justify_between()
            .child(label.clone())
            .when(block.locked(), |row| {
                row.child(icon(IconName::Lock, LOCK_SIZE, theme::text_muted()))
            })
    })
    .aria_label(spoken_label)
    .disabled(true);
    let detail = PopupMenuItem::element(move |_, _| {
        div()
            .w(px(BLOCKED_WIDTH))
            .pb(px(4.))
            .text_size(px(REASON_SIZE))
            .text_color(theme::text_faint())
            .child(reason)
    })
    .aria_label(reason)
    .disabled(true);
    popup = match icon_name {
        Some(icon_name) => popup
            .item(title.icon(icon_name))
            .item(detail.icon(Icon::empty())),
        None => popup.item(title).item(detail),
    };
    popup
}

pub fn transcript_and_settings_items(
    mut popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    let (transcript_app, settings_app) = (app.clone(), app.clone());
    // The panel lists the captions, so without them it stays empty.
    let captions = model.captions_allowed() || model.captions_on();
    if captions {
        popup = popup.item(
            PopupMenuItem::new(tr("calls.record.show_transcript"))
                .icon(IconName::LayoutList)
                .on_click(move |_, window, cx| open_transcript(&transcript_app, window, cx)),
        );
    }
    if captions || model.transcribing {
        popup = popup.item(
            PopupMenuItem::new(tr("calls.record.captions_settings"))
                .icon(IconName::Settings)
                .on_click(move |_, window, cx| open_captions_settings(&settings_app, window, cx)),
        );
    }
    popup
}

fn open_transcript(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let panel_app = app.clone();
    let panel = cx.new(|cx| TranscriptPanel::new(panel_app, window, cx));
    app.update(cx, |state, cx| state.open_call_transcript(panel.into(), cx));
}

fn choice_chip(
    id: String,
    label: &str,
    selected: bool,
    on_click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let (background, foreground) = if selected {
        (theme::accent(), theme::white())
    } else {
        (theme::surface_raised(), theme::text())
    };
    let tag = id.clone();
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || tag)
        .h(px(CHIP_HEIGHT))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(background)
        .text_color(foreground)
        .text_size(theme::text_label())
        .when(!selected, |chip| {
            chip.hover(|chip| chip.bg(theme::row_hover()))
        })
        .cursor_pointer()
        .role(Role::RadioButton)
        .aria_label(label.to_owned())
        .aria_toggled(Toggled::from(selected))
        .aria_selected(selected)
        .child(label.to_owned())
        .on_press(move |_, _, cx| on_click(cx))
}

fn section(title: String, chips: Vec<Stateful<Div>>) -> Stateful<Div> {
    v_flex()
        .id(title.clone())
        .role(Role::RadioGroup)
        .aria_label(title.clone())
        .gap(px(8.))
        .child(
            div()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted())
                .child(title),
        )
        .child(h_flex().flex_wrap().gap(px(8.)).children(chips))
}

fn color_chips(
    part: &str,
    selected: CaptionColor,
    app: &Entity<AppState>,
    choose: fn(&mut AppState, CaptionColor, &mut Context<AppState>),
) -> Vec<Stateful<Div>> {
    CaptionColor::ALL
        .into_iter()
        .map(|color| {
            let app = app.clone();
            choice_chip(
                format!("captions-{part}-{}", color.meta()),
                color.label(),
                selected == color,
                move |cx| app.update(cx, |state, cx| choose(state, color, cx)),
            )
        })
        .collect()
}

fn attribution_title(text: String) -> Stateful<Div> {
    read_text("title", text)
        .text_size(theme::text_label())
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text())
}

fn attribution_state(text: String) -> Stateful<Div> {
    read_text("state", text)
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
}

fn switch_row(
    id: &'static str,
    title: String,
    detail: Option<String>,
    on: bool,
    interactive: bool,
    toggle: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Switch)
        .aria_label(title.clone())
        .when_some(detail.clone(), |row, detail| row.aria_description(detail))
        .aria_toggled(Toggled::from(on))
        .aria_disabled(!interactive)
        .w_full()
        .px(px(12.))
        .py(px(10.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .when(interactive, |row| {
            row.cursor_pointer()
                .hover(|row| row.bg(theme::row_hover()))
                .on_press(move |_, _, cx| toggle(cx))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(title),
                )
                .children(detail.map(|detail| {
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(detail)
                })),
        )
        .child(switch(on).when(!interactive, |toggle| toggle.opacity(0.5)))
}

fn attribution_section(
    app: &Entity<AppState>,
    attribution: CaptionAttribution,
    read_only: bool,
    connected: bool,
) -> Div {
    let title = tr("settings.calls.identify_me_in_captions");
    let body: AnyElement = match attribution {
        CaptionAttribution::Known {
            identify_me,
            saving,
        } => {
            let detail = tr("settings.calls.identify_me_in_captions_detail");
            let interactive = !saving && !read_only;
            let app = app.clone();
            switch_row(
                "captions-settings-attribution",
                title,
                Some(detail),
                identify_me,
                interactive,
                move |cx| {
                    app.update(cx, |state, cx| {
                        state.set_caption_attribution(!identify_me, cx)
                    })
                },
            )
            .into_any_element()
        }
        CaptionAttribution::Loading => v_flex()
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .child(attribution_title(title))
            .child(attribution_state(tr("settings.calls.identify_me_loading")))
            .into_any_element(),
        CaptionAttribution::Unknown if connected => v_flex()
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .child(attribution_title(title))
            .child(attribution_state(tr("settings.calls.identify_me_loading")))
            .into_any_element(),
        CaptionAttribution::Unknown
        | CaptionAttribution::Unavailable
        | CaptionAttribution::LockedByPolicy => {
            let retry_app = app.clone();
            h_flex()
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .gap(px(12.))
                .items_center()
                .rounded(px(8.))
                .bg(theme::surface_raised())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(attribution_title(title))
                        .child(attribution_state(tr(
                            "settings.calls.identify_me_unavailable",
                        ))),
                )
                .child(
                    Button::new("captions-settings-attribution-retry")
                        .outline()
                        .compact()
                        .label(tr("common.retry"))
                        .on_click(move |_, _, cx| {
                            retry_app.update(cx, |state, cx| state.refresh_caption_attribution(cx))
                        }),
                )
                .into_any_element()
        }
    };
    v_flex()
        .gap(px(8.))
        .child(
            read_heading("speaker-name", tr("calls.record.speaker_name"))
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted()),
        )
        .child(body)
}

pub fn open_captions_settings(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    app.update(cx, |state, cx| state.refresh_caption_attribution(cx));
    let language = app
        .read(cx)
        .call
        .as_ref()
        .and_then(|call| call.model.caption_language.clone());
    let languages = language_select(language.as_deref(), window, cx);
    let language_app = app.clone();
    on_language(&languages, cx, move |tag, cx| {
        language_app.update(cx, |state, cx| state.choose_call_caption_language(tag, cx))
    });
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let state = app.read(cx);
        let (size, position) = (
            state.call_view.caption_size,
            state.call_view.caption_position,
        );
        let colors = state.call_view.caption_colors;
        let show_attribution = state.can_configure_caption_attribution();
        let attribution = state.caption_attribution;
        let read_only = state.mode.read_only;
        let connected = state.call_launcher.is_some() || state.mode.demo;
        let sizes = CaptionSize::ALL
            .iter()
            .map(|choice| {
                let app = app.clone();
                let choice = *choice;
                choice_chip(
                    format!("captions-size-{}", choice.meta()),
                    choice.label(),
                    size == choice,
                    move |cx| app.update(cx, |state, cx| state.set_call_caption_size(choice, cx)),
                )
            })
            .collect();
        let height = state.call_view.caption_height;
        let filter_profanity = state.filters_profanity();
        let filter_app = app.clone();
        let heights = CaptionHeight::ALL
            .into_iter()
            .map(|choice| {
                let app = app.clone();
                choice_chip(
                    format!("captions-height-{}", choice.meta()),
                    choice.label(),
                    height == choice,
                    move |cx| app.update(cx, |state, cx| state.set_call_caption_height(choice, cx)),
                )
            })
            .collect();
        let positions = CaptionPosition::ALL
            .iter()
            .map(|choice| {
                let app = app.clone();
                let choice = *choice;
                choice_chip(
                    format!("captions-position-{}", choice.meta()),
                    choice.label(),
                    position == choice,
                    move |cx| {
                        app.update(cx, |state, cx| state.set_call_caption_position(choice, cx))
                    },
                )
            })
            .collect();
        let text_colors = color_chips(
            "text",
            colors.text(),
            &app,
            AppState::set_call_caption_text_color,
        );
        let backgrounds = color_chips(
            "background",
            colors.background(),
            &app,
            AppState::set_call_caption_background,
        );
        dialog
            .title(tr("calls.record.captions_settings"))
            .w(px(SETTINGS_WIDTH))
            .child(
                v_flex()
                    .id("captions-settings")
                    .gap(px(SECTION_GAP))
                    .child(language_section(&languages))
                    .child(section(tr("calls.record.size"), sizes))
                    .child(section(tr("calls.record.height"), heights))
                    .child(section(tr("calls.record.position"), positions))
                    .child(section(tr("composer.format.font_color"), text_colors))
                    .child(section(tr("calls.record.background_color"), backgrounds))
                    .child(switch_row(
                        "captions-settings-filter-profanity",
                        tr("calls.record.filter_profanity"),
                        None,
                        filter_profanity,
                        !read_only,
                        move |cx| {
                            filter_app.update(cx, |state, cx| {
                                state.save_profanity_filter(!filter_profanity, cx)
                            })
                        },
                    ))
                    .when(show_attribution, |column| {
                        column.child(attribution_section(&app, attribution, read_only, connected))
                    }),
            )
            .footer(
                DialogFooter::new().child(
                    Button::new("captions-settings-done")
                        .primary()
                        .label(tr("common.done"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

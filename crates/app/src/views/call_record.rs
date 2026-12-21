use calling::SPOKEN_LANGUAGES;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_extras::confirm_record_action;
use super::call_transcript::TranscriptPanel;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{
    CallModel, CaptionPosition, CaptionSize, RecordBlock, RecordFeature, record_actions,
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
    .disabled(true);
    let detail = PopupMenuItem::element(move |_, _| {
        div()
            .w(px(BLOCKED_WIDTH))
            .pb(px(4.))
            .text_size(px(REASON_SIZE))
            .text_color(theme::text_faint())
            .child(reason)
    })
    .disabled(true);
    popup = match icon_name {
        Some(icon_name) => popup
            .item(title.icon(icon_name))
            .item(detail.icon(Icon::empty())),
        None => popup.item(title).item(detail),
    };
    popup
}

pub fn transcript_and_settings_items(popup: PopupMenu, app: &Entity<AppState>) -> PopupMenu {
    let (transcript_app, settings_app) = (app.clone(), app.clone());
    popup
        .item(
            PopupMenuItem::new(tr("calls.record.show_transcript"))
                .icon(IconName::LayoutList)
                .on_click(move |_, window, cx| open_transcript(&transcript_app, window, cx)),
        )
        .item(
            PopupMenuItem::new(tr("calls.record.captions_settings"))
                .icon(IconName::Settings)
                .on_click(move |_, window, cx| open_captions_settings(&settings_app, window, cx)),
        )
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
        (theme::accent(), theme::on_accent())
    } else {
        (theme::surface_raised(), theme::text())
    };
    div()
        .id(ElementId::Name(id.into()))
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
        .child(label.to_owned())
        .on_click(move |_, _, cx| on_click(cx))
}

fn section(title: String, chips: Vec<Stateful<Div>>) -> Div {
    v_flex()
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

pub fn open_captions_settings(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let state = app.read(cx);
        let language = state
            .call
            .as_ref()
            .and_then(|call| call.model.caption_language.clone());
        let (size, position) = (
            state.call_view.caption_size,
            state.call_view.caption_position,
        );
        let languages = SPOKEN_LANGUAGES
            .iter()
            .map(|(tag, label)| {
                let app = app.clone();
                let chosen = *tag;
                choice_chip(
                    format!("captions-language-{tag}"),
                    label,
                    language.as_deref() == Some(tag),
                    move |cx| {
                        app.update(cx, |state, cx| {
                            state.choose_call_caption_language(chosen, cx)
                        })
                    },
                )
            })
            .collect();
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
        dialog
            .title(tr("calls.record.captions_settings"))
            .w(px(SETTINGS_WIDTH))
            .child(
                v_flex()
                    .id("captions-settings")
                    .gap(px(SECTION_GAP))
                    .child(section(tr("calls.record.spoken_language"), languages))
                    .child(section(tr("calls.record.size"), sizes))
                    .child(section(tr("calls.record.position"), positions)),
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

//! Adding, renaming and removing a tab at the top of a chat or channel.
use app_ui_kit::spoken::{read_news, read_text};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use state::chat_tabs::{link_tab_name, web_address};
use store::ChannelTabRecord;
use teams_core::{NewTab, TabTarget};

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const TAB_DIALOG_CONFIRM: &str = "chat-tab-confirm";
pub const TAB_DIALOG_LINK: &str = "chat-tab-link";
pub const TAB_DIALOG_NAME: &str = "chat-tab-name";

fn field(value: &str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(value.to_owned(), window, cx);
        input
    })
}

fn labelled(label: String, tag: &'static str, input: &Entity<InputState>) -> Div {
    v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            div()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(label.clone()),
        )
        .child(
            div()
                .debug_selector(move || tag.into())
                .child(Input::new(input).aria_label(label)),
        )
}

/// What stands in the dialog, and what its button does with it.
struct Form {
    title: String,
    confirm: String,
    note: Option<String>,
    fields: Vec<(String, &'static str, Entity<InputState>)>,
}

/// `submit` answers with what is wrong.
fn open_form(
    form: Form,
    submit: impl Fn(&mut App) -> Result<(), String> + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    // The number of tries: the same problem is said again after each.
    let problem: Entity<(usize, Option<String>)> = cx.new(|_| (0, None));
    let first = form.fields[0].2.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (submit, problem_slot) = (submit.clone(), problem.clone());
        let run = move |window: &mut Window, cx: &mut App| match submit(cx) {
            Ok(()) => window.close_dialog(cx),
            Err(text) => {
                problem_slot.update(cx, |(tries, slot), cx| {
                    *tries += 1;
                    *slot = Some(text);
                    cx.notify();
                });
                window.refresh();
            }
        };
        let on_enter = run.clone();
        let cancel = Button::new("chat-tab-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new(TAB_DIALOG_CONFIRM)
            .debug_selector(|| TAB_DIALOG_CONFIRM.into())
            .label(form.confirm.clone())
            .primary()
            .on_click(move |_, window, cx| run(window, cx));
        let fields = form.fields.iter();
        let (tries, problem) = problem.read(cx).clone();
        dialog
            .title(form.title.clone())
            .child(
                v_flex()
                    .w_full()
                    .gap(px(12.))
                    .pb(px(4.))
                    .children(fields.map(|(label, tag, input)| labelled(label.clone(), tag, input)))
                    .children(form.note.clone().map(|note| {
                        read_text("chat-tab-note", note)
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                    }))
                    .children(problem.map(|text| {
                        read_news(("chat-tab-problem", tries), text)
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                    })),
            )
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(move |_, window, cx| {
                on_enter(window, cx);
                false
            })
    });
    first.update(cx, |input, cx| input.focus(window, cx));
}

/// `link` is what the first field starts with.
pub fn open_add_tab_dialog(
    app: Entity<AppState>,
    conversation_id: String,
    link: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (link, name) = (field(link, window, cx), field("", window, cx));
    let form = Form {
        title: tr("chat_tabs.add_website"),
        confirm: tr("common.add"),
        note: Some(tr("chat_tabs.opens_in_browser")),
        fields: vec![
            (tr("chat_tabs.link"), TAB_DIALOG_LINK, link.clone()),
            (tr("chat_tabs.title"), TAB_DIALOG_NAME, name.clone()),
        ],
    };
    let submit = move |cx: &mut App| {
        let Some(address) = web_address(&link.read(cx).value()) else {
            return Err(tr("chat_tabs.invalid_link"));
        };
        let typed = name.read(cx).value().trim().to_owned();
        let name = match typed.is_empty() {
            true => link_tab_name(&address),
            false => typed,
        };
        if app.read(cx).tab_name_taken(&conversation_id, &name, None) {
            return Err(tr("chat_tabs.name_taken"));
        }
        let target = TabTarget::Link(address);
        app.update(cx, |state, cx| {
            state.add_tab(&conversation_id, NewTab { name, target }, cx)
        });
        Ok(())
    };
    open_form(form, submit, window, cx);
}

pub fn open_rename_tab_dialog(
    app: Entity<AppState>,
    conversation_id: String,
    tab: ChannelTabRecord,
    window: &mut Window,
    cx: &mut App,
) {
    let name = field(&tab.name, window, cx);
    let form = Form {
        title: tr("chat_tabs.rename"),
        confirm: tr("common.save"),
        note: None,
        fields: vec![(tr("chat_tabs.name"), TAB_DIALOG_NAME, name.clone())],
    };
    let submit = move |cx: &mut App| {
        let name = name.read(cx).value().trim().to_owned();
        if name.is_empty() || name == tab.name {
            return Ok(());
        }
        if (app.read(cx)).tab_name_taken(&conversation_id, &name, Some(&tab.tab_id)) {
            return Err(tr("chat_tabs.name_taken"));
        }
        app.update(cx, |state, cx| {
            state.rename_tab(&conversation_id, &tab.tab_id, &name, cx)
        });
        Ok(())
    };
    open_form(form, submit, window, cx);
}

pub fn confirm_remove_tab(
    app: Entity<AppState>,
    conversation_id: String,
    tab: ChannelTabRecord,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, conversation_id, tab_id) =
            (app.clone(), conversation_id.clone(), tab.tab_id.clone());
        let cancel = Button::new("chat-tab-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new(TAB_DIALOG_CONFIRM)
            .debug_selector(|| TAB_DIALOG_CONFIRM.into())
            .label(tr("chat_tabs.remove_yes"))
            .primary()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| {
                    state.remove_tab(&conversation_id, &tab_id, cx)
                });
                window.close_dialog(cx);
            });
        alert
            .title(tr("chat_tabs.remove_question"))
            .description(tr_with("chat_tabs.remove_body", &[("name", &tab.name)]))
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

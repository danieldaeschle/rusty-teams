//! "New contact" and "Edit contact", and the question before a contact is deleted.

use app_ui_kit::spoken::read_news;
use chatsvc::contact_book::Contact;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const DIALOG_WIDTH: f32 = 560.;
const DIALOG_MARGIN: f32 = 260.;
const FIELD_GAP: f32 = 14.;
const LABEL_GAP: f32 = 6.;
const NOTES_ROWS: (usize, usize) = (2, 5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    FirstName,
    LastName,
    Email,
    OtherEmail,
    MobilePhone,
    BusinessPhone,
    HomePhone,
    Company,
    JobTitle,
    Department,
    Office,
}

/// Two fields a line; the last line has one.
const LINES: [&[Field]; 6] = [
    &[Field::FirstName, Field::LastName],
    &[Field::Email, Field::OtherEmail],
    &[Field::MobilePhone, Field::BusinessPhone],
    &[Field::HomePhone, Field::Company],
    &[Field::JobTitle, Field::Department],
    &[Field::Office],
];

fn fields() -> impl Iterator<Item = Field> {
    LINES.iter().flat_map(|line| line.iter().copied())
}

impl Field {
    fn label(self) -> String {
        tr(match self {
            Self::FirstName => "contacts.first_name",
            Self::LastName => "contacts.last_name",
            Self::Email => "contacts.email",
            Self::OtherEmail => "contacts.other_email",
            Self::MobilePhone => "contacts.mobile_phone",
            Self::BusinessPhone => "contacts.business_phone",
            Self::HomePhone => "contacts.home_phone",
            Self::Company => "contacts.company",
            Self::JobTitle => "contacts.job_title",
            Self::Department => "contacts.department",
            Self::Office => "contacts.office",
        })
    }

    fn read(self, contact: &Contact) -> String {
        let nth = |list: &[String], index: usize| list.get(index).cloned().unwrap_or_default();
        match self {
            Self::FirstName => contact.first_name.clone(),
            Self::LastName => contact.last_name.clone(),
            Self::Email => nth(&contact.emails, 0),
            Self::OtherEmail => nth(&contact.emails, 1),
            Self::MobilePhone => contact.mobile_phone.clone(),
            Self::BusinessPhone => nth(&contact.business_phones, 0),
            Self::HomePhone => nth(&contact.home_phones, 0),
            Self::Company => contact.company.clone(),
            Self::JobTitle => contact.job_title.clone(),
            Self::Department => contact.department.clone(),
            Self::Office => contact.office.clone(),
        }
    }
}

/// `before` with what the form holds. A second business number or a third address has no field,
/// so it stays as it was.
fn filled(before: &Contact, value: impl Fn(Field) -> String, notes: String) -> Contact {
    let list = |old: &[String], shown: &[Field]| -> Vec<String> {
        let kept = old.iter().skip(shown.len()).cloned();
        let typed = shown.iter().map(|field| value(*field));
        (typed.chain(kept).filter(|text| !text.is_empty())).collect()
    };
    let mut contact = Contact {
        first_name: value(Field::FirstName),
        last_name: value(Field::LastName),
        emails: list(&before.emails, &[Field::Email, Field::OtherEmail]),
        mobile_phone: value(Field::MobilePhone),
        business_phones: list(&before.business_phones, &[Field::BusinessPhone]),
        home_phones: list(&before.home_phones, &[Field::HomePhone]),
        company: value(Field::Company),
        job_title: value(Field::JobTitle),
        department: value(Field::Department),
        office: value(Field::Office),
        notes,
        ..before.clone()
    };
    if (&contact.first_name, &contact.last_name) != (&before.first_name, &before.last_name) {
        contact.display_name = format!("{} {}", contact.first_name, contact.last_name)
            .trim()
            .to_owned();
    }
    contact
}

/// A mailbox can hold contacts without anything in them.
pub fn shown_name(contact: &Contact) -> String {
    match contact.title() {
        "" => tr("profile_card.unknown_person"),
        title => title.to_owned(),
    }
}

fn is_email(text: &str) -> bool {
    let parts = text.split_once('@');
    !text.contains(char::is_whitespace)
        && parts.is_some_and(|(name, host)| {
            !name.is_empty() && !host.contains('@') && !host.trim_matches('.').is_empty()
        })
}

pub struct ContactForm {
    app: Entity<AppState>,
    /// `None` saves a new contact.
    saved: Option<Contact>,
    start: Contact,
    inputs: Vec<(Field, Entity<InputState>)>,
    notes: Entity<TextareaState>,
    invalid_email: bool,
    saving: Option<Task<()>>,
    _changes: Vec<Subscription>,
}

impl ContactForm {
    fn new(
        app: Entity<AppState>,
        saved: Option<Contact>,
        start: Contact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut changes = Vec::new();
        let mut inputs = Vec::new();
        for field in fields() {
            let value = field.read(&start);
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            changes.push(cx.subscribe_in(&input, window, Self::on_input));
            inputs.push((field, input));
        }
        let notes = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(NOTES_ROWS.0, NOTES_ROWS.1)
                .default_value(start.notes.clone())
        });
        changes.push(cx.observe(&notes, |_, _, cx| cx.notify()));
        ContactForm {
            app,
            saved,
            start,
            inputs,
            notes,
            invalid_email: false,
            saving: None,
            _changes: changes,
        }
    }

    fn on_input(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.invalid_email = false;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            _ => {}
        }
    }

    fn contact(&self, cx: &App) -> Contact {
        let value = |field: Field| {
            let input = self.inputs.iter().find(|(known, _)| *known == field);
            input.map_or(String::new(), |(_, input)| {
                input.read(cx).value().trim().to_owned()
            })
        };
        filled(
            &self.start,
            value,
            self.notes.read(cx).value().trim().to_owned(),
        )
    }

    /// The dialog stays open until the contact is saved, so a failure loses nothing.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let contact = self.contact(cx);
        if self.saving.is_some() || !contact.can_be_saved() {
            return;
        }
        // Outlook also saves Exchange addresses, which look different.
        let mut typed = (contact.emails.iter()).filter(|email| !self.start.emails.contains(email));
        if !typed.all(|email| is_email(email)) {
            self.invalid_email = true;
            cx.notify();
            return;
        }
        let before = self.saved.clone();
        let save = (self.app).update(cx, |state, cx| state.save_contact(before, contact, cx));
        let dialog_id = window.top_dialog(cx);
        self.saving = Some(cx.spawn_in(window, async move |form, cx| {
            let saved = save.await;
            form.update_in(cx, |form, window, cx| {
                form.saving = None;
                if saved {
                    window.close_dialog_id(dialog_id, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

fn labeled(label: String, input: impl IntoElement) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(LABEL_GAP))
        .child(
            div()
                .text_size(theme::text_small())
                .text_color(theme::text_soft())
                .child(label),
        )
        .child(input)
}

impl Render for ContactForm {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut inputs = self.inputs.iter();
        let lines = LINES.iter().map(|line| {
            let row = inputs.by_ref().take(line.len()).map(|(field, input)| {
                let label = field.label();
                labeled(label.clone(), Input::new(input).aria_label(label))
            });
            h_flex().gap(px(FIELD_GAP)).items_start().children(row)
        });
        let lines: Vec<Div> = lines.collect();
        let height = (f32::from(window.viewport_size().height) - DIALOG_MARGIN).max(160.);
        div()
            .id("contact-form")
            .debug_selector(|| "contact-form".into())
            .max_h(px(height))
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .gap(px(FIELD_GAP))
                    .pb(px(4.))
                    .children(lines)
                    .child(labeled(
                        tr("contacts.notes"),
                        Textarea::new(&self.notes).aria_label(tr("contacts.notes")),
                    ))
                    .children(self.invalid_email.then(|| {
                        read_news("contact-invalid-email", tr("contacts.invalid_email"))
                            .text_size(theme::text_small())
                            .text_color(theme::red_soft())
                    })),
            )
    }
}

/// `saved` is the contact to change. Without one a new contact starts with what `start` holds.
pub fn open_contact_form(
    app: &Entity<AppState>,
    saved: Option<Contact>,
    start: Contact,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match &saved {
        Some(_) => "contacts.edit_contact",
        None => "contacts.new_contact",
    };
    let app = app.clone();
    let form = cx.new(|cx| ContactForm::new(app, saved, start, window, cx));
    open_form(form, title, window, cx);
}

fn open_form(form: Entity<ContactForm>, title: &'static str, window: &mut Window, cx: &mut App) {
    let first = form.read(cx).inputs.first().map(|(_, input)| input.clone());
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit = form.clone();
        let shown = form.read(cx);
        let saving = shown.saving.is_some();
        let blocked = saving || !shown.contact(cx).can_be_saved();
        let footer = DialogFooter::new()
            .child(
                Button::new("contact-cancel")
                    .label(tr("common.cancel"))
                    .disabled(saving)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("contact-save")
                    .debug_selector(|| "contact-save".into())
                    .primary()
                    .label(tr("common.save"))
                    .loading(saving)
                    .disabled(blocked)
                    .on_click(move |_, window, cx| {
                        submit.update(cx, |form, cx| form.submit(window, cx));
                    }),
            );
        dialog
            .title(tr(title))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .footer(footer)
            // Enter in a field submits, and a contact without anything keeps the dialog open.
            .on_ok(|_, _, _| false)
            // The contact is listed, or the failure told, by the form that waits for the answer.
            .on_cancel(move |_, _, _| !saving)
    });
    window.defer(cx, move |window, cx| {
        if let Some(first) = first {
            first.update(cx, |input, cx| input.focus(window, cx));
        }
    });
}

pub fn confirm_delete_contact(
    app: &Entity<AppState>,
    contact: &Contact,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let (id, name) = (contact.id.clone(), shown_name(contact));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, id) = (app.clone(), id.clone());
        let cancel = Button::new("contact-delete-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("contact-delete-confirm")
            .debug_selector(|| "contact-delete-confirm".into())
            .label(tr("common.delete"))
            .primary()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| state.delete_contact(&id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("contacts.delete_title"))
            .description(tr_with("contacts.delete_text", &[("name", name.as_str())]))
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::contact_book::Contact;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        AppContext as _, InteractiveElement as _, Modifiers, ParentElement as _, Task,
        TestAppContext, VisualTestContext, WindowOptions, div, point, px,
    };

    use super::{ContactForm, Field, filled, is_email, open_form};
    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn a_saved_contact_closes_its_form_and_not_the_question_above_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let page = visual.update(|window, cx| {
            let demo = Mode {
                demo: true,
                ..Mode::default()
            };
            let app = cx.new(|_| AppState::new(store, demo));
            let page = cx.focus_handle();
            page.focus(window, cx);
            let start = Contact {
                first_name: "Zoe".into(),
                ..Contact::default()
            };
            let form = cx.new(|cx| ContactForm::new(app, None, start, window, cx));
            open_form(form.clone(), "contacts.new_contact", window, cx);
            form.update(cx, |form, cx| form.submit(window, cx));
            window.open_dialog(cx, |dialog, _, _| {
                dialog.child(div().debug_selector(|| "question".into()).child("Quit?"))
            });
            page
        });
        visual.run_until_parked();
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert!(visual.debug_bounds("contact-form").is_none());
        assert!(visual.debug_bounds("question").is_some());
        visual.update(|window, cx| {
            window.close_dialog(cx);
            assert!(page.is_focused(window), "the page behind has the keyboard");
        });
    }

    #[gpui_kit::test]
    fn the_form_stays_open_while_the_contact_is_saved(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let form = visual.update(|window, cx| {
            let app = cx.new(|_| AppState::new(store, Default::default()));
            let start = Contact::default();
            let form = cx.new(|cx| ContactForm::new(app, None, start, window, cx));
            open_form(form.clone(), "contacts.new_contact", window, cx);
            form
        });
        for saving in [true, false] {
            visual.update(|window, cx| {
                form.update(cx, |form, _| form.saving = saving.then(|| Task::ready(())));
                window.refresh();
            });
            visual.run_until_parked();
            visual.simulate_keystrokes("escape");
            if saving {
                visual.simulate_click(point(px(5.), px(200.)), Modifiers::default());
            }
            visual.run_until_parked();
            assert_eq!(visual.debug_bounds("contact-form").is_some(), saving);
        }
    }

    #[test]
    fn what_has_no_field_stays_when_a_contact_is_edited() {
        let before = Contact {
            id: "one".into(),
            display_name: "Dr. Ada Example".into(),
            first_name: "Ada".into(),
            last_name: "Example".into(),
            nickname: "Addie".into(),
            emails: ["a@example.com", "b@example.com", "c@example.com"]
                .map(String::from)
                .into(),
            business_phones: vec!["1".into(), "2".into()],
            ..Contact::default()
        };
        assert_eq!(
            filled(&before, |field| field.read(&before), String::new()),
            before
        );
        let changed = filled(
            &before,
            |field| match field {
                Field::Email => String::new(),
                Field::LastName => "Sample".into(),
                field => field.read(&before),
            },
            "Note".into(),
        );
        assert_eq!(changed.emails, ["b@example.com", "c@example.com"]);
        assert_eq!(changed.business_phones, ["1", "2"]);
        assert_eq!(changed.display_name, "Ada Sample");
        assert_eq!(
            (changed.nickname, changed.notes),
            ("Addie".into(), "Note".into())
        );
    }

    #[test]
    fn an_address_needs_a_name_and_a_host() {
        assert!(is_email("ada@example.com"));
        for wrong in [
            "ada",
            "@example.com",
            "ada@",
            "ada@.",
            "a da@example.com",
            "a@b@c",
        ] {
            assert!(!is_email(wrong), "{wrong}");
        }
    }
}

use std::sync::Arc;

use chatsvc::outlook_contacts::Contact;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::app_state::{AppEvent, AppState};
use crate::demo::MARA_ID;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

const FORM: &str = "contact-form";
const PAGE: &str = "shell/islands/main/contacts-view";

pub(super) fn contacts_page(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    // Demo profiles load on their own thread.
    cx.executor().allow_parking();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(900.)));
    app.update(&mut visual, |state, cx| state.open_contacts(cx));
    collect(&mut visual, None);
    (visual, app)
}

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag);
    let bounds = bounds.unwrap_or_else(|| panic!("{tag} is on screen"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn contact(visual: &VisualTestContext, app: &Entity<AppState>, title: &str) -> Option<Contact> {
    app.read_with(visual, |state, _| {
        let mut list = state.contacts.list.iter();
        list.find(|contact| contact.title() == title).cloned()
    })
}

#[gpui_kit::test]
fn a_new_contact_needs_something_filled_in_and_a_real_address(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    click(&mut visual, "contacts-add");
    visual.simulate_keystrokes("enter");
    collect(&mut visual, None);
    assert!(visual.debug_bounds(FORM).is_some(), "nothing is filled in");
    visual.simulate_input("Zoe");
    visual.simulate_keystrokes("tab");
    visual.simulate_input("Quill");
    visual.simulate_keystrokes("tab");
    visual.simulate_input("zoe");
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_some(), "not an address");
    visual.simulate_input("@example.com");
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_none());
    let saved = contact(&visual, &app, "Zoe Quill").expect("the new contact");
    assert_eq!(saved.emails, ["zoe@example.com"]);
    assert!(visual.debug_bounds("contact/Zoe Quill").is_some());
}

#[gpui_kit::test]
fn a_click_opens_the_card_of_a_colleague_and_the_form_of_anybody_else(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    click(&mut visual, "contact/Amelia Stone");
    assert!(visual.debug_bounds(FORM).is_some());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("Amy");
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_none());
    let changed = contact(&visual, &app, "Amy Stone").expect("the changed contact");
    assert_eq!(changed.company, "Fabrikam");
    app.update(&mut visual, |state, _| {
        let profile = crate::demo_profiles::profile(MARA_ID).map(Arc::new);
        let entry = state.profiles.entry(MARA_ID.to_owned()).or_default();
        (entry.profile, entry.fetching) = (profile, true);
    });
    click(&mut visual, "contact/Mara Lindqvist");
    assert!(visual.debug_bounds(FORM).is_none());
    assert!(visual.debug_bounds("profile-save-contact").is_some());
    app.read_with(&visual, |state, _| assert!(state.contacts.open));
}

#[gpui_kit::test]
fn the_page_fits_every_window_and_closes_with_escape(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = contacts_page(cx);
    for width in [640., 800., 1000., 1440.] {
        visual.simulate_resize(size(px(width), px(600.)));
        collect(&mut visual, None);
        let page = visual.debug_bounds(PAGE).expect("the page");
        for tag in [
            "contacts-add",
            "contacts-close",
            "contacts-sort",
            "contact/Mara Lindqvist",
            "contact-more",
        ] {
            let part = visual.debug_bounds(tag);
            let part = part.unwrap_or_else(|| panic!("{tag} at {width}"));
            assert!(
                part.left() >= page.left() && part.right() <= page.right(),
                "{tag} at {width}: {part:?} in {page:?}"
            );
        }
    }
    app.update(&mut visual, |state, cx| {
        state.contacts.list.push(Contact::default());
        cx.emit(AppEvent::Contacts);
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds("contact/Unknown person").is_some());
    visual.simulate_keystrokes("escape");
    collect(&mut visual, None);
    app.read_with(&visual, |state, _| assert!(!state.contacts.open));
}

#[gpui_kit::test]
fn a_page_opened_again_lists_everybody(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    click(&mut visual, "contacts-find");
    visual.simulate_input("mara");
    collect(&mut visual, None);
    assert!(visual.debug_bounds("contact/Amelia Stone").is_none());
    for open in [false, true] {
        app.update(&mut visual, |state, cx| match open {
            true => state.open_contacts(cx),
            // Another page takes its place.
            false => state.open_organization(MARA_ID, cx),
        });
        collect(&mut visual, None);
    }
    assert!(visual.debug_bounds("contact/Amelia Stone").is_some());
}

#[gpui_kit::test]
fn the_calls_page_leads_to_the_contacts(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    app.update(&mut visual, |state, cx| state.close_contacts(cx));
    collect(&mut visual, None);
    click(&mut visual, "rail/calls");
    click(&mut visual, "calls-view-contacts");
    assert!(visual.debug_bounds(PAGE).is_some());
}

#[gpui_kit::test]
fn an_exchange_address_does_not_stop_a_change(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    app.update(&mut visual, |state, cx| {
        state.contacts.list.push(Contact {
            id: "exchange".into(),
            display_name: "Aaron Exchange".into(),
            first_name: "Aaron".into(),
            emails: vec!["/o=Example/cn=Recipients/cn=aaron".into()],
            ..Contact::default()
        });
        cx.emit(AppEvent::Contacts);
    });
    collect(&mut visual, None);
    click(&mut visual, "contact/Aaron Exchange");
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("Ari");
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_none());
    assert!(contact(&visual, &app, "Ari").is_some());
}

#[gpui_kit::test]
fn a_contact_that_is_not_saved_stays_in_the_form(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    click(&mut visual, "contacts-add");
    visual.simulate_input("Zoe");
    app.update(&mut visual, |state, _| state.mode.read_only = true);
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_some());
    app.update(&mut visual, |state, _| state.mode.read_only = false);
    click(&mut visual, "contact-save");
    assert!(visual.debug_bounds(FORM).is_none());
    assert!(contact(&visual, &app, "Zoe").is_some());
}

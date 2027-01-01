use std::sync::Arc;

use app_people::views::contact_categories::open_contact_categories;
use chatsvc::contact_book::Contact;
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

fn is_listed(visual: &mut VisualTestContext, name: &'static str) -> bool {
    visual.debug_bounds(name).is_some()
}

#[gpui_kit::test]
fn the_star_puts_a_contact_into_the_favorites(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    click(&mut visual, "contacts-folder/favorites");
    assert!(is_listed(&mut visual, "contact/Mara Lindqvist"));
    assert!(!is_listed(&mut visual, "contact/Amelia Stone"));
    let amelia = contact(&visual, &app, "Amelia Stone").unwrap().id;
    app.update(&mut visual, |state, cx| {
        state.set_contact_favorite(&amelia, true, cx)
    });
    collect(&mut visual, None);
    assert!(is_listed(&mut visual, "contact/Amelia Stone"));
    app.update(&mut visual, |state, cx| {
        for contact in state.contacts.list.clone() {
            state.set_contact_favorite(&contact.id, false, cx);
        }
    });
    collect(&mut visual, None);
    click(&mut visual, "contacts-go-to-all");
    assert!(is_listed(&mut visual, "contact/Samir Haddad"));
}

#[gpui_kit::test]
fn a_new_category_is_made_by_name_and_goes_with_its_last_contact(cx: &mut TestAppContext) {
    let (mut visual, app) = contacts_page(cx);
    let samir = contact(&visual, &app, "Samir Haddad").unwrap().id;
    visual.update(|window, cx| open_contact_categories(&app, &samir, window, cx));
    collect(&mut visual, None);
    visual.simulate_input("Advisors");
    collect(&mut visual, None);
    click(&mut visual, "category-color/teal_dark");
    click(&mut visual, "category-create");
    assert!(visual.debug_bounds("contact-categories").is_none());
    let own = app.read_with(&visual, |state, _| {
        state.contacts.categories_of(&samir).to_vec()
    });
    assert_eq!((own[0].name.as_str(), own[0].color), ("Advisors", Some(20)));
    click(&mut visual, "contacts-folder/category/Advisors");
    assert!(is_listed(&mut visual, "contact/Samir Haddad"));
    assert!(!is_listed(&mut visual, "contact/Amelia Stone"));

    visual.update(|window, cx| open_contact_categories(&app, &samir, window, cx));
    collect(&mut visual, None);
    click(&mut visual, "categories-clear");
    assert!(
        visual
            .debug_bounds("contacts-folder/category/Advisors")
            .is_none()
    );
    assert!(
        is_listed(&mut visual, "contact/Amelia Stone"),
        "all contacts again"
    );
}

#[gpui_kit::test]
fn a_narrow_window_has_a_menu_in_place_of_the_folders(cx: &mut TestAppContext) {
    let (mut visual, _app) = contacts_page(cx);
    assert!(visual.debug_bounds("contacts-folder-menu").is_none());
    visual.simulate_resize(size(px(800.), px(700.)));
    collect(&mut visual, None);
    assert!(visual.debug_bounds("contacts-folder/all").is_none());
    assert!(visual.debug_bounds("contacts-folder-menu").is_some());
}

#[gpui_kit::test]
fn only_people_of_other_organizations_can_be_blocked(cx: &mut TestAppContext) {
    let (visual, app) = contacts_page(cx);
    let person = |tenant: &str| Contact {
        user_id: "ada".into(),
        tenant_id: tenant.into(),
        ..Contact::default()
    };
    app.read_with(&visual, |state, _| {
        let can_block = |contact: &Contact| state.contacts.can_block(contact, false);
        assert!(can_block(&person("fabrikam")));
        assert!(!can_block(&person("contoso")) && !can_block(&person("")));
        assert!(!can_block(&Contact::default()));
        assert!(state.contacts.can_block(&person("contoso"), true));
    });
}

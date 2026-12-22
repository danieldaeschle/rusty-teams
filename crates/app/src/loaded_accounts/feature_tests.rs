//! What the notifications, the rail and the account menu do with several loaded accounts. Here
//! because only the shell loads accounts.

mod notifications {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use crate::app_state::AppState;
    use crate::loaded_accounts::tests::{FIRST, SECOND, slot, two_accounts};
    use crate::notify::rules::Corner;
    use crate::notify::{NotificationCenter, org_turned_on, settings};

    /// The main window of `first`, which makes the notification center.
    fn main_window(first: &Entity<AppState>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::theme::apply(cx);
            crate::views::shell::install_globals(
                first,
                app_base::user_activity::UserInput::new(),
                cx,
            );
            crate::agents::install(first.clone(), cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    crate::loaded_accounts::MainRoot::new(
                        None,
                        crate::views::shell::Startup::default(),
                        window,
                        cx,
                    )
                })
            })
            .expect("open the main window");
        });
        cx.run_until_parked();
    }

    fn center(cx: &mut TestAppContext) -> Entity<NotificationCenter> {
        cx.update(|cx| crate::views::shell::notification_center(cx))
            .expect("the main window made the notification center")
    }

    #[gpui_kit::test]
    fn a_toast_of_a_hidden_account_without_orgs_opens_in_that_account(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        main_window(&first, cx);
        let center = center(cx);
        // A personal account has no org to switch to.
        cx.update(|cx| second.update(cx, |state, _| state.orgs.list.clear()));
        let chat = cx.update(|cx| {
            let state = second.read(cx);
            assert!(state.orgs.current().is_none());
            let open = state
                .selection
                .as_ref()
                .map(|selection| selection.conversation_id().to_owned());
            state
                .sidebar
                .chats
                .iter()
                .map(|chat| chat.id.clone())
                .find(|id| Some(id) != open.as_ref())
                .expect("the demo has a chat that is not open")
        });
        let toast = cx.update(|cx| {
            center.update(cx, |center, cx| {
                center.present_message_from(&second, &chat, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|cx| center.update(cx, |center, cx| center.activate(toast, cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            assert!(second.read(cx).shown && !first.read(cx).shown);
            let selected = second
                .read(cx)
                .selection
                .as_ref()
                .map(|selection| selection.conversation_id().to_owned());
            assert_eq!(
                selected,
                Some(chat.clone()),
                "the chat opens in its account"
            );
            let in_first = first
                .read(cx)
                .selection
                .as_ref()
                .map(|selection| selection.conversation_id().to_owned());
            assert_ne!(in_first, Some(chat.clone()), "not in the shown account");
        });
    }

    #[gpui_kit::test]
    fn an_org_turned_off_sends_no_toasts(cx: &mut TestAppContext) {
        let (_accounts, first, second) = two_accounts(cx);
        main_window(&first, cx);
        let center = center(cx);
        let org = crate::loaded_accounts::tests::guest(&second, cx);
        let toasts =
            |cx: &mut TestAppContext| center.read_with(cx, |center, _| center.open_toasts());
        let message = |id: &str| crate::org_watch::OrgMessage {
            org: org.clone(),
            conversation_id: format!("19:{id}@thread.v2"),
            message_id: id.to_owned(),
            chat_title: "Fabrikam".to_owned(),
            sender_name: "Mara Lindqvist".to_owned(),
            preview: "Hello".to_owned(),
            direct: true,
        };
        let before = toasts(cx);
        let on = message("on");
        cx.update(|cx| {
            second.update(cx, |_, cx| {
                cx.emit(crate::app_state::AppEvent::OrgMessage(on))
            })
        });
        cx.run_until_parked();
        assert_eq!(toasts(cx), before + 1, "an org that is on sends its toast");

        // The guest org loaded behind the window, with its own sync.
        cx.update(|cx| crate::loaded_accounts::show_org(slot(SECOND), org.clone(), cx));
        cx.update(|cx| crate::loaded_accounts::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        let guest_state = cx.update(|cx| {
            crate::loaded_accounts::all_states(cx)
                .into_iter()
                .find(|state| state.read(cx).orgs.active_guest() == Some(&org))
                .expect("the guest org is loaded")
        });
        let chat = cx.update(|cx| {
            guest_state
                .read(cx)
                .sidebar
                .chats
                .first()
                .map(|chat| chat.id.clone())
                .expect("the demo guest org has chats")
        });
        let arrive = |id: &str, cx: &mut TestAppContext| {
            let record = store::MessageRecord {
                subject: None,
                conversation_id: chat.clone(),
                message_id: id.to_owned(),
                reply_to_id: None,
                sender_id: Some("8:orgid:someone-else".to_owned()),
                sender_name: Some("Mara Lindqvist".to_owned()),
                sender_application_id: None,
                links_json: "[]".to_owned(),
                created_at: chrono::Utc::now() + chrono::Duration::seconds(1),
                edited_at: None,
                deleted: false,
                body_html: "Hello".to_owned(),
                attachments_json: "[]".to_owned(),
                reactions_json: "[]".to_owned(),
                mentions_json: "[]".to_owned(),
                call_event_json: None,
                importance: Default::default(),
            };
            cx.update(|cx| {
                guest_state.update(cx, |state, cx| {
                    state.store.upsert_messages(&[record]).unwrap();
                    cx.emit(crate::app_state::AppEvent::Messages(chat.clone()));
                })
            });
            cx.run_until_parked();
        };
        arrive("guest-on", cx);
        assert_eq!(toasts(cx), before + 2, "its sync's message too");

        cx.update(|cx| {
            crate::loaded_accounts::set_org_active(slot(SECOND), org.clone(), false, cx)
        });
        cx.run_until_parked();
        assert_eq!(toasts(cx), before, "its toasts on screen go");
        let off = message("off");
        cx.update(|cx| {
            second.update(cx, |_, cx| {
                cx.emit(crate::app_state::AppEvent::OrgMessage(off))
            })
        });
        cx.run_until_parked();
        arrive("guest-off", cx);
        assert_eq!(toasts(cx), before, "no toast from an org turned off");
        cx.update(|cx| {
            assert!(!org_turned_on(&guest_state, None, cx));
            assert!(org_turned_on(&second, None, cx), "the home org");
        });
    }

    #[gpui_kit::test]
    fn notification_settings_follow_the_shown_account_and_a_toast_its_own(cx: &mut TestAppContext) {
        let (_accounts, first, second) = two_accounts(cx);
        main_window(&first, cx);
        let center = center(cx);
        cx.update(|cx| {
            let store = second.read(cx).store.clone();
            let mut saved = settings::load(&store);
            saved.corner = Corner::TopLeft;
            saved.mute_in_calls = true;
            settings::save(&store, &saved);
        });
        let shown = |cx: &mut TestAppContext| {
            center.read_with(cx, |center, _| {
                (center.settings().corner, center.settings().mute_in_calls)
            })
        };
        assert_eq!(shown(cx), (Corner::BottomRight, false));

        // A toast of the hidden account follows that account's rules, the window's stay.
        let (own, hidden) = cx.update(|cx| {
            center.read_with(cx, |center, cx| {
                (
                    center.settings_for(&first, cx).mute_in_calls,
                    center.settings_for(&second, cx).mute_in_calls,
                )
            })
        });
        assert!(!own && hidden);

        cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Corner::TopLeft, true));

        cx.update(|cx| crate::loaded_accounts::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Corner::BottomRight, false));
    }
}

mod rail {
    use app_base::ui_locale::apply_locale;
    use gpui_kit::TestAppContext;

    use crate::loaded_accounts::accounts_with_orgs;
    use crate::loaded_accounts::tests::{FIRST, SECOND, demo_accounts, guest, slot, two_accounts};
    use crate::views::rail::{
        AccountTarget, account_icons, account_rail_on, enable_account_rail, separates,
    };

    #[gpui_kit::test]
    fn the_demo_accounts_give_three_three_one_and_two_icons_with_lines_between(
        cx: &mut TestAppContext,
    ) {
        let (_accounts, _homes) = demo_accounts("rail-demo", cx);
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let per_account: Vec<_> = (0..4)
            .map(|index| icons.iter().filter(|icon| icon.index == index).count())
            .collect();
        assert_eq!(per_account, [3, 3, 1, 2]);
        assert!(matches!(icons[6].target, AccountTarget::Account(_)));
        assert_eq!(
            icons[6].label,
            "Woodgrove Bank \u{2014} rowan.reyes@woodgrove.example"
        );
        assert_eq!(
            icons[8].label,
            "Tailspin Toys (Guest) \u{2014} kai.morgan@adatum.example"
        );
        let all: Vec<usize> = (0..icons.len()).collect();
        let separators = all
            .windows(2)
            .filter(|pair| separates(&icons, pair[0], pair[1]))
            .count();
        assert_eq!(separators, 3);
        assert!(icons[8].badge > 0, "the guest org's new chat");
    }

    #[gpui_kit::test]
    fn the_setting_turns_the_group_on_live_and_orgs_turned_off_leave_it(cx: &mut TestAppContext) {
        let (_accounts, _homes) = demo_accounts("rail-setting", cx);
        cx.update(|cx| assert!(!account_rail_on(cx), "off by default"));
        cx.update(|cx| crate::loaded_accounts::set_account_rail(true, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(account_rail_on(cx)));

        let (slot, guest) = cx.update(|cx| {
            let last = accounts_with_orgs(cx).pop().expect("the demo accounts");
            let guest = last
                .orgs
                .iter()
                .find(|row| row.org.guest)
                .map(|row| row.org.clone())
                .expect("a guest org");
            (last.row.slot, guest)
        });
        cx.update(|cx| crate::loaded_accounts::set_org_active(slot, guest, false, cx));
        cx.run_until_parked();
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let per_account: Vec<_> = (0..4)
            .map(|index| icons.iter().filter(|icon| icon.index == index).count())
            .collect();
        assert_eq!(per_account, [3, 3, 1, 1], "its home org alone again");
        assert!(matches!(icons[7].target, AccountTarget::Account(_)));

        cx.update(|cx| crate::loaded_accounts::set_account_rail(false, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(!account_rail_on(cx)));
        cx.update(enable_account_rail);
        cx.update(|cx| assert!(account_rail_on(cx), "the start flag wins"));
    }

    #[gpui_kit::test]
    fn a_click_switches_in_place_even_while_the_accounts_update(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let second_guest = guest(&second, cx);
        // The first account with its home org alone: one icon for the account.
        cx.update(|cx| {
            first.update(cx, |state, _| {
                let home = state.orgs.list[0].clone();
                state.orgs.replace_list(vec![home]);
            })
        });
        let icons = cx.update(|cx| {
            let _guard = crate::i18n::locale_test_lock();
            apply_locale("en");
            account_icons(true, &accounts_with_orgs(cx))
        });
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let state = accounts.read(cx).shown(cx).expect("an account is shown");
                let index = crate::loaded_accounts::rows(cx)
                    .iter()
                    .position(|row| row.shown);
                (index, state.read(cx).org().cloned())
            })
        };
        let org_click = icons
            .iter()
            .map(|icon| icon.target.clone())
            .find(|target| *target == AccountTarget::Org(slot(SECOND), second_guest.clone()))
            .expect("the other account's guest org has an icon");
        // A click landing while the loaded accounts are being updated.
        cx.update(|cx| accounts.update(cx, |_, cx| org_click.switch(cx)));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(1), Some(second_guest)));

        let account_click = icons[0].target.clone();
        assert_eq!(account_click, AccountTarget::Account(slot(FIRST)));
        // And while a state they hold is being updated.
        cx.update(|cx| first.update(cx, |_, cx| account_click.switch(cx)));
        cx.run_until_parked();
        let home = cx.update(|cx| first.read(cx).org().cloned());
        assert_eq!(shown(cx), (Some(0), home));
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }
}

mod account_menu {
    use gpui_kit::TestAppContext;

    use crate::loaded_accounts::tests::{FIRST, slot, two_accounts};
    use crate::views::status_menu::{active_orgs, org_needs_sign_in};

    #[gpui_kit::test]
    fn the_menu_lists_only_the_orgs_that_are_on(cx: &mut TestAppContext) {
        let (_accounts, first, _second) = two_accounts(cx);
        let guests: Vec<_> = cx.update(|cx| {
            first
                .read(cx)
                .orgs
                .list
                .iter()
                .filter(|org| org.guest)
                .cloned()
                .collect()
        });
        assert!(guests.len() >= 2, "the demo account has two guest orgs");
        let listed = |cx: &mut TestAppContext| cx.update(|cx| active_orgs(&first, cx));
        assert_eq!(listed(cx).len(), guests.len() + 1);

        cx.update(|cx| {
            crate::loaded_accounts::set_org_active(slot(FIRST), guests[0].clone(), false, cx)
        });
        cx.run_until_parked();
        let orgs = listed(cx);
        assert!(!orgs.contains(&guests[0]));
        assert_eq!(orgs.len(), guests.len());

        for org in &guests {
            cx.update(|cx| {
                crate::loaded_accounts::set_org_active(slot(FIRST), org.clone(), false, cx)
            });
        }
        cx.run_until_parked();
        assert!(listed(cx).is_empty(), "the home org alone needs no list");
    }

    #[gpui_kit::test]
    fn an_org_turned_off_puts_no_sign_in_sign_on_the_picture(cx: &mut TestAppContext) {
        let (_accounts, first, _second) = two_accounts(cx);
        let guest = crate::loaded_accounts::tests::guest(&first, cx);
        cx.update(|cx| {
            first.update(cx, |state, _| {
                state.org_sign_in = [guest.id.clone()].into();
            })
        });
        cx.update(|cx| assert!(org_needs_sign_in(&first, cx)));
        cx.update(|cx| {
            crate::loaded_accounts::set_org_active(slot(FIRST), guest.clone(), false, cx)
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(!org_needs_sign_in(&first, cx)));
    }
}

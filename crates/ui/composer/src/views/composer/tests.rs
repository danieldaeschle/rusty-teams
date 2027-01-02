use super::{
    ComposerEvent, EnterKeyBehavior, UpArrowBehavior, active_mention, enter_behavior,
    enter_starts_line, submitted_text, up_arrow_event,
};

#[test]
fn new_line_mode_keeps_plain_enter_and_sends_on_ctrl_enter() {
    assert!(enter_starts_line(EnterKeyBehavior::NewLine, false, false));
    assert!(!enter_starts_line(EnterKeyBehavior::NewLine, false, true));
    assert!(!enter_starts_line(EnterKeyBehavior::NewLine, true, false));
    assert!(!enter_starts_line(EnterKeyBehavior::Send, false, false));
}

#[test]
fn expanded_compose_box_starts_a_line_on_enter_like_teams() {
    assert_eq!(
        enter_behavior(EnterKeyBehavior::Send, true),
        EnterKeyBehavior::NewLine
    );
    assert_eq!(
        enter_behavior(EnterKeyBehavior::Send, false),
        EnterKeyBehavior::Send
    );
    assert_eq!(
        enter_behavior(EnterKeyBehavior::NewLine, false),
        EnterKeyBehavior::NewLine
    );
}

#[test]
fn up_arrow_follows_the_account_setting() {
    assert!(matches!(
        up_arrow_event(UpArrowBehavior::EditLastMessage),
        Some(ComposerEvent::EditLast)
    ));
    assert!(matches!(
        up_arrow_event(UpArrowBehavior::NavigateToMessages),
        Some(ComposerEvent::FocusMessages)
    ));
    assert!(up_arrow_event(UpArrowBehavior::StayInCompose).is_none());
}
use gpui_kit::component::input::InputEvent;

fn press(shift: bool) -> InputEvent {
    InputEvent::PressEnter {
        secondary: false,
        shift,
    }
}

#[test]
fn enter_sends_trimmed_text() {
    assert_eq!(
        submitted_text(&press(false), "  hello \n"),
        Some("hello".into())
    );
}

#[test]
fn shift_enter_never_sends() {
    assert_eq!(submitted_text(&press(true), "hello"), None);
}

#[test]
fn blank_text_never_sends() {
    assert_eq!(submitted_text(&press(false), " \n "), None);
}

#[test]
fn other_events_never_send() {
    assert_eq!(submitted_text(&InputEvent::Change, "hello"), None);
}

#[test]
fn at_sign_opens_a_mention_query() {
    assert_eq!(active_mention("hi @Ma", 6, &[]), Some((3..6, "Ma".into())));
    assert_eq!(active_mention("@", 1, &[]), Some((0..1, String::new())));
}

#[test]
fn a_full_width_at_sign_opens_a_mention_query() {
    for (text, expected) in [
        ("＠", Some((0, ""))),
        ("＠田中", Some((0, "田中"))),
        ("hi ＠Ma", Some((3, "Ma"))),
        ("よろしく　＠田中", Some((15, "田中"))),
        ("@Mara ＠田中", Some((6, "田中"))),
        ("a＠b", None),
        ("＠田中 ", None),
    ] {
        assert_eq!(
            active_mention(text, text.len(), &[]),
            expected.map(|(start, query)| (start..text.len(), query.to_owned())),
            "{text}"
        );
    }
}

#[test]
fn at_sign_right_after_an_image_opens_a_mention_query() {
    let text = format!("{}@Ma", teams_core::OBJECT_MARK);
    let image = 0..teams_core::OBJECT_MARK.len_utf8();
    assert_eq!(
        active_mention(&text, text.len(), std::slice::from_ref(&image)),
        Some((image.end..text.len(), "Ma".into()))
    );
}

#[test]
fn names_with_a_space_keep_the_query_open() {
    assert_eq!(
        active_mention("@Mara Lin", 9, &[]),
        Some((0..9, "Mara Lin".into()))
    );
}

#[test]
fn mail_addresses_and_closed_queries_do_not_open() {
    assert_eq!(active_mention("a@b", 3, &[]), None);
    assert_eq!(active_mention("@Mara ", 6, &[]), None);
    assert_eq!(active_mention("@ x", 3, &[]), None);
    assert_eq!(active_mention("@Ma\nrest", 8, &[]), None);
}

#[test]
fn text_inside_a_token_does_not_reopen() {
    let token = 0..15;
    assert_eq!(
        active_mention("@Mara Lindqvist", 15, std::slice::from_ref(&token)),
        None
    );
    assert_eq!(
        active_mention("@Mara Lindqvist @Pr", 19, std::slice::from_ref(&token)),
        Some((16..19, "Pr".into()))
    );
}

#[test]
fn extras_carry_image_bytes_with_their_mime_type_and_the_file_references() {
    use std::sync::Arc;

    use gpui_kit::{Image, ImageFormat};
    use teams_core::FileKind;

    use super::super::attachment_tray::InlineImage;
    use crate::outgoing::{Outgoing, OutgoingFile, OutgoingImage};

    let outgoing = Outgoing {
        banner: None,
        draft: teams_core::Draft::default(),
        subject: None,
        mentions: Vec::new(),
        link_preview: None,
        replies: Vec::new(),
        edit: None,
        images: vec![OutgoingImage::Inline(InlineImage {
            name: "pasted-image.png".into(),
            image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])),
            dimensions: Some((1, 1)),
            alt: None,
        })],
        files: vec![OutgoingFile {
            name: "plan.pdf".into(),
            size: 9,
            kind: FileKind::Pdf,
            uploaded: None,
            access: None,
            reference: teams_core::FileReference {
                attachment_id: "guid".into(),
                content_url: "https://files.example/plan.pdf".into(),
                name: "plan.pdf".into(),
            },
        }],
        importance: Default::default(),
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    };
    let extras = outgoing.extras();
    assert_eq!(extras.images[0].content_type, "image/png");
    assert_eq!(extras.images[0].bytes.as_slice(), [1, 2, 3]);
    assert_eq!(extras.files[0].attachment_id, "guid");
    assert!(outgoing.has_attachments());
}

fn placed_image(width: u32) -> crate::outgoing::OutgoingImage {
    use std::sync::Arc;

    use gpui_kit::{Image, ImageFormat};

    crate::outgoing::OutgoingImage::Inline(super::super::attachment_tray::InlineImage {
        name: "pasted-image.png".into(),
        image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![width as u8])),
        dimensions: Some((width, width)),
        alt: None,
    })
}

fn remote_gif(title: &str) -> crate::outgoing::OutgoingImage {
    crate::outgoing::OutgoingImage::Remote(super::RemoteImage {
        kind: crate::remote_image::RemoteKind::Gif,
        url: "https://media0.giphy.com/media/a/giphy.gif".into(),
        title: title.into(),
        width: 200,
        height: 100,
    })
}

fn outgoing_with(
    text: &str,
    images: Vec<crate::outgoing::OutgoingImage>,
) -> crate::outgoing::Outgoing {
    crate::outgoing::Outgoing {
        banner: None,
        draft: teams_core::Draft::plain(text),
        subject: None,
        mentions: Vec::new(),
        link_preview: None,
        replies: Vec::new(),
        edit: None,
        images,
        files: Vec::new(),
        importance: Default::default(),
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    }
}

#[test]
fn an_image_is_placed_in_the_html_where_its_mark_sits() {
    let outgoing = outgoing_with("a \u{FFFC} b", vec![placed_image(2)]);
    assert_eq!(
        outgoing.html(),
        "<p>a <img src=\"../hostedContents/1/$value\"> b</p>"
    );
    assert_eq!(outgoing.text(), "a b");
}

#[test]
fn images_keep_the_order_of_their_marks() {
    let outgoing = outgoing_with("\u{FFFC}x\u{FFFC}", vec![placed_image(2), placed_image(4)]);
    assert_eq!(
        outgoing.html(),
        "<p><img src=\"../hostedContents/1/$value\">x<img src=\"../hostedContents/2/$value\"></p>"
    );
}

#[test]
fn gifs_sit_in_place_and_only_uploaded_images_are_numbered() {
    let outgoing = outgoing_with(
        "\u{FFFC}a\u{FFFC}b\u{FFFC}",
        vec![placed_image(2), remote_gif("Wave"), placed_image(4)],
    );
    assert_eq!(
        outgoing.html(),
        "<p><img src=\"../hostedContents/1/$value\">a<img src=\"https://media0.giphy.com/media/a/giphy.gif\" width=\"200\" height=\"100\" alt=\"Wave\" itemtype=\"http://schema.skype.com/Giphy\">b<img src=\"../hostedContents/2/$value\"></p>"
    );
    assert_eq!(outgoing.extras().images.len(), 2);
}

#[test]
fn a_gif_title_is_escaped_in_the_html() {
    let outgoing = outgoing_with("\u{FFFC}", vec![remote_gif("a \"b\" <c>")]);
    assert!(
        outgoing
            .html()
            .contains("alt=\"a &quot;b&quot; &lt;c&gt;\"")
    );
}

#[test]
fn a_sticker_carries_the_sticker_itemtype() {
    let sticker = super::RemoteImage::sticker(crate::stickers::popular()[0]);
    let outgoing = outgoing_with(
        "\u{FFFC}",
        vec![crate::outgoing::OutgoingImage::Remote(sticker)],
    );
    assert!(
        outgoing
            .html()
            .contains("itemtype=\"http://schema.skype.com/Sticker\"")
    );
    assert!(outgoing.html().contains("width=\"250\" height=\"250\""));
}

#[test]
fn a_mark_without_an_image_leaves_no_trace() {
    assert_eq!(outgoing_with("a\u{FFFC}b", Vec::new()).html(), "<p>ab</p>");
}

#[test]
fn enter_sends_attachments_even_without_text() {
    assert!(super::is_plain_enter(&press(false)));
    assert!(!super::is_plain_enter(&press(true)));
    assert!(!super::is_plain_enter(&InputEvent::Change));
}

mod keys {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;

    use super::super::Composer;
    use crate::app_state::{AppState, Mode};

    const REDO: &str = if cfg!(target_os = "macos") {
        "cmd-shift-z"
    } else {
        "ctrl-y"
    };

    #[gpui_kit::test]
    fn select_all_selects_the_whole_draft(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let (handle, composer) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Composer::new(app, window, cx))
            })
            .unwrap()
        });
        let value = cx
            .update_window(handle, |_, window, cx| {
                composer.update(cx, |composer, cx| composer.focus(window, cx));
                window.render_frame(cx);
                window.input("first line", cx);
                window.press("shift-enter", cx);
                window.input("second line", cx);
                window.press("secondary-a", cx);
                window.input("X", cx);
                composer.read(cx).input.read(cx).value()
            })
            .unwrap();
        assert_eq!(value, "X");
    }

    struct Typist<'a> {
        cx: &'a mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        composer: gpui_kit::Entity<Composer>,
    }

    impl Typist<'_> {
        fn act(&mut self, action: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App)) {
            self.cx
                .update_window(self.handle, |_, window, cx| action(window, cx))
                .unwrap();
            self.cx.run_until_parked();
        }

        fn type_text(&mut self, text: &str) {
            for character in text.chars() {
                self.act(|window, cx| window.input(&character.to_string(), cx));
            }
        }

        fn press(&mut self, keys: &str) {
            for key in keys.split(' ') {
                self.act(|window, cx| window.press(key, cx));
            }
        }

        fn value(&mut self) -> String {
            let composer = self.composer.clone();
            self.cx
                .update(|cx| composer.read(cx).input.read(cx).value().to_string())
        }

        fn draft(&mut self) -> teams_core::Draft {
            let composer = self.composer.clone();
            self.cx.update(|cx| composer.read(cx).draft.clone())
        }

        fn outgoing(&mut self) -> crate::outgoing::Outgoing {
            let composer = self.composer.clone();
            self.cx
                .update(|cx| composer.read(cx).outgoing(cx))
                .expect("text to send")
        }
    }

    fn typist(cx: &mut TestAppContext) -> Typist<'_> {
        let (handle, composer) = demo_composer(cx);
        cx.update(super::super::bind_keys);
        let mut typist = Typist {
            cx,
            handle,
            composer: composer.clone(),
        };
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.focus(window, cx));
            window.render_frame(cx);
        });
        typist
    }

    #[gpui_kit::test]
    fn a_voice_message_that_was_not_sent_waits_in_its_own_chat(cx: &mut TestAppContext) {
        use crate::views::composer::voice::Voice;
        let clip = std::sync::Arc::new(state::voice_messages::VoiceClip {
            bytes: vec![1],
            seconds: 3,
        });
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("a", window, cx);
                composer.voice = Some(Voice::Kept(clip.clone()));
                composer.leave_conversation("b", None, cx);
                composer.set_conversation("b", window, cx);
                assert!(composer.voice.is_none());
                composer.leave_conversation("a", None, cx);
                composer.set_conversation("a", window, cx);
                assert!(matches!(composer.voice, Some(Voice::Kept(_))));
                composer.rekey_conversation("a", "new", false, cx);
                composer.set_conversation("b", window, cx);
                composer.rekey_conversation("new", "a", false, cx);
                composer.set_conversation("a", window, cx);
                assert!(matches!(composer.voice, Some(Voice::Kept(_))));
                composer.rekey_conversation("a", "new", true, cx);
                assert_eq!(composer.conversation_id.as_deref(), Some("new"));
                composer.rekey_conversation("new", "a", true, cx);
                composer.voice = Some(Voice::Sending);
                let turn = composer.voice_turn;
                composer.set_conversation("b", window, cx);
                assert!(composer.voice.is_none());
                composer.voice_answered("a", turn, Some(clip.clone()));
                assert!(composer.voice.is_none());
                for _ in 0..2 {
                    composer.set_conversation("a", window, cx);
                    assert!(matches!(composer.voice, Some(Voice::Kept(_))));
                    composer.set_conversation("b", window, cx);
                    assert!(composer.voice.is_none());
                }
                assert!(!composer.has_voice_clip(cx), "its chat is gone");
                composer.app.update(cx, |state, _| {
                    state.sidebar.chats = vec![store::ChatRecord {
                        id: "a".into(),
                        ..Default::default()
                    }]
                });
                assert!(composer.has_voice_clip(cx));
            });
        });
    }

    #[gpui_kit::test]
    fn a_new_chat_id_does_not_leave_a_voice_message_on_sending(cx: &mut TestAppContext) {
        use crate::views::composer::voice::Voice;
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("old", window, cx);
                composer.voice = Some(Voice::Sending);
                composer.rekey_conversation("old", "new", false, cx);
                composer.voice_answered("old", composer.voice_turn, None);
                assert!(composer.voice.is_none());
            });
        });
    }

    #[gpui_kit::test]
    fn write_with_is_in_the_composer_only_when_somebody_can_answer(cx: &mut TestAppContext) {
        use crate::agents::fixtures::write_with_test_agent;
        use crate::app_state::TestAccount;

        let (handle, composer) = demo_composer(cx);
        cx.update(|cx| crate::agents::install(composer.read(cx).app.clone(), cx));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let mut offered = |own_agent: bool, change: &dyn Fn(&mut AppState)| {
            visual.update(|window, cx| {
                write_with_test_agent(own_agent, cx);
                composer.update(cx, |composer, cx| {
                    composer.app.update(cx, |state, _| {
                        state.mode.demo = false;
                        state.engine = Some(crate::app_state::test_engine(state.store.clone()));
                        state.sidebar.chats = vec![store::ChatRecord {
                            id: "chat".into(),
                            ..Default::default()
                        }];
                        change(state);
                    });
                    composer.set_conversation("chat", window, cx);
                    composer.rewrite_available(cx)
                })
            })
        };
        for account in [TestAccount::Work, TestAccount::Guest, TestAccount::Personal] {
            for licence in [None, Some(true), Some(false)] {
                for refused in [false, true] {
                    let at = format!("{account:?}, licence {licence:?}, refused {refused}");
                    let set = |state: &mut AppState| {
                        state.set_test_account(account);
                        // A personal account never gets an engine.
                        if account == TestAccount::Personal {
                            state.engine = None;
                        }
                        state.copilot_licence = licence;
                        state.copilot_refused = refused;
                    };
                    let copilot = account == TestAccount::Work && licence.unwrap_or(!refused);
                    assert_eq!(offered(false, &set), copilot, "{at}");
                    assert!(offered(true, &set), "own agent, {at}");
                    let demo = |state: &mut AppState| {
                        set(state);
                        state.mode.demo = true;
                    };
                    assert!(offered(false, &demo), "demo, {at}");
                }
            }
        }
    }

    #[gpui_kit::test]
    fn chat_focus_skips_channel_mention_prefetch(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.app.update(cx, |state, _| {
                    state.selection = Some(crate::app_state::Selection::Chat("chat".into()))
                });
                composer.set_conversation("chat", window, cx);
                composer.focus(window, cx);
                composer
                    .input
                    .update(cx, |_, cx| cx.emit(super::super::InputEvent::Focus));
            });
            window.render_frame(cx);
        });
        visual.run_until_parked();
        assert!(composer.read_with(&visual, |composer, _| composer.prefetched_channel.is_none()));
    }

    #[gpui_kit::test]
    fn clicking_the_channel_editor_focuses_it_for_mentions(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.app.update(cx, |state, _| {
                    state.selection = Some(crate::app_state::Selection::Channel(
                        "demo-channel-1-1".into(),
                    ))
                });
                composer.set_conversation("demo-channel-1-1", window, cx);
                assert!(!composer.has_focus(window, cx));
            });
            window.render_frame(cx);
        });
        let input = visual
            .debug_bounds(super::super::COMPOSER_INPUT_TAG)
            .unwrap();
        visual.simulate_click(input.center(), Default::default());
        // GPUI's test window reports is_active() == false, so send the
        // input event emitted by a focused textarea in an active window.
        visual.update(|_, cx| {
            composer
                .read(cx)
                .input
                .clone()
                .update(cx, |_, cx| cx.emit(super::super::InputEvent::Focus));
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(composer.read(cx).has_focus(window, cx));
            assert_eq!(
                composer.read(cx).prefetched_channel.as_deref(),
                Some("demo-channel-1-1")
            );
            window.input("@", cx);
        });
        visual.run_until_parked();
        assert!(composer.read_with(&visual, |composer, _| composer.popup.is_some()));
    }

    fn png_bytes(side: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(side, side)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn paste_image(typist: &mut Typist<'_>, side: u32) {
        typist.cx.write_to_clipboard(gpui_kit::ClipboardItem {
            entries: vec![gpui_kit::ClipboardEntry::Image(
                gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png_bytes(side)),
            )],
        });
        typist.press("secondary-v");
    }

    fn image_ids(composer: &Composer) -> usize {
        composer
            .tray
            .items()
            .iter()
            .filter(|item| composer.tray.image(item.id).is_some())
            .count()
    }

    fn image_tokens(typist: &mut Typist<'_>) -> Vec<(std::ops::Range<usize>, bool)> {
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            composer
                .read(cx)
                .input
                .read(cx)
                .tokens()
                .iter()
                .map(|span| (span.range(), span.token().is_block()))
                .collect()
        })
    }

    #[gpui_kit::test]
    fn a_pasted_image_with_its_source_url_stays_an_image(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.cx.write_to_clipboard(gpui_kit::ClipboardItem {
            entries: vec![
                gpui_kit::ClipboardEntry::from("https://example.test/image.png".to_owned()),
                gpui_kit::ClipboardEntry::Image(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Png,
                    png_bytes(2),
                )),
            ],
        });
        typist.press("secondary-v");
        assert_eq!(typist.value(), "\u{FFFC}");
        assert_eq!(typist.outgoing().images.len(), 1);
    }

    #[gpui_kit::test]
    fn an_address_pasted_over_a_selected_image_replaces_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        paste_image(&mut typist, 2);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "https://example.com/a".to_owned(),
            ));
        typist.press("secondary-a secondary-v");
        assert_eq!(typist.value(), "https://example.com/a");
    }

    #[gpui_kit::test]
    fn a_pasted_table_with_a_source_url_and_bitmap_keeps_its_cells(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() =
                Some("<table><tr><td>https://example.test/image.png</td></tr></table>".to_owned());
        });
        typist.cx.write_to_clipboard(gpui_kit::ClipboardItem {
            entries: vec![
                gpui_kit::ClipboardEntry::from("https://example.test/image.png".to_owned()),
                gpui_kit::ClipboardEntry::Image(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Png,
                    png_bytes(2),
                )),
            ],
        });
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());

        let outgoing = typist.outgoing();
        assert!(outgoing.html().contains("<table"));
        assert!(outgoing.html().contains("https://example.test/image.png"));
        assert!(outgoing.images.is_empty());
    }

    /// Excel offers the cells as text, as HTML that Windows cuts out of its table, and as a picture.
    #[gpui_kit::test]
    fn cells_copied_from_excel_on_windows_are_sent_as_a_table(cx: &mut TestAppContext) {
        for with_picture in [false, true] {
            let mut typist = typist(cx);
            crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
                *html.borrow_mut() = Some(
                    "\r\n <col width=64 span=2>\r\n <tr height=20>\r\n  <td>Item</td>\r\n  \
                     <td>Status</td>\r\n </tr>\r\n <tr><td>Desk</td><td>Pending</td></tr>\r\n"
                        .to_owned(),
                );
            });
            let text = "Item\tStatus\r\nDesk\tPending\r\n".to_owned();
            let mut entries = vec![gpui_kit::ClipboardEntry::from(text)];
            if with_picture {
                entries.push(gpui_kit::ClipboardEntry::Image(
                    gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png_bytes(2)),
                ));
            }
            typist
                .cx
                .write_to_clipboard(gpui_kit::ClipboardItem { entries });
            typist.press("secondary-v");
            crate::views::composer::upload::TEST_CLIPBOARD_HTML
                .with(|html| html.borrow_mut().take());

            let outgoing = typist.outgoing();
            assert!(
                outgoing.html().contains(
                    "<tr><td>Item</td><td>Status</td></tr><tr><td>Desk</td><td>Pending</td></tr>"
                ),
                "{}",
                outgoing.html()
            );
            assert!(outgoing.images.is_empty());
        }
    }

    #[gpui_kit::test]
    fn a_pasted_image_sits_at_the_cursor_and_is_sent_there(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ab");
        typist.press("left");
        paste_image(&mut typist, 2);
        assert_eq!(typist.value(), "a\u{FFFC}b");
        assert_eq!(image_tokens(&mut typist), vec![(1..4, true)]);
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.images.len(), 1);
        assert_eq!(
            outgoing.html(),
            "<p>a<img src=\"../hostedContents/1/$value\">b</p>"
        );
        let composer = typist.composer.clone();
        assert!(!typist.cx.update(|cx| composer.read(cx).tray.has_chips()));
    }

    #[gpui_kit::test]
    fn a_shortened_mention_keeps_its_position_after_a_draft_round_trip(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "@Aditya and @Aditya Kumar",
            &[("u1", "Aditya Kumar")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("end");
        typist.press("backspace");
        let mut stored = typist.outgoing();
        let json = serde_json::to_string(&stored.mentions).unwrap();
        stored.mentions = serde_json::from_str(&json).unwrap();
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&stored, window, cx))
        });
        typist.press("end");
        typist.type_text(" (@Aditya)");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            "<p>@Aditya and <at id=\"0\">Aditya</at> (@Aditya)</p>"
        );
        assert_eq!(mentions[0].target, stored.mentions[0].target);
    }

    #[gpui_kit::test]
    fn the_reach_of_a_mention_comes_back_with_its_draft(cx: &mut TestAppContext) {
        const CHANNEL: &str = "demo-channel-1-1";
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let entry =
            app_widgets::views::proposal_parts::sample_entry("@General", &[("u1", "General")], &[]);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation(CHANNEL, window, cx)
            })
        });
        load(&mut typist, &entry);
        let mut draft = typist.outgoing();
        draft.mentions[0].target = teams_core::MentionTarget::Channel {
            channel_id: CHANNEL.into(),
        };
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.restore(&draft, window, cx);
                composer.schedule_draft_save(cx);
                composer.set_conversation("demo-chat", window, cx);
                composer.audience = None;
                composer.audience_asked = Some(CHANNEL.into());
                composer.audience_arrived(CHANNEL.into(), 5, cx);
                assert_eq!(composer.audience, None);
                assert_eq!(composer.audience_asked, None);
                composer.set_conversation(CHANNEL, window, cx);
                assert!(composer.mentions_team_or_channel(cx));
                assert!(composer.audience.is_some());
            })
        });
    }

    #[gpui_kit::test]
    fn a_general_channel_tells_how_many_people_read_it_when_its_team_asks_for_that(
        cx: &mut TestAppContext,
    ) {
        const GENERAL: &str = "demo-channel-2-1";
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.app.update(cx, |state, _| {
                    state.warning_channels = [(GENERAL.to_owned(), 11)].into();
                });
                composer.set_conversation("demo-channel-2-2", window, cx);
                assert_eq!(composer.announced_audience(cx), None);
                composer.set_conversation(GENERAL, window, cx);
                assert_eq!(composer.announced_audience(cx), Some(11));
                composer.set_conversation_thread(GENERAL, Some("1"), window, cx);
                assert_eq!(composer.announced_audience(cx), Some(11), "in a reply");
            })
        });
    }

    #[gpui_kit::test]
    fn a_rewritten_text_keeps_the_mentions_it_still_names(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let draft = app_widgets::views::proposal_parts::sample_entry(
            "@Ann ask @Ann Lee and @Bo",
            &[("u1", "Ann"), ("u2", "Ann Lee"), ("u3", "Bo")],
            &[],
        );
        let cases = [
            (
                "@Bo, **please** ask @Ann Lee. Thanks, @Ann!",
                "<p>@Bo, <b>please</b> ask @Ann Lee. Thanks, @Ann!</p>",
                vec![("u3", "Bo"), ("u2", "Ann Lee"), ("u1", "Ann")],
            ),
            (
                "@Ann, please ask Ann Lee.",
                "<p>@Ann, please ask Ann Lee.</p>",
                vec![("u1", "Ann")],
            ),
            (
                "@Ann Lee, please check. Thanks, @Ann Lee and @Ann",
                "<p>@Ann Lee, please check. Thanks, @Ann Lee and @Ann</p>",
                vec![("u2", "Ann Lee"), ("u2", "Ann Lee"), ("u1", "Ann")],
            ),
            ("Please ask.", "<p>Please ask.</p>", vec![]),
        ];
        for (answer, html, named) in cases {
            load(&mut typist, &draft);
            let composer = typist.composer.clone();
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.ask_about_the_draft(cx);
                    composer.answer_arrives(answer, window, cx)
                })
            });
            let outgoing = typist.outgoing();
            assert_eq!(outgoing.html(), html);
            let (_, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
            let targets: Vec<_> = mentions.into_iter().map(|mention| mention.target).collect();
            let expected: Vec<_> = named
                .into_iter()
                .map(|(id, name)| teams_core::MentionInput::user(id, name).target)
                .collect();
            assert_eq!(targets, expected, "{answer}");
        }

        // Changed while the answer was on its way: what was typed stays, as in Teams.
        load(&mut typist, &draft);
        let composer = typist.composer.clone();
        typist
            .act(|window, cx| composer.update(cx, |composer, cx| composer.ask_about_the_draft(cx)));
        typist.type_text(" More");
        let typed = typist.value();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.answer_arrives("@Bo, please check.", window, cx)
            })
        });
        assert_eq!(typist.value(), typed);
    }

    #[gpui_kit::test]
    fn the_answer_takes_the_place_of_the_draft_and_can_be_undone(cx: &mut TestAppContext) {
        use super::super::rewrite::{
            REWRITE_BUTTON_TAG, REWRITE_PANEL_TAG, REWRITE_REDO_TAG, REWRITE_UNDO_TAG,
        };

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.conversation_id = Some("chat".to_owned());
            composer.app.update(cx, |app, _| {
                app.sidebar.chats = vec![store::ChatRecord {
                    id: "chat".into(),
                    ..Default::default()
                }];
            });
            let draft = teams_core::Draft::from_markdown("the first text");
            composer.load_draft(draft, "the first text".into(), window, cx);
            composer.open_rewrite(window, cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(REWRITE_PANEL_TAG).is_some());
        assert!(
            visual.debug_bounds(REWRITE_BUTTON_TAG).is_none(),
            "the row hides the other buttons"
        );
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.ask_about_the_draft(cx);
            composer.answer_arrives("The better text.", window, cx);
        });
        visual.run_until_parked();
        let text = |visual: &mut gpui_kit::VisualTestContext| {
            composer.read_with(visual, |composer, cx| {
                composer.input.read(cx).value().to_string()
            })
        };
        assert_eq!(text(&mut visual), "The better text.");
        for (tag, expected) in [
            (REWRITE_UNDO_TAG, "the first text"),
            (REWRITE_REDO_TAG, "The better text."),
        ] {
            let button = visual.debug_bounds(tag).expect(tag);
            visual.simulate_click(button.center(), Default::default());
            visual.run_until_parked();
            assert_eq!(text(&mut visual), expected);
        }
        let subject = composer.update_in(&mut visual, |_, window, cx| {
            cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx))
        });
        for post in [Some(subject), None] {
            composer.update(&mut visual, |composer, cx| {
                composer.set_post_layout(post, cx)
            });
            visual.run_until_parked();
            assert!(visual.debug_bounds(REWRITE_PANEL_TAG).is_some());
        }
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.submit_current(window, cx)
        });
        visual.run_until_parked();
        assert_eq!(text(&mut visual), "");
        assert!(
            visual.debug_bounds(REWRITE_PANEL_TAG).is_none(),
            "a sent text does not come back with undo"
        );
        composer.update_in(&mut visual, |composer, window, cx| {
            use gpui_kit::Focusable as _;
            assert!(composer.input.focus_handle(cx).is_focused(window));
        });
    }

    #[gpui_kit::test]
    fn an_agent_action_needs_no_draft_and_its_answer_can_be_undone(cx: &mut TestAppContext) {
        use super::super::agent_actions::AGENT_ACTIONS_BUTTON_TAG;
        use super::super::rewrite::{REWRITE_PANEL_TAG, REWRITE_UNDO_TAG};

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update_in(&mut visual, |composer, _, cx| {
            let app = composer.app.clone();
            crate::agents::install(app.clone(), cx);
            composer.conversation_id = Some("chat".to_owned());
            app.update(cx, |app, _| {
                app.sidebar.chats = vec![store::ChatRecord {
                    id: "chat".into(),
                    ..Default::default()
                }];
            });
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(AGENT_ACTIONS_BUTTON_TAG).is_some());
        let action = visual.update(|_, cx| {
            let runs = crate::agents::runs_handle(cx).unwrap();
            runs.read(cx).settings().actions[0].id.clone()
        });
        let ask = |visual: &mut gpui_kit::VisualTestContext| {
            composer.update_in(visual, |composer, window, cx| {
                composer.request_agent_action(&action, window, cx)
            });
            visual.run_until_parked();
        };
        let value = |visual: &mut gpui_kit::VisualTestContext| {
            composer.read_with(visual, |composer, cx| {
                composer.input.read(cx).value().to_string()
            })
        };
        ask(&mut visual);
        assert!(visual.debug_bounds(REWRITE_PANEL_TAG).is_some());
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(2));
        visual.run_until_parked();
        assert_eq!(
            value(&mut visual),
            "",
            "a chat without messages has no answer"
        );

        composer.update_in(&mut visual, |composer, _, cx| {
            let message = store::MessageRecord {
                conversation_id: "chat".into(),
                message_id: "1".into(),
                body_html: "<p>Can you send the report?</p>".into(),
                ..Default::default()
            };
            let store = composer.app.read(cx).store.clone();
            store.upsert_messages(&[message]).unwrap();
        });
        ask(&mut visual);
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(2));
        visual.run_until_parked();
        assert_eq!(value(&mut visual), "Thanks, I will take a look.");
        let undo = visual.debug_bounds(REWRITE_UNDO_TAG).unwrap();
        visual.simulate_click(undo.center(), Default::default());
        visual.run_until_parked();
        assert_eq!(value(&mut visual), "");
    }

    #[gpui_kit::test]
    fn a_selected_middle_word_can_be_removed_from_a_person_mention(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "@Aditya Sameera Kumar Swami",
            &[("u1", "Aditya Sameera Kumar Swami")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("home");
        for _ in "@Aditya ".chars() {
            typist.press("right");
        }
        for _ in "Sameera".chars() {
            typist.press("shift-right");
        }
        typist.press("delete");
        assert_eq!(typist.value(), "@Aditya Kumar Swami");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, "<p><at id=\"0\">Aditya Kumar Swami</at></p>");
        assert_eq!(
            mentions[0].target,
            teams_core::MentionInput::user("u1", "Aditya").target
        );

        typist.press("delete");
        assert_eq!(typist.value(), "@Aditya Swami");
        typist.press("home");
        typist.press("delete");
        assert_eq!(typist.value(), "@Swami");
        assert_eq!(typist.outgoing().mentions[0].target, mentions[0].target);
        typist.press("secondary-z");
        assert_eq!(typist.value(), "@Aditya Swami");
        assert_eq!(typist.outgoing().mentions[0].target, mentions[0].target);
    }

    #[gpui_kit::test]
    fn shortening_a_person_mention_keeps_its_recipient(cx: &mut TestAppContext) {
        use app_widgets::views::proposal_parts::sample_entry;

        let mut typist = typist(cx);
        let entry = sample_entry("@Ada Marie Example", &[("u1", "Ada Marie Example")], &[]);
        load(&mut typist, &entry);
        typist.press("end");
        typist.press("backspace");
        assert_eq!(typist.value(), "@Ada Marie");
        typist.press("backspace");
        assert_eq!(typist.value(), "@Ada");

        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, "<p><at id=\"0\">Ada</at></p>");
        assert_eq!(
            mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada").target
        );

        typist.press("secondary-z");
        assert_eq!(typist.value(), "@Ada Marie");
        assert_eq!(typist.outgoing().mentions[0].target, mentions[0].target);
        typist.press("home");
        typist.press("delete");
        assert_eq!(typist.value(), "@Marie");
        typist.press("delete");
        assert_eq!(typist.value(), "");
    }

    #[gpui_kit::test]
    fn an_image_does_not_turn_an_earlier_literal_into_the_selected_mention(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "word@Ada Example and @Ada Example",
            &[("u1", "Ada Example")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("home");
        for _ in 0..4 {
            typist.press("right");
        }
        paste_image(&mut typist, 2);
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>word<img src="../hostedContents/1/$value">@Ada Example and <at id="0">Ada Example</at></p>"#
        );
        assert_eq!(mentions.len(), 1);
        assert_eq!(
            mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada Example").target
        );
    }

    #[gpui_kit::test]
    fn multiple_missing_images_do_not_drop_the_mention(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "@Ada Example",
            &[("u1", "Ada Example")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("home");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.insert_image_token(1, window, cx);
                composer.insert_image_token(2, window, cx);
            });
        });
        assert_eq!(typist.value(), "\u{fffc}\u{fffc}@Ada Example");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, r#"<p><at id="0">Ada Example</at></p>"#);
        assert_eq!(mentions.len(), 1);
        assert_eq!(
            mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada Example").target
        );
    }

    #[gpui_kit::test]
    fn a_pasted_image_before_a_mention_keeps_both_recipients(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "@Ada Example and @Bo Example",
            &[("u1", "Ada Example"), ("u2", "Bo Example")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("end");
        typist.press("backspace");
        typist.press("home");
        paste_image(&mut typist, 2);
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p><img src="../hostedContents/1/$value"><at id="0">Ada Example</at> and <at id="1">Bo</at></p>"#
        );
        assert_eq!(mentions.len(), 2);
        assert_eq!(
            mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada Example").target
        );
        assert_eq!(
            mentions[1].target,
            teams_core::MentionInput::user("u2", "Bo").target
        );
    }

    #[gpui_kit::test]
    fn a_cut_mention_is_a_mention_again_after_pasting(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "Hi @Ada Example please",
            &[("u1", "Ada Example")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("secondary-a");
        typist.press("secondary-x");
        assert_eq!(typist.value(), "");
        typist.press("secondary-v");
        assert_eq!(typist.value(), "Hi @Ada Example please");
        typist.press("secondary-v");
        let mentions = typist.outgoing().mentions;
        assert_eq!(mentions.len(), 2);
        assert_eq!(
            mentions[1].target,
            teams_core::MentionInput::user("u1", "Ada Example").target
        );
    }

    #[gpui_kit::test]
    fn partial_formatting_applies_to_the_whole_shortened_mention(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry(
            "@Ada Marie Example",
            &[("u1", "Ada Marie Example")],
            &[],
        );
        load(&mut typist, &entry);
        typist.press("end");
        typist.press("backspace");
        typist.press("home");
        typist.press("right");
        typist.press("shift-right");
        typist.press("secondary-b");
        let stored = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&stored.html(), &stored.mentions);
        assert_eq!(html, r#"<p><b><at id="0">Ada Marie</at></b></p>"#);
        assert_eq!(mentions.len(), 1);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&stored, window, cx))
        });
        assert_eq!(typist.outgoing().mentions[0].target, mentions[0].target);
    }

    #[gpui_kit::test]
    fn typing_inside_a_person_mention_can_be_undone_without_losing_the_token(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        let entry = app_widgets::views::proposal_parts::sample_entry("@Ada", &[("u1", "Ada")], &[]);
        load(&mut typist, &entry);
        typist.press("home");
        typist.press("right");
        typist.press("right");
        typist.type_text("x");
        assert_eq!(typist.value(), "@Axda");
        assert!(typist.outgoing().mentions.is_empty());
        typist.press("secondary-z");
        assert_eq!(typist.value(), "@Ada");
        assert_eq!(
            typist.outgoing().mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada").target
        );
    }

    #[gpui_kit::test]
    fn a_mention_with_letters_right_after_it_is_sent_restored_and_rewritten(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".to_owned())
            })
        });
        let sent = |typist: &mut Typist| {
            let outgoing = typist.outgoing();
            let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
            assert_eq!(mentions.len(), 1, "{html}");
            html
        };
        typist.type_text("@Mara");
        typist.press("tab");
        typist.press("backspace");
        typist.type_text("s plan");
        let expected = r#"<p><at id="0">Mara</at>s plan</p>"#;
        assert_eq!(sent(&mut typist), expected);

        let outgoing = typist.outgoing();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&outgoing, window, cx))
        });
        assert_eq!(sent(&mut typist), expected);

        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.ask_about_the_draft(cx);
                composer.answer_arrives("This is @Maras plan.", window, cx)
            })
        });
        assert_eq!(
            sent(&mut typist),
            r#"<p>This is <at id="0">Mara</at>s plan.</p>"#
        );
    }

    #[gpui_kit::test]
    fn a_mention_picked_right_after_an_image_is_sent_and_restored(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".to_owned())
            })
        });
        typist.type_text("hello");
        paste_image(&mut typist, 2);
        typist.type_text("@Mara");
        typist.press("tab");
        assert_eq!(typist.value(), "hello\u{FFFC} @Mara Lindqvist ");

        let outgoing = typist.outgoing();
        typist.press("backspace");
        let shortened = typist.outgoing();
        assert_eq!(shortened.mentions[0].target, outgoing.mentions[0].target);
        let (html, _) = teams_core::apply_mentions(&shortened.html(), &shortened.mentions);
        assert_eq!(
            html,
            "<p>hello<img src=\"../hostedContents/1/$value\"> <at id=\"0\">Mara</at></p>"
        );
        typist.press("secondary-z");
        assert_eq!(typist.value(), "hello\u{FFFC} @Mara Lindqvist ");
        assert_eq!(typist.outgoing().mentions, outgoing.mentions);
        typist.press(REDO);
        assert_eq!(typist.value(), "hello\u{FFFC} @Mara");
        assert_eq!(typist.outgoing().mentions, shortened.mentions);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&outgoing, window, cx))
        });
        let restored = typist.outgoing();
        assert_eq!(restored.mentions, outgoing.mentions);
        let (html, _) = teams_core::apply_mentions(&restored.html(), &restored.mentions);
        assert_eq!(
            html,
            "<p>hello<img src=\"../hostedContents/1/$value\"> <at id=\"0\">Mara Lindqvist</at></p>"
        );
        typist.press("end");
        typist.press("backspace");
        assert_eq!(typist.value(), "hello\u{FFFC} @Mara");
        let shortened = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&shortened.html(), &shortened.mentions);
        assert_eq!(
            html,
            "<p>hello<img src=\"../hostedContents/1/$value\"> <at id=\"0\">Mara</at></p>"
        );
        assert_eq!(mentions[0].target, restored.mentions[0].target);
    }

    #[gpui_kit::test]
    fn picking_a_mention_after_the_text_was_replaced_changes_nothing(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".to_owned())
            })
        });
        typist.type_text("a long text for @Mara");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                // A rewrite replaces the text like this, without a change event.
                composer
                    .input
                    .update(cx, |state, cx| state.set_value("short", window, cx));
                assert!(composer.popup.is_some());
                composer.accept_mention(window, cx);
            })
        });
        assert_eq!(typist.value(), "short");
    }

    fn wide_png_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(600, 300)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn caret_is_visible(typist: &mut Typist<'_>) -> bool {
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            let state = composer.read(cx).input.read(cx);
            let cursor = state.cursor();
            let caret = state.range_to_bounds(&(cursor..cursor)).unwrap();
            let viewport = state.input_bounds();
            caret.origin.y >= viewport.origin.y && caret.bottom() <= viewport.bottom()
        })
    }

    #[gpui_kit::test]
    fn typing_after_a_tall_image_keeps_the_caret_in_view(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("look at this ");
        typist.cx.write_to_clipboard(gpui_kit::ClipboardItem {
            entries: vec![gpui_kit::ClipboardEntry::Image(
                gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, wide_png_bytes()),
            )],
        });
        typist.press("secondary-v");
        typist.act(|window, _| window.refresh());
        typist.type_text("and then more text");
        typist.act(|window, _| window.refresh());
        assert!(caret_is_visible(&mut typist));
    }

    fn picture_ranges(typist: &mut Typist<'_>) -> Vec<std::ops::Range<usize>> {
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            let state = composer.read(cx).input.read(cx);
            let spans = state.tokens().iter();
            spans
                .filter(|span| span.token().id().starts_with("emoji:"))
                .map(|span| span.range())
                .collect()
        })
    }

    #[gpui_kit::test]
    fn emoji_show_their_picture_and_stay_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ok ");
        typist.act(|window, cx| window.input("👍🏽", cx));
        typist.type_text("!");
        let emoji = 3..3 + "👍🏽".len();
        assert_eq!(picture_ranges(&mut typist), std::slice::from_ref(&emoji));
        assert_eq!(typist.value(), "ok 👍🏽!");
        assert_eq!(typist.draft().text(), "ok 👍🏽!");

        typist.press("left backspace");
        assert_eq!(typist.value(), "ok !", "one key takes the whole emoji");
        typist.press("secondary-z");
        assert_eq!(typist.value(), "ok 👍🏽!");
        assert_eq!(picture_ranges(&mut typist), [emoji]);
        typist.type_text("x");
        assert_eq!(typist.value().matches("👍🏽").count(), 1);
    }

    #[gpui_kit::test]
    fn emoji_from_a_smiley_or_a_paste_show_their_picture(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(":) ");
        assert_eq!(picture_ranges(&mut typist).len(), 1);
        typist.press("secondary-z");
        assert_eq!(
            typist.value(),
            ":) ",
            "undo still brings the typed smiley back"
        );
        assert!(picture_ranges(&mut typist).is_empty());

        typist.press("secondary-a");
        typist.act(|window, cx| window.input("🎉🎉 1 # done", cx));
        assert_eq!(picture_ranges(&mut typist), [0..4, 4..8]);
        typist.press("secondary-a");
        typist.act(|window, cx| window.input(&"🎉".repeat(300), cx));
        assert!(picture_ranges(&mut typist).is_empty(), "a wall stays text");
        typist.press("secondary-a");
        typist.act(|window, cx| window.input(&"🎉".repeat(200), cx));
        assert_eq!(picture_ranges(&mut typist).len(), 200);
        typist.act(|window, cx| window.input("🎉", cx));
        assert!(picture_ranges(&mut typist).is_empty(), "also once it grows");
    }

    #[gpui_kit::test]
    fn emoji_in_a_table_cell_show_their_picture_but_not_as_code(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 2);
        typist.type_text("a");
        typist.act(|window, cx| window.input("🎉", cx));
        let shown = |typist: &mut Typist<'_>| {
            let composer = typist.composer.clone();
            typist.cx.update(|cx| {
                let composer = composer.read(cx);
                (
                    composer.shows_emoji_pictures(cx),
                    composer.outgoing(cx).unwrap().html().contains("🎉"),
                )
            })
        };
        assert_eq!(shown(&mut typist), (true, true));
        typist.press("secondary-a");
        let composer = typist.composer.clone();
        typist.act(move |window, cx| {
            composer.update(cx, |composer, cx| {
                composer.toggle_mark(teams_core::MarkKind::Code, window, cx)
            })
        });
        assert_eq!(shown(&mut typist), (false, true));
    }

    #[gpui_kit::test]
    fn a_picture_follows_the_emoji_and_its_format(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.act(|window, cx| window.input("👍", cx));
        typist.act(|window, cx| window.input("🏽", cx));
        assert_eq!(typist.value(), "👍🏽");
        assert_eq!(picture_ranges(&mut typist), [0..8]);

        typist.press("secondary-a");
        let composer = typist.composer.clone();
        let toggle_code = |typist: &mut Typist<'_>| {
            let composer = composer.clone();
            typist.act(move |window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.toggle_mark(teams_core::MarkKind::Code, window, cx)
                })
            });
        };
        toggle_code(&mut typist);
        assert!(picture_ranges(&mut typist).is_empty());
        toggle_code(&mut typist);
        assert_eq!(picture_ranges(&mut typist), [0..8]);
    }

    #[gpui_kit::test]
    fn emoji_in_code_and_in_a_mention_have_no_picture(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("`");
        typist.act(|window, cx| window.input("a🎉b", cx));
        typist.type_text("` ");
        assert!(typist.draft().in_code(2));
        assert!(picture_ranges(&mut typist).is_empty());

        let entry =
            app_widgets::views::proposal_parts::sample_entry("@Ada 🎉", &[("u1", "Ada 🎉")], &[]);
        load(&mut typist, &entry);
        assert!(picture_ranges(&mut typist).is_empty());
        assert_eq!(typist.outgoing().mentions.len(), 1);
    }

    #[gpui_kit::test]
    fn deleting_the_token_drops_the_image_and_undo_brings_it_back(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ab");
        typist.press("left");
        paste_image(&mut typist, 2);
        typist.press("backspace");
        assert_eq!(typist.value(), "ab");
        assert!(image_tokens(&mut typist).is_empty());
        let outgoing = typist.outgoing();
        assert!(outgoing.images.is_empty());
        assert_eq!(outgoing.html(), "<p>ab</p>");
        typist.press("secondary-z");
        assert_eq!(typist.value(), "a\u{FFFC}b");
        assert_eq!(image_tokens(&mut typist), vec![(1..4, true)]);
        assert_eq!(typist.outgoing().images.len(), 1);
    }

    #[gpui_kit::test]
    fn the_remove_button_drops_the_image_and_one_undo_brings_it_back(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ab");
        paste_image(&mut typist, 2);
        typist.type_text("cd");
        let composer = typist.composer.clone();
        let id = typist.cx.update(|cx| {
            let state = composer.read(cx).input.read(cx);
            super::super::image_id(state.tokens()[0].token()).unwrap()
        });
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.remove_image_token(id, window, cx)
            });
        });
        assert_eq!(typist.value(), "abcd");
        assert!(image_tokens(&mut typist).is_empty());
        assert!(typist.outgoing().images.is_empty());
        typist.press("secondary-z");
        assert_eq!(typist.value(), "ab\u{FFFC}cd");
        assert_eq!(image_tokens(&mut typist), vec![(2..5, true)]);
        assert_eq!(typist.outgoing().images.len(), 1);
    }

    #[gpui_kit::test]
    fn images_are_sent_in_the_order_they_appear_in_the_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("x");
        paste_image(&mut typist, 2);
        typist.type_text("y");
        typist.press(if cfg!(target_os = "macos") {
            "cmd-up"
        } else {
            "ctrl-home"
        });
        paste_image(&mut typist, 4);
        assert_eq!(typist.value(), "\u{FFFC}x\u{FFFC}y");
        let outgoing = typist.outgoing();
        let dimensions: Vec<_> = outgoing
            .images
            .iter()
            .map(|image| match image {
                crate::outgoing::OutgoingImage::Inline(inline) => inline.dimensions,
                crate::outgoing::OutgoingImage::Remote(_) => None,
            })
            .collect();
        assert_eq!(dimensions, [Some((4, 4)), Some((2, 2))]);
        assert_eq!(
            outgoing.html(),
            "<p><img src=\"../hostedContents/1/$value\">x<img src=\"../hostedContents/2/$value\">y</p>"
        );
    }

    #[gpui_kit::test]
    fn an_image_alone_can_be_sent_and_never_leaks_into_copied_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        paste_image(&mut typist, 2);
        let composer = typist.composer.clone();
        assert!(typist.cx.update(|cx| composer.read(cx).can_send(cx)));
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.text(), "");
        assert_eq!(outgoing.images.len(), 1);
        typist.type_text("hi");
        typist.press("secondary-a secondary-c");
        let copied = typist.cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("hi"));
    }

    #[gpui_kit::test]
    fn an_inserted_gif_alone_can_be_sent_and_undo_removes_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        assert!(!typist.cx.update(|cx| composer.read(cx).can_send(cx)));
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.insert_remote_image(
                    super::super::RemoteImage {
                        kind: crate::remote_image::RemoteKind::Gif,
                        url: "https://media0.giphy.com/media/a/giphy.gif".into(),
                        title: "Wave".into(),
                        width: 200,
                        height: 100,
                    },
                    window,
                    cx,
                )
            });
        });
        assert!(typist.cx.update(|cx| composer.read(cx).can_send(cx)));
        assert_eq!(typist.value(), "\u{FFFC}");
        let outgoing = typist.outgoing();
        assert!(
            outgoing
                .html()
                .starts_with("<p><img src=\"https://media0.giphy.com/")
        );
        assert!(outgoing.extras().images.is_empty());
        typist.press("secondary-z");
        assert_eq!(typist.value(), "");
        assert!(!typist.cx.update(|cx| composer.read(cx).can_send(cx)));
    }

    #[gpui_kit::test]
    fn custom_shortcode_inserts_an_inline_emoji_and_preserves_surrounding_text(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        typist.type_text("hi :TEAM-party: there");
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.text(), "hi :team-party: there");
        assert!(!outgoing.has_attachments());
        let html = outgoing.html();
        assert!(html.starts_with("<p>hi <span contenteditable=\"false\"><img alt=\"team-party\""));
        assert!(html.contains("itemid=\"team-party;demo-party\""));
        assert!(html.contains("itemtype=\"http://schema.skype.com/CustomEmoji\""));
        assert!(html.contains("/objects/demo-party/views/imgt2_anim"));
        assert!(html.ends_with("width:20px;height:20px;\"></span> there</p>"));
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&outgoing, window, cx));
            assert_eq!(composer.read(cx).input.read(cx).tokens().len(), 1);
        });
        assert_eq!(typist.outgoing().html(), html);
    }

    #[gpui_kit::test]
    fn restored_custom_emoji_retries_its_cached_image_when_the_engine_starts(
        cx: &mut TestAppContext,
    ) {
        struct Offline;
        impl session::Transport for Offline {
            fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(
                &self,
                _: session::App,
                _: bool,
            ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
                panic!("cached emoji must not open a tab")
            }
            fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
                panic!("cached emoji must not reload a tab")
            }
            fn diagnose(
                &self,
                _apps: &'static [session::App],
            ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
                panic!("cached emoji must not need a browser")
            }
        }

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let app = typist.cx.update(|cx| composer.read(cx).app.clone());
        let key = "cached-cat;demo-cat";
        let image = crate::rows::custom_emoji_image(key).unwrap();
        let mut outgoing = super::outgoing_with("", vec![]);
        outgoing.draft.replace_with_custom_emoji(0..0, key);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&outgoing, window, cx));
            assert_eq!(composer.read(cx).input.read(cx).tokens().len(), 1);
            assert!(app.read(cx).directory.image(&image.url).is_none());
        });
        let cache = tempfile::tempdir().unwrap();
        let path = store::ImageFileCache::open(cache.path(), 4096)
            .unwrap()
            .put(image.key(), &png_bytes(2), "png")
            .unwrap();
        let session = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(session::Session::with_transport(
                Arc::new(Offline),
                Default::default(),
            ))
            .unwrap();
        typist.act(|_, cx| {
            app.update(cx, |state, cx| {
                let engine =
                    teams_core::SyncEngine::new(graph::Graph::new(session), state.store.clone())
                        .with_image_dir(cache.path(), 4096)
                        .unwrap();
                state.engine = Some(Arc::new(engine));
                cx.emit(crate::app_state::AppEvent::Status);
            });
        });
        typist
            .cx
            .update(|cx| assert_eq!(app.read(cx).directory.image(&image.url).unwrap().path, path));
    }

    #[gpui_kit::test]
    fn markdown_mode_formats_text_around_custom_emoji(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let app = typist.cx.update(|cx| typist.composer.read(cx).app.clone());
        typist.act(|_, cx| app.update(cx, |state, _| state.markdown_mode = true));
        typist.type_text("**hi** :team-wave: *bye*");
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.text(), "hi :team-wave: bye");
        let html = outgoing.html();
        assert!(html.starts_with("<p><b>hi</b> <span"));
        assert!(html.contains("itemid=\"team-wave;demo-wave\""));
        assert!(html.ends_with("</span> <i>bye</i></p>"));
    }

    #[gpui_kit::test]
    fn late_custom_catalog_respects_the_arrow_selection_even_past_the_limit(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.type_text(":sm");
        typist.press("down");
        let glyph = typist.cx.update(|cx| {
            let popup = composer.read(cx).emoji_popup.as_ref().unwrap();
            assert_eq!(popup.highlighted, 1);
            let Some(crate::emoji::Suggestion::BuiltIn(found)) = popup.selected() else {
                panic!("expected a built-in match");
            };
            found.glyph
        });
        typist.act(|_, cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, cx| {
                state.custom_emoji = (0..50).map(|i| format!("sm;demo-{i:02}")).collect();
                cx.emit(crate::app_state::AppEvent::CustomEmoji);
            });
        });
        typist.press("tab");
        assert_eq!(typist.value(), glyph);
    }

    fn type_pending_custom_shortcode(typist: &mut Typist<'_>) {
        let app = typist.cx.update(|cx| typist.composer.read(cx).app.clone());
        typist.act(|_, cx| {
            app.update(cx, |state, _| {
                state.mode.demo = false;
                state.custom_emoji.clear();
                assert!(state.engine.is_none());
            });
        });
        typist.type_text("hi :delayed-cat:");
        typist
            .cx
            .update(|cx| assert!(app.read(cx).custom_emoji_loading()));
    }

    fn deliver_custom_catalog(typist: &mut Typist<'_>) {
        let app = typist.cx.update(|cx| typist.composer.read(cx).app.clone());
        typist.act(|_, cx| {
            app.update(cx, |state, cx| {
                state.custom_emoji = vec!["delayed-cat;demo-cat".into()];
                cx.emit(crate::app_state::AppEvent::CustomEmoji);
            });
        });
    }

    #[gpui_kit::test]
    fn late_custom_shortcode_keeps_the_space_and_caret(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        type_pending_custom_shortcode(&mut typist);
        typist.type_text(" ");
        deliver_custom_catalog(&mut typist);
        assert!(typist.outgoing().html().contains("delayed-cat;demo-cat"));
        typist.type_text("there");
        assert_eq!(typist.outgoing().text(), "hi :delayed-cat: there");
    }

    #[gpui_kit::test]
    fn late_custom_shortcode_leaves_other_edits_alone(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        type_pending_custom_shortcode(&mut typist);
        typist.type_text(" x");
        typist.press("backspace");
        deliver_custom_catalog(&mut typist);
        assert_eq!(typist.value(), "hi :delayed-cat: ");
    }

    #[gpui_kit::test]
    fn late_custom_shortcode_does_not_move_the_caret_back(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        type_pending_custom_shortcode(&mut typist);
        typist.type_text(" ");
        typist.press("left");
        deliver_custom_catalog(&mut typist);
        typist.type_text("!");
        assert_eq!(typist.value(), "hi :delayed-cat:! ");
    }

    #[gpui_kit::test]
    fn replacing_a_converted_emoji_does_not_restore_its_shortcode(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(":team-party:");
        assert!(typist.outgoing().html().contains("team-party;demo-party"));
        typist.press("secondary-a");
        typist.type_text(":team-wa");
        typist.press("tab");
        assert!(typist.outgoing().html().contains("team-wave;demo-wave"));
        typist.press("backspace");
        assert_eq!(typist.value(), "");
    }

    #[gpui_kit::test]
    fn custom_suggestion_accepts_tab_and_backspace_removes_one_emoji(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(":team-wa");
        typist.press("tab");
        assert_eq!(typist.outgoing().text(), ":team-wave:");
        let html = typist.outgoing().html();
        assert!(html.contains("itemid=\"team-wave;demo-wave\""));
        assert!(html.contains("width:50px;height:50px;"));
        typist.press("backspace");
        assert_eq!(typist.value(), "");
    }

    #[gpui_kit::test]
    fn open_shortcode_search_picks_up_a_late_catalog(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let app = typist.cx.update(|cx| typist.composer.read(cx).app.clone());
        typist.type_text(":delayed-gif");
        typist.act(|_, cx| {
            app.update(cx, |state, cx| {
                state.custom_emoji = vec!["delayed-gif;demo-late".into()];
                cx.emit(crate::app_state::AppEvent::CustomEmoji);
            });
        });
        typist.press("enter");
        assert!(
            typist
                .outgoing()
                .html()
                .contains("itemid=\"delayed-gif;demo-late\"")
        );
    }

    #[gpui_kit::test]
    fn closing_custom_code_can_be_undone_and_unknown_codes_stay_literal(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(":team-coffee:");
        assert!(typist.outgoing().html().contains("team-coffee;demo-coffee"));
        typist.press("backspace");
        assert_eq!(typist.outgoing().html(), "<p>:team-coffee:</p>");
        typist.type_text(" :unknown-emoji: :thumbsup:");
        assert_eq!(typist.outgoing().text(), ":team-coffee: :unknown-emoji: 👍");
    }

    #[gpui_kit::test]
    fn emoji_suggestions_follow_a_language_change_without_retyping(cx: &mut TestAppContext) {
        use app_base::ui_locale::LocalePreference;

        let _guard = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let set_language = |language, cx: &mut gpui_kit::App| {
            let store = composer.read(cx).app.read(cx).store.clone();
            crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx);
        };
        typist.act(|_, cx| set_language("de", cx));
        typist.type_text(":daumen");
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).emoji_popup.is_some())
        );
        typist.act(|_, cx| set_language("en", cx));
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).emoji_popup.is_none())
        );
        assert_eq!(typist.value(), ":daumen");
    }

    #[gpui_kit::test]
    fn the_placeholder_follows_the_language_in_every_place(cx: &mut TestAppContext) {
        use app_base::ui_locale::{LocalePreference, tr};

        let _guard = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        typist.type_text("half a message");
        let composer = typist.composer.clone();
        let mut shown_in = |language| {
            let mut shown = String::new();
            typist.act(|_, cx| {
                let store = composer.read(cx).app.read(cx).store.clone();
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx);
            });
            typist.act(|window, cx| {
                let input = composer.read(cx).input.read(cx);
                shown = input.presentation().placeholder().to_string();
                assert_eq!(input.value().as_ref(), "half a message");
                composer.update(cx, |composer, cx| {
                    composer.set_placeholder(|| tr("composer.reply_in_thread"), window, cx)
                });
            });
            shown
        };
        assert_eq!(shown_in("de"), "Nachricht eingeben");
        // From here on it is the reply box of a post.
        assert_eq!(shown_in("en"), "Reply in thread");
        assert_eq!(shown_in("de"), "Im Thread antworten");
        shown_in("en");
    }

    #[gpui_kit::test]
    fn an_open_announcement_follows_the_language(cx: &mut TestAppContext) {
        use app_base::ui_locale::{LocalePreference, tr};

        let _guard = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.toggle_announcement(window, cx));
        });
        for language in ["de", "en"] {
            typist.act(|_, cx| {
                let store = composer.read(cx).app.read(cx).store.clone();
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx);
            });
            typist.act(|_, cx| {
                let headline = &composer.read(cx).announcement.as_ref().unwrap().headline;
                let shown = headline.read(cx).presentation().placeholder().to_string();
                assert_eq!(shown, tr("composer.post.headline"));
                let subject = composer.read(cx).subject_placeholder();
                assert_eq!(subject, tr("composer.post.subheading"));
            });
        }
    }

    #[gpui_kit::test]
    fn an_inserted_emoji_lands_at_the_cursor(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ab");
        typist.press("left");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.insert_emoji("\u{1F44D}", window, cx)
            });
        });
        assert_eq!(typist.value(), "a\u{1F44D}b");
    }

    fn pick_emoji(typist: &mut Typist<'_>, glyph: &str) {
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.insert_emoji(glyph, window, cx));
        });
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_replaces_the_selection_and_backspace_removes_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ab");
        typist.press("secondary-a");
        pick_emoji(&mut typist, "team-party;demo-party");
        assert_eq!(typist.outgoing().text(), ":team-party:");
        assert!(
            typist
                .outgoing()
                .html()
                .contains("itemid=\"team-party;demo-party\"")
        );
        typist.press("backspace");
        assert_eq!(typist.value(), "");
    }

    #[gpui_kit::test]
    fn the_gif_command_opens_the_picker_and_escape_closes_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let picker = typist
            .cx
            .update(|cx| typist.composer.read(cx).fun_picker.clone());
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("a", window, cx);
                // The demo answers a GIF search from another thread, which the test does not allow.
                composer.app.update(cx, |state, _| state.mode.demo = false);
                composer.focus(window, cx);
            });
            window.render_frame(cx);
        });
        typist.type_text("/gif");
        typist.press("enter");
        assert_eq!(typist.value(), "");
        typist.act(|window, cx| window.render_frame(cx));
        assert!(typist.cx.update(|cx| picker.read(cx).is_open(cx)));
        typist.press("escape");
        typist.act(|window, cx| window.render_frame(cx));
        assert!(!typist.cx.update(|cx| picker.read(cx).is_open(cx)));
        typist.type_text("again");
        assert_eq!(typist.value(), "again");
    }

    #[gpui_kit::test]
    fn keys_make_lists_mark_as_important_and_show_the_commands(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.show_commands(window, cx))
        });
        assert_eq!(typist.value(), "/");
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).slash_popup.is_some())
        );
        typist.press("backspace");
        typist.type_text("one");
        typist.press("secondary-shift-7");
        assert!(typist.outgoing().html().contains("<ol>"));
        typist.press("secondary-shift-8");
        assert!(typist.outgoing().html().contains("<ul>"));
        let importance = |typist: &mut Typist| {
            typist
                .cx
                .update(|cx| typist.composer.read(cx).sendable_importance(cx))
        };
        // Debug builds give the key itself to the inspector of gpui-component.
        let toggle = |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
            window.dispatch_action(Box::new(crate::views::actions::ToggleImportant), cx)
        };
        typist.act(toggle);
        assert_eq!(importance(&mut typist), store::MessageImportance::High);
        typist.act(toggle);
        assert_eq!(importance(&mut typist), store::MessageImportance::Normal);
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_stays_text_in_inline_code(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("`ab`");
        typist.press("left");
        pick_emoji(&mut typist, "team-party;demo-party");
        assert_eq!(typist.value(), "a:team-party:b");
        assert!(!typist.outgoing().html().contains("demo-party"));
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_stays_text_over_a_selection_starting_in_inline_code(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        typist.type_text("`ab`");
        typist.press("secondary-a");
        pick_emoji(&mut typist, "team-party;demo-party");
        assert_eq!(typist.value(), ":team-party:");
        assert!(!typist.outgoing().html().contains("demo-party"));
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_stays_text_with_code_switched_on(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.toggle_mark(teams_core::MarkKind::Code, window, cx)
            });
        });
        pick_emoji(&mut typist, "team-party;demo-party");
        assert_eq!(typist.value(), ":team-party:");
        assert!(typist.outgoing().html().contains("<code"));
        assert!(!typist.outgoing().html().contains("demo-party"));
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_lands_after_text_the_draft_has_not_taken_yet(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            let input = composer.read(cx).input.clone();
            // Like uncommitted IME text: in the field without a change event.
            input.update(cx, |state, cx| {
                state.set_value("ab", window, cx);
                state.set_selected_range(2..2, cx);
            });
        });
        pick_emoji(&mut typist, "team-party;demo-party");
        assert_eq!(typist.outgoing().text(), "ab:team-party:");
    }

    #[gpui_kit::test]
    fn a_picked_org_emoji_stays_text_in_a_code_block(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        pick_emoji(&mut typist, "team-party;demo-party");
        assert!(typist.value().ends_with(":team-party:"));
        assert!(!typist.outgoing().html().contains("demo-party"));
    }

    #[gpui_kit::test]
    fn pasted_text_loses_object_marks(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("a\u{FFFC}b".to_owned()));
        typist.press("secondary-v");
        assert_eq!(typist.value(), "ab");
    }

    #[gpui_kit::test]
    fn a_restored_outgoing_gets_its_image_tokens_back(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let outgoing = super::outgoing_with("x\u{FFFC}y", vec![super::placed_image(3)]);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&outgoing, window, cx));
        });
        assert_eq!(typist.value(), "x\u{FFFC}y");
        assert_eq!(image_tokens(&mut typist), vec![(1..4, true)]);
        let again = typist.outgoing();
        assert_eq!(again.images, outgoing.images);
        assert_eq!(
            again.html(),
            "<p>x<img src=\"../hostedContents/1/$value\">y</p>"
        );
    }

    fn come_back(typist: &mut Typist<'_>) {
        typist
            .cx
            .executor()
            .advance_clock(std::time::Duration::from_secs(3));
        typist.cx.run_until_parked();
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                assert!(!composer.has_unsaved_draft());
                composer.reload_stored_draft(window, cx);
            });
        });
    }

    #[gpui_kit::test]
    fn the_link_card_stays_as_it_is_when_the_text_is_the_same(cx: &mut TestAppContext) {
        const LINK: &str = "https://example.com/plan";
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                composer.set_text(LINK, window, cx);
                composer.link.reset();
                composer.link.observe(Some(LINK.into()), false);
                composer.schedule_draft_save(cx);
            });
        });
        let has_card_later = |typist: &mut Typist<'_>| {
            come_back(typist);
            assert_eq!(typist.value(), LINK);
            let composer = typist.composer.clone();
            typist
                .cx
                .update(|cx| composer.read(cx).link.shown().is_some())
        };
        assert!(!has_card_later(&mut typist));
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.finish_link_preview(LINK, crate::demo::link_preview(LINK), cx);
            });
        });
        assert!(
            has_card_later(&mut typist),
            "it arrived after the text was stored"
        );
        typist.act(|_, cx| composer.update(cx, |composer, _| composer.link.dismiss()));
        assert!(!has_card_later(&mut typist));

        let store = typist
            .cx
            .update(|cx| composer.read(cx).app.read(cx).store.clone());
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.link.observe(None, true);
                composer.link.observe(Some(LINK.into()), false);
                composer.finish_link_preview(LINK, crate::demo::link_preview(LINK), cx);
            });
        });
        assert!(has_card_later(&mut typist));
        store.delete_draft("chat").unwrap();
        come_back(&mut typist);
        assert_eq!(typist.value(), "");
        cx.update(|cx| assert!(composer.read(cx).link.shown().is_none()));
    }

    #[gpui_kit::test]
    fn an_important_draft_stays_important(cx: &mut TestAppContext) {
        use store::MessageImportance::{High, Normal};
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let open = |typist: &mut Typist<'_>, chat: &str| {
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.leave_conversation(chat, None, cx);
                    composer.set_conversation(chat, window, cx);
                });
            });
        };
        open(&mut typist, "chat");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("plan", window, cx);
                composer.choose_importance(High, window, cx);
            });
        });
        open(&mut typist, "other");
        typist.type_text("lunch");
        assert_eq!(typist.outgoing().importance, Normal);
        open(&mut typist, "chat");
        assert_eq!(typist.outgoing().importance, High);
        come_back(&mut typist);
        assert_eq!(typist.outgoing().importance, High);
    }

    #[gpui_kit::test]
    fn only_a_changed_draft_replaces_a_newer_one(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let store = typist
            .cx
            .update(|cx| composer.read(cx).app.read(cx).store.clone());
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                composer.set_text("old plan", window, cx);
                composer.save_draft_now(cx);
            });
        });
        let mut newer = typist.outgoing();
        newer.draft = teams_core::Draft::from_markdown("new plan");
        let stored = crate::stored_outgoing::encode(&newer).unwrap();
        let mut record = store.draft("chat").unwrap().unwrap();
        record.payload = stored.payload;
        record.updated_at += chrono::Duration::seconds(1);
        store.save_draft(&record).unwrap();
        let text_after_save = |typist: &mut Typist<'_>| {
            typist.act(|_, cx| {
                composer.update(cx, |composer, cx| composer.save_draft_now(cx));
            });
            let record = store.draft("chat").unwrap().unwrap();
            let draft = crate::stored_outgoing::decode(&record.payload, &record.images);
            draft.unwrap().text().to_owned()
        };
        assert_eq!(text_after_save(&mut typist), "new plan");
        typist.type_text("!");
        assert_eq!(text_after_save(&mut typist), "old plan!");
    }

    #[gpui_kit::test]
    fn only_an_unchanged_editor_takes_a_newer_draft(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let store = typist
            .cx
            .update(|cx| composer.read(cx).app.read(cx).store.clone());
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                composer.set_text("old plan", window, cx);
                composer.save_draft_now(cx);
            });
        });
        let mut other = typist.outgoing();
        let mut stored_elsewhere = |text: &str| {
            other.draft = teams_core::Draft::from_markdown(text);
            let stored = crate::stored_outgoing::encode(&other).unwrap();
            let mut record = store.draft("chat").unwrap().unwrap();
            record.payload = stored.payload;
            record.updated_at += chrono::Duration::seconds(1);
            store.save_draft(&record).unwrap();
        };
        let focus = |typist: &mut Typist<'_>| {
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| composer.take_newer_draft(window, cx));
            });
            typist.value()
        };
        stored_elsewhere("new plan");
        assert_eq!(focus(&mut typist), "new plan");

        // Text that came here without a save, as from a new chat, is not replaced.
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.set_text("mine", window, cx));
        });
        stored_elsewhere("newer plan");
        assert_eq!(focus(&mut typist), "mine");
    }

    #[gpui_kit::test]
    fn storing_all_text_leaves_an_unchanged_draft_alone(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let store = typist
            .cx
            .update(|cx| composer.read(cx).app.read(cx).store.clone());
        let mut store_text = |text: Option<&str>| {
            std::thread::sleep(std::time::Duration::from_millis(2));
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.set_conversation("chat", window, cx);
                    if let Some(text) = text {
                        composer.set_text(text, window, cx);
                    }
                    assert!(composer.store_all_text(cx));
                });
            });
            store.draft_saved_at("chat").unwrap()
        };
        assert_eq!(store_text(None), None);
        let first = store_text(Some("plan"));
        assert!(first.is_some());
        assert_eq!(store_text(None), first);
        assert_ne!(store_text(Some("other plan")), first);
    }

    #[gpui_kit::test]
    fn a_picture_removed_here_leaves_the_stored_draft(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                composer.set_text("plan", window, cx);
                composer.schedule_draft_save(cx);
            });
        });
        come_back(&mut typist);
        let with_picture = super::outgoing_with("plan\u{FFFC}", vec![super::placed_image(3)]);
        let stored = crate::stored_outgoing::encode(&with_picture).unwrap();
        let store = typist
            .cx
            .update(|cx| composer.read(cx).app.read(cx).store.clone());
        let mut record = store.draft("chat").unwrap().unwrap();
        (record.payload, record.images) = (stored.payload, stored.images);
        store.save_draft(&record).unwrap();
        come_back(&mut typist);
        assert_eq!(typist.outgoing().images.len(), 1);

        typist.press("ctrl-end backspace");
        come_back(&mut typist);
        assert!(store.draft("chat").unwrap().unwrap().images.is_empty());
    }

    fn load(
        typist: &mut Typist<'_>,
        entry: &crate::agent_api::ProposalEntry,
    ) -> Vec<(String, Vec<u8>)> {
        let composer = typist.composer.clone();
        let mentions = crate::views::proposal_parts::mentions(entry);
        let pictures = crate::views::proposal_parts::picture_files(entry);
        let loaded = pictures.clone();
        let text = entry.proposal.text.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.load_proposal(&text, &mentions, pictures, window, cx)
            });
        });
        loaded
    }

    #[gpui_kit::test]
    fn subject_backspace_leaves_the_body_mention_alone(cx: &mut TestAppContext) {
        use gpui_kit::component::input::InputState;
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            let subject = cx.new(|cx| InputState::new(window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-channel-1-1", window, cx);
                composer.set_post_layout(Some(subject), cx);
            });
        });
        typist.type_text("@Mara");
        typist.press("tab");
        assert_eq!(typist.value(), "@Mara Lindqvist ");
        typist.act(|window, cx| {
            let subject = composer.read(cx).post_subject.clone().unwrap();
            subject.update(cx, |state, cx| state.focus(window, cx));
        });
        typist.type_text("Plan");
        typist.press("backspace");
        assert_eq!(typist.value(), "@Mara Lindqvist ");
        assert_eq!(typist.outgoing().subject.as_deref(), Some("Pla"));
    }

    fn shortened_after_literal(cx: &mut TestAppContext) -> Typist<'_> {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                composer.set_text("@Mara asked", window, cx);
            });
        });
        typist.press("end");
        typist.type_text(" @Mara");
        typist.press("tab backspace");
        assert_eq!(typist.value(), "@Mara asked @Mara");
        typist
    }

    #[gpui_kit::test]
    fn shortened_mention_survives_draft_and_outbox_storage(cx: &mut TestAppContext) {
        use crate::stored_outgoing::{decode, encode};
        let mut typist = shortened_after_literal(cx);
        let stored = encode(&typist.outgoing()).unwrap();
        let restored = decode(&stored.payload, &stored.images).unwrap();
        let expected = r#"<p>@Mara asked <at id="0">Mara</at></p>"#;
        assert_eq!(
            teams_core::apply_mentions(&restored.html(), &restored.mentions).0,
            expected
        );
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.restore(&restored, window, cx));
        });
        let draft = typist.outgoing();
        assert_eq!(
            teams_core::apply_mentions(&draft.html(), &draft.mentions).0,
            expected
        );
    }

    #[gpui_kit::test]
    fn shortened_mention_moves_after_cancelling_an_edit(cx: &mut TestAppContext) {
        let mut typist = shortened_after_literal(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let mut edit = super::outgoing_with("old body", vec![]);
                edit.edit = Some(super::super::EditPreview {
                    message_id: "reply".into(),
                    excerpt: edit.text(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.begin_edit(edit, window, cx);
                composer.cancel_edit(window, cx);
                composer.input.update(cx, |state, cx| {
                    state.set_selected_range(0.."@Mara asked ".len(), cx)
                });
            });
        });
        typist.press("backspace");
        assert_eq!(typist.value(), "@Mara");
        let outgoing = typist.outgoing();
        assert_eq!(
            teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions).0,
            r#"<p><at id="0">Mara</at></p>"#
        );
    }

    #[gpui_kit::test]
    fn shortening_skips_a_literal_name_and_keeps_the_next_word_separate(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                composer.set_text("@Mara asked", window, cx);
            });
        });
        typist.press("end");
        typist.type_text(" @Mara");
        typist.press("tab");
        typist.type_text("hello");
        typist.press("left left left left left backspace");
        assert_eq!(typist.value(), "@Mara asked @Mara hello");
        let outgoing = typist.outgoing();
        let (html, _) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, r#"<p>@Mara asked <at id="0">Mara</at> hello</p>"#);
    }

    #[gpui_kit::test]
    fn emoji_codes_of_a_proposal_load_as_emoji(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.load_proposal("done :team-party: :smile:", &[], Vec::new(), window, cx);
                assert_eq!(composer.input.read(cx).tokens().len(), 2);
            });
        });
        let html = typist.outgoing().html();
        assert!(html.contains("itemid=\"team-party;demo-party\""), "{html}");
        assert!(!html.contains(":smile:"), "{html}");
    }

    #[gpui_kit::test]
    fn undo_restores_the_mention_when_plain_text_repeats_the_surname(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.load_proposal(
                    "@Mara Lindqvist Lindqvist",
                    &[teams_core::MentionInput::user("u1", "Mara Lindqvist")],
                    Vec::new(),
                    window,
                    cx,
                )
            });
        });
        typist.press("home");
        for _ in "@Mara Lindqvist".chars() {
            typist.press("right");
        }
        typist.press("backspace");
        assert_eq!(typist.value(), "@Mara Lindqvist");
        assert_eq!(typist.outgoing().mentions[0].text, "Mara");
        typist.press("secondary-z");
        assert_eq!(typist.value(), "@Mara Lindqvist Lindqvist");
        assert_eq!(typist.outgoing().mentions[0].text, "Mara Lindqvist");
        typist.press(REDO);
        assert_eq!(typist.outgoing().mentions[0].text, "Mara");
    }

    #[gpui_kit::test]
    fn backspace_shortens_a_person_mention_one_word_at_a_time(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.load_proposal(
                    "Hi @Zoë M. Example",
                    &[teams_core::MentionInput::user("u1", "Zoë M. Example")],
                    Vec::new(),
                    window,
                    cx,
                )
            });
        });
        typist.press("end");
        for (key, name) in [
            ("backspace", "Zoë M."),
            ("backspace", "Zoë"),
            ("secondary-z", "Zoë M."),
            ("secondary-z", "Zoë M. Example"),
            (REDO, "Zoë M."),
            (REDO, "Zoë"),
        ] {
            typist.press(key);
            assert_eq!(typist.value(), format!("Hi @{name}"));
            let mentions = typist.outgoing().mentions;
            assert_eq!(mentions.len(), 1);
            assert_eq!(mentions[0].text, name);
            assert_eq!(
                mentions[0].target,
                teams_core::MentionInput::user("u1", name).target
            );
        }
    }

    #[gpui_kit::test]
    fn deleting_a_selection_past_a_mentions_edge_keeps_the_remaining_name(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        for (selection, value, name) in [
            (8..16, "Hi @Ada ", "Ada"),
            (8..20, "Hi @Ada you", "Ada"),
            (0..8, "@Example and you", "Example"),
            (0..4, "@Ada Example and you", "Ada Example"),
        ] {
            let text = if value == "Hi @Ada " {
                "Hi @Ada Example "
            } else {
                "Hi @Ada Example and you"
            };
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.load_proposal(
                        text,
                        &[teams_core::MentionInput::user("u1", "Ada Example")],
                        Vec::new(),
                        window,
                        cx,
                    );
                    composer.input.update(cx, |state, cx| {
                        state.set_selected_range(selection.clone(), cx);
                    });
                })
            });
            typist.press("delete");
            assert_eq!(typist.value(), value, "{selection:?}");
            let mentions = typist.outgoing().mentions;
            assert_eq!(mentions.len(), 1, "{selection:?}");
            assert_eq!(mentions[0].text, name);
        }
    }

    #[gpui_kit::test]
    fn backspace_shortens_then_removes_a_person_mention(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
            });
        });
        typist.type_text("Hi @Mara");
        typist.press("tab");
        let original = typist.outgoing();
        assert_eq!(typist.value(), "Hi @Mara Lindqvist ");

        typist.press("backspace");
        assert_eq!(typist.value(), "Hi @Mara");
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.mentions[0].target, original.mentions[0].target);
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(html, r#"<p>Hi <at id="0">Mara</at></p>"#);
        assert_eq!(placed.len(), 1);

        typist.press("backspace");
        assert_eq!(typist.value(), "Hi ");
        assert!(typist.outgoing().mentions.is_empty());
    }

    #[gpui_kit::test]
    fn a_loaded_proposal_keeps_its_mentions_images_and_the_reply(cx: &mut TestAppContext) {
        use crate::views::proposal_parts::{sample_entry, sample_png};

        let mut typist = typist(cx);
        let entry = sample_entry(
            "Thanks @Ada Example",
            &[("u1", "Ada Example")],
            &[sample_png(3, 0)],
        );
        let composer = typist.composer.clone();
        let reply = super::super::ReplyPreview {
            message_id: "m1".into(),
            author: "Bo".into(),
            excerpt: "question".into(),
        };
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                assert!(composer.add_reply(reply.clone(), cx));
            });
        });
        load(&mut typist, &entry);
        let tokens = image_tokens(&mut typist);
        assert_eq!(tokens.iter().filter(|(_, block)| *block).count(), 1);
        assert_eq!(tokens.len(), 2);
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.images.len(), 1);
        assert_eq!(outgoing.mentions.len(), 1);
        assert_eq!(outgoing.mentions[0].text, "Ada Example");
        assert_eq!(
            outgoing.mentions[0].target,
            teams_core::MentionInput::user("u1", "Ada Example").target
        );
        assert_eq!(outgoing.replies, [reply]);
        assert!(outgoing.html().starts_with("<p>Thanks @Ada Example"));
    }

    #[gpui_kit::test]
    fn a_message_quotes_up_to_five_others_in_the_order_they_were_added(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let reply = |index: usize| super::super::ReplyPreview {
            message_id: format!("m{index}"),
            author: "Bo".into(),
            excerpt: "question".into(),
        };
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                for index in 1..=5 {
                    assert!(composer.add_reply(reply(index), cx));
                }
                assert!(!composer.add_reply(reply(6), cx));
                assert!(composer.add_reply(reply(2), cx), "already quoted");
                composer.retain_replies(|id| id != "m3", cx);
                assert_eq!(composer.replies, [reply(1), reply(2), reply(4), reply(5)]);
            });
        });
    }

    #[gpui_kit::test]
    fn a_mention_at_the_start_of_a_line_is_placed_on_send(cx: &mut TestAppContext) {
        use crate::views::proposal_parts::sample_entry;

        let mut typist = typist(cx);
        let entry = sample_entry("Hi team\n\n@Ada\n\nthanks", &[], &[]);
        load(&mut typist, &entry);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.load_proposal(
                    "Hi team\n\n@Ada\n\nthanks",
                    &[teams_core::MentionInput::user("u1", "Ada")],
                    Vec::new(),
                    window,
                    cx,
                )
            });
        });
        let outgoing = typist.outgoing();
        let (_, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(placed.len(), 1, "{}", outgoing.html());
    }

    #[gpui_kit::test]
    fn a_text_only_proposal_keeps_a_running_upload(cx: &mut TestAppContext) {
        use crate::views::proposal_parts::sample_entry;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                let ids = composer.tray.add_pending(&["plan.pdf".to_owned()]);
                assert_eq!(ids.len(), 1);
            });
        });
        load(&mut typist, &sample_entry("just text", &[], &[]));
        let items = typist.cx.update(|cx| composer.read(cx).tray.items().len());
        assert_eq!(items, 1);
        assert_eq!(typist.value(), "just text");
    }

    #[gpui_kit::test]
    fn a_later_proposal_drops_pictures_from_the_previous_draft(cx: &mut TestAppContext) {
        use crate::views::proposal_parts::{sample_entry, sample_png};

        let mut typist = typist(cx);
        load(
            &mut typist,
            &sample_entry("first", &[], &[sample_png(3, 0)]),
        );
        assert_eq!(typist.outgoing().images.len(), 1);
        load(&mut typist, &sample_entry("second", &[], &[]));
        assert_eq!(typist.value(), "second");
        assert!(typist.outgoing().images.is_empty());
        assert_eq!(
            typist
                .cx
                .update(|cx| typist.composer.read(cx).tray.items().len()),
            0
        );
    }

    #[gpui_kit::test]
    fn loading_a_proposal_during_an_edit_does_not_restore_the_previous_draft(
        cx: &mut TestAppContext,
    ) {
        use crate::views::proposal_parts::sample_entry;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("previous draft", window, cx);
                let mut draft = composer.compose(cx);
                draft.edit = Some(super::super::EditPreview {
                    message_id: "m-edit".into(),
                    excerpt: "edited message".into(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.begin_edit(draft, window, cx);
                composer.set_text("edited message", window, cx);
            });
        });
        load(&mut typist, &sample_entry("proposal text", &[], &[]));
        assert_eq!(typist.value(), "proposal text");
        assert!(!typist.cx.update(|cx| composer.read(cx).is_editing()));
    }

    #[gpui_kit::test]
    fn images_deleted_from_the_text_make_room_for_the_files_of_a_proposal(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        for _ in 0..8 {
            paste_image(&mut typist, 2);
            typist.press("backspace");
        }
        let files: Vec<mcp::ProposalFile> = (1..=4)
            .map(|number| mcp::ProposalFile {
                name: format!("report-{number}.pdf"),
                path: None,
                bytes: std::sync::Arc::new(b"%PDF".to_vec()),
            })
            .collect();
        let composer = typist.composer.clone();
        let names: Vec<String> = typist.cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                assert!(composer.is_empty(cx));
                assert_eq!(composer.tray.items().len(), 8);
                composer.add_proposal_files(&files, cx);
                let items = composer.tray.items().iter();
                items.map(|item| item.name.clone()).collect()
            })
        });
        let expected: Vec<String> = files.into_iter().map(|file| file.name).collect();
        assert_eq!(names, expected);
    }

    #[gpui_kit::test]
    fn a_tray_full_of_files_has_no_room_for_a_proposal(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        paste_image(&mut typist, 2);
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                let names: Vec<String> = (1..=8).map(|n| format!("kept-{n}.pdf")).collect();
                composer.tray.add_pending(&names);
                // The picture is replaced by the proposal, so its place is free.
                assert!(composer.has_room_for_proposal(2, cx));
                assert!(!composer.has_room_for_proposal(3, cx));
                assert!(composer.tray.notice().is_some());
                assert_eq!(composer.tray.items().len(), 9);
            })
        });
    }

    #[gpui_kit::test]
    fn proposal_images_join_the_tray_and_big_ones_become_uploads_in_a_channel(
        cx: &mut TestAppContext,
    ) {
        use crate::views::attachment_tray::add_channel;
        use crate::views::proposal_parts::{sample_entry, sample_png};

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                add_channel(&composer.app.read(cx).store, "c1");
                composer.conversation_id = Some("c1".to_owned());
                composer.tray.add_pending(&["kept.pdf".to_owned()]);
            });
        });
        let entry = sample_entry(
            "pictures",
            &[],
            &[sample_png(2, 0), sample_png(2, 2 * 1024 * 1024)],
        );
        load(&mut typist, &entry);
        let (items, images) = typist.cx.update(|cx| {
            let composer = composer.read(cx);
            (composer.tray.items().len(), image_ids(composer))
        });
        assert_eq!(items, 3);
        assert_eq!(images, 1);
    }

    #[gpui_kit::test]
    fn typed_markdown_is_formatted_and_backspace_brings_it_back(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("a **bold**");
        assert_eq!(typist.value(), "a bold");
        assert_eq!(typist.draft().state(2..6, &MarkKind::Bold), FormatState::On);
        typist.press("backspace");
        assert_eq!(typist.value(), "a **bold**");
        assert!(typist.draft().marks().is_empty());
        let composer = typist.composer.clone();
        assert_eq!(
            typist
                .cx
                .update(|cx| composer.read(cx).input.read(cx).cursor()),
            10
        );
        typist.press("backspace");
        typist.type_text("* x");
        assert_eq!(typist.value(), "a bold x");
        assert_eq!(
            typist.draft().state(6..8, &MarkKind::Bold),
            FormatState::Off
        );
    }

    #[gpui_kit::test]
    fn typed_url_is_linked_and_backspace_takes_the_link_back(cx: &mut TestAppContext) {
        use teams_core::{Mark, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("see https://a.b ");
        assert_eq!(typist.value(), "see https://a.b ");
        assert_eq!(
            typist.draft().marks(),
            [Mark {
                range: 4..15,
                kind: MarkKind::Link("https://a.b".into())
            }]
        );
        typist.press("backspace");
        assert_eq!(typist.value(), "see https://a.b ");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn undo_takes_an_autolink_back(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("https://a.b ");
        assert_eq!(typist.draft().marks().len(), 1);
        typist.press("secondary-z");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn pasted_url_is_linked_and_undo_restores_the_raw_text(cx: &mut TestAppContext) {
        use teams_core::{Mark, MarkKind};

        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "x https://a.b y".to_owned(),
            ));
        typist.press("secondary-v");
        assert_eq!(typist.value(), "x https://a.b y");
        assert_eq!(
            typist.draft().marks(),
            [Mark {
                range: 2..13,
                kind: MarkKind::Link("https://a.b".into())
            }]
        );
        typist.press("secondary-z");
        assert_eq!(typist.value(), "x https://a.b y");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn pasted_windows_lines_link_their_urls(cx: &mut TestAppContext) {
        use teams_core::MarkKind;

        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "one https://a.b
two https://c.d"
                    .to_owned(),
            ));
        typist.press("secondary-v");
        assert_eq!(
            typist.value(),
            "one https://a.b
two https://c.d"
        );
        let links: Vec<_> = typist
            .draft()
            .marks()
            .iter()
            .filter_map(|mark| match &mark.kind {
                MarkKind::Link(url) => Some(url.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(links, ["https://a.b", "https://c.d"]);
    }

    #[gpui_kit::test]
    fn page_keys_scroll_the_messages_only_from_an_empty_composer(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::views::shortcuts::{
            ScrollMessagesPageDown, ScrollMessagesPageUp, ScrollMessagesToBottom,
            ScrollMessagesToTop,
        };

        let scrolled = Rc::new(RefCell::new(Vec::new()));
        let mut typist = typist(cx);
        typist.cx.update(|cx| {
            let log = scrolled.clone();
            cx.on_action(move |_: &ScrollMessagesPageUp, _| log.borrow_mut().push("pageup"));
            let log = scrolled.clone();
            cx.on_action(move |_: &ScrollMessagesPageDown, _| log.borrow_mut().push("pagedown"));
            let log = scrolled.clone();
            cx.on_action(move |_: &ScrollMessagesToTop, _| log.borrow_mut().push("home"));
            let log = scrolled.clone();
            cx.on_action(move |_: &ScrollMessagesToBottom, _| log.borrow_mut().push("end"));
        });

        typist.press("pageup pagedown home end");
        assert_eq!(*scrolled.borrow(), ["pageup", "pagedown", "home", "end"]);

        scrolled.borrow_mut().clear();
        typist.type_text("draft");
        typist.press("pageup pagedown home end home");
        typist.type_text("X");
        assert!(scrolled.borrow().is_empty());
        assert_eq!(typist.draft().text(), "Xdraft");
    }

    #[gpui_kit::test]
    fn plain_paste_replaces_the_link_editor_selection(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("docs");
        typist.press("secondary-a ctrl-k");
        typist.type_text("https://old");
        typist.press("shift-left shift-left shift-left");
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("example.org".into()));
        typist.press("ctrl-shift-v");
        assert_eq!(typist.value(), "docs");
        typist.press("enter");
        assert_eq!(
            typist.draft().link_in(0..4).as_deref(),
            Some("https://example.org")
        );
    }

    #[gpui_kit::test]
    fn the_code_block_shortcut_leaves_the_link_editor_draft_alone(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("docs");
        let draft = typist.draft();
        typist.press("secondary-a ctrl-k ctrl-shift-b");
        assert_eq!(typist.draft(), draft);
    }

    #[gpui_kit::test]
    fn the_link_editor_changes_and_removes_an_autolink(cx: &mut TestAppContext) {
        use teams_core::{Mark, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("https://a.b x");
        typist.press("home");
        typist.press("shift-right ".repeat(11).trim_end());
        typist.press("ctrl-k");
        typist.type_text("other.de");
        typist.press("enter");
        assert_eq!(
            typist.draft().marks(),
            [Mark {
                range: 0..11,
                kind: MarkKind::Link("https://other.de".into())
            }]
        );
        typist.press("ctrl-k backspace enter");
        assert!(typist.draft().marks().is_empty());
        assert_eq!(typist.value(), "https://a.b x");
    }

    #[gpui_kit::test]
    fn a_new_link_shows_the_text_typed_for_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("see ");
        typist.press("ctrl-k");
        typist.type_text("https://a.b");
        typist.press("shift-tab");
        typist.type_text("the docs");
        typist.press("enter");
        typist.type_text(" now");
        assert_eq!(
            typist.outgoing().html(),
            "<p>see <a href=\"https://a.b\">the docs</a> now</p>"
        );
    }

    #[gpui_kit::test]
    fn a_new_link_without_a_text_shows_its_address(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("see ");
        typist.press("ctrl-k");
        typist.type_text("https://a.b");
        typist.press("enter");
        assert_eq!(typist.value(), "see https://a.b");
    }

    #[gpui_kit::test]
    fn a_link_text_without_an_address_keeps_the_editor_open(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("see ");
        let composer = typist.composer.clone();
        for open in ["ctrl-k shift-tab", "escape secondary-a ctrl-k shift-tab"] {
            typist.press(open);
            typist.type_text("docs");
            typist.press("enter");
            assert!(typist.cx.update(|cx| {
                composer
                    .read(cx)
                    .link_editor
                    .as_ref()
                    .is_some_and(|editor| editor.refused)
            }));
            assert_eq!(typist.value(), "see ");
        }
    }

    #[gpui_kit::test]
    fn ctrl_k_in_a_link_edits_the_whole_link(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("docs");
        typist.press("secondary-a ctrl-k");
        typist.type_text("https://a.b");
        typist.press("enter home right ctrl-k escape");
        let input = typist
            .composer
            .read_with(typist.cx, |composer, _| composer.input.clone());
        let selection =
            |typist: &mut Typist| input.read_with(typist.cx, |state, _| state.selected_range());
        assert_eq!(selection(&mut typist), 1..1);

        typist.press("ctrl-k shift-tab");
        typist.type_text("notes");
        typist.press("tab");
        typist.type_text("https://c.d");
        typist.press("enter");
        assert_eq!(
            typist.outgoing().html(),
            "<p><a href=\"https://c.d\">notes</a></p>"
        );
        typist.press("secondary-z");
        assert_eq!(
            typist.outgoing().html(),
            "<p><a href=\"https://a.b\">docs</a></p>"
        );
    }

    #[gpui_kit::test]
    fn the_link_editor_follows_a_list_marker_set_while_it_is_open(cx: &mut TestAppContext) {
        use super::super::FormatButton;

        for (text, keys) in [
            ("docs", "secondary-a ctrl-k"),
            ("go now", "home shift-right shift-right ctrl-k"),
        ] {
            let mut typist = typist(cx);
            typist.type_text(text);
            typist.press(keys);
            typist.type_text("https://a.b");
            let composer = typist.composer.clone();
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.press_format(FormatButton::Bulleted, window, cx)
                })
            });
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| composer.apply_link(window, cx))
            });
            assert_eq!(typist.value(), format!("• {text}"));
            let linked = text.split(' ').next().unwrap();
            assert_eq!(
                typist.draft().link_around(&(5..5)),
                Some((4..4 + linked.len(), "https://a.b"))
            );
        }
    }

    #[gpui_kit::test]
    fn the_link_editor_opens_while_an_ime_composes(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler as _;

        let mut typist = typist(cx);
        typist.type_text("see ");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            let input = composer.read(cx).input.clone();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "か", None, window, cx)
            });
            composer.update(cx, |composer, cx| composer.open_link_editor(window, cx));
        });
        assert!(composer.read_with(typist.cx, |composer, _| composer.link_editor.is_some()));
        assert_eq!(typist.draft().text(), "see か");
    }

    #[gpui_kit::test]
    fn a_selection_inside_a_link_edits_the_whole_link(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("the docs");
        typist.press("secondary-a ctrl-k");
        typist.type_text("https://a.b");
        typist.press("enter end shift-left shift-left ctrl-k");
        typist.type_text("https://c.d");
        typist.press("enter");
        assert_eq!(
            typist.outgoing().html(),
            "<p><a href=\"https://c.d\">the docs</a></p>"
        );
    }

    #[gpui_kit::test]
    fn the_link_text_leaves_the_list_marker_and_other_lines_out(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("- docs");
        typist.press("secondary-a ctrl-k");
        let composer = typist.composer.clone();
        let text = |typist: &mut Typist| {
            typist.cx.update(|cx| {
                let editor = composer.read(cx).link_editor.as_ref().unwrap();
                editor
                    .text
                    .as_ref()
                    .map(|text| text.read(cx).value().to_string())
            })
        };
        assert_eq!(text(&mut typist).as_deref(), Some("docs"));
        typist.press("escape end enter");
        typist.type_text("more");
        typist.press("secondary-a ctrl-k");
        assert_eq!(text(&mut typist), None);
        typist.type_text("https://a.b");
        typist.press("enter");
        assert_eq!(typist.value(), "• docs\n• more");
        assert_eq!(typist.draft().marks().len(), 2);
    }

    #[gpui_kit::test]
    fn the_menu_of_a_link_opens_edits_and_removes_it(cx: &mut TestAppContext) {
        use super::super::toolbar::{EditDraftLink, OpenDraftLink, RemoveDraftLink};
        use gpui_kit::component::native_menu::NativeMenu;

        let mut typist = typist(cx);
        typist.type_text("docs");
        typist.press("secondary-a ctrl-k");
        typist.type_text("https://a.b");
        typist.press("enter home right");
        let url = "https://a.b".to_owned();
        typist.act(|window, cx| window.dispatch_action(Box::new(OpenDraftLink { url }), cx));
        assert!(
            typist
                .cx
                .opened_url()
                .is_some_and(|url| url.starts_with("https://a.b"))
        );
        typist.act(|window, cx| window.dispatch_action(Box::new(EditDraftLink), cx));
        let composer = typist.composer.clone();
        assert!(composer.read_with(typist.cx, |composer, _| composer.link_editor.is_some()));
        typist.press("escape");
        composer.read_with(typist.cx, |composer, _| {
            let shown = |target| {
                !composer
                    .link_menu(NativeMenu::new(), &target, true)
                    .is_empty()
            };
            assert!(shown(1..1) && shown(1..3) && shown(4..4));
        });
        typist.act(|window, cx| window.dispatch_action(Box::new(RemoveDraftLink), cx));
        composer.read_with(typist.cx, |composer, _| {
            assert!(
                composer
                    .link_menu(NativeMenu::new(), &(1..1), true)
                    .is_empty()
            );
        });
        assert!(typist.draft().marks().is_empty());
        assert_eq!(typist.value(), "docs");
    }

    #[gpui_kit::test]
    fn enter_in_a_list_links_the_url_before_the_cursor(cx: &mut TestAppContext) {
        use teams_core::{Mark, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("- https://a.b");
        typist.press("enter");
        assert_eq!(typist.value(), "• https://a.b\n• ");
        assert_eq!(
            typist.draft().marks(),
            [Mark {
                range: 4..15,
                kind: MarkKind::Link("https://a.b".into())
            }]
        );
    }

    #[gpui_kit::test]
    fn a_url_only_paste_links_without_the_paste_hint(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "x https://a.b y".to_owned(),
            ));
        typist.press("secondary-v");
        assert_eq!(typist.draft().marks().len(), 1);
        let composer = typist.composer.clone();
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).paste_hint.is_none())
        );
        typist.press("secondary-z");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn enter_continues_a_list_instead_of_sending(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("1. one");
        typist.press("enter");
        typist.type_text("two");
        assert_eq!(typist.value(), "1. one\n2. two");
        typist.press("enter enter");
        assert_eq!(typist.value(), "1. one\n2. two\n");
        typist.type_text("after");
        typist.press("enter");
        assert_eq!(typist.value(), "");
    }

    #[gpui_kit::test]
    fn send_shortcut_submits_lists_in_the_expanded_composer(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc};

        use super::super::ComposerEvent;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let submitted = Rc::new(RefCell::new(Vec::new()));
        let seen = submitted.clone();
        typist.act(|_, cx| {
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::Submit(outgoing) = event {
                    seen.borrow_mut().push(outgoing.html());
                }
            })
            .detach();
        });
        typist.press("secondary-shift-x");
        assert!(format_bar_open(&mut typist));
        for (first_item, tag) in [("- one", "ul"), ("1. one", "ol")] {
            typist.type_text(first_item);
            typist.press("enter");
            typist.type_text("two");
            typist.press("secondary-enter");
            assert_eq!(
                submitted.borrow_mut().pop(),
                Some(format!("<{tag}><li>one</li><li>two</li></{tag}>"))
            );
            assert_eq!(typist.value(), "");
        }
    }

    #[gpui_kit::test]
    fn tab_nests_a_list_item(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("- a");
        typist.press("enter tab");
        typist.type_text("b");
        assert_eq!(typist.value(), "• a\n◦ b");
        typist.press("shift-tab");
        assert_eq!(typist.value(), "• a\n• b");
    }

    #[gpui_kit::test]
    fn ctrl_b_toggles_bold_on_a_selection_and_for_the_next_text(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("shift-left shift-left ctrl-b");
        assert_eq!(typist.draft().state(3..5, &MarkKind::Bold), FormatState::On);
        assert_eq!(
            typist.draft().state(0..5, &MarkKind::Bold),
            FormatState::Mixed
        );
        typist.press("ctrl-b");
        assert!(typist.draft().marks().is_empty());
        typist.press("end ctrl-i");
        typist.type_text("!");
        assert_eq!(typist.outgoing().html(), "<p>hello<i>!</i></p>");
    }

    #[gpui_kit::test]
    fn script_shortcuts_exclude_each_other_and_send_teams_html(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("x2");
        typist.press("shift-left ctrl-shift-=");
        assert_eq!(typist.outgoing().html(), "<p>x<sup>2</sup></p>");
        typist.press("ctrl-=");
        assert_eq!(typist.outgoing().html(), "<p>x<sub>2</sub></p>");
    }

    #[gpui_kit::test]
    fn the_toolbar_state_follows_the_selection(cx: &mut TestAppContext) {
        use teams_core::FormatState;

        use super::super::FormatButton;

        let mut typist = typist(cx);
        typist.type_text("big small");
        typist.press("shift-left shift-left shift-left shift-left shift-left");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.press_format(FormatButton::SizeSmall, window, cx)
            })
        });
        let states = |typist: &mut Typist<'_>, range: std::ops::Range<usize>| {
            let composer = typist.composer.clone();
            typist.cx.update(|cx| {
                let composer = composer.read(cx);
                [
                    FormatButton::SizeSmall,
                    FormatButton::SizeNormal,
                    FormatButton::SizeLarge,
                ]
                .map(|button| composer.format_state(button, &range))
            })
        };
        assert_eq!(
            states(&mut typist, 4..9),
            [FormatState::On, FormatState::Off, FormatState::Off]
        );
        assert_eq!(
            states(&mut typist, 0..9),
            [FormatState::Mixed, FormatState::Off, FormatState::Off]
        );
        assert_eq!(
            states(&mut typist, 0..3),
            [FormatState::Off, FormatState::On, FormatState::Off]
        );
        assert_eq!(
            typist.outgoing().html(),
            "<p>big <span style=\"font-size:xx-small;\">small</span></p>"
        );
    }

    #[gpui_kit::test]
    fn pasted_markdown_converts_and_undo_restores_the_raw_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "**hi** there".to_owned(),
            ));
        typist.press("secondary-v");
        assert_eq!(typist.value(), "hi there");
        let composer = typist.composer.clone();
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).paste_hint.is_some())
        );
        typist.press("secondary-z");
        assert_eq!(typist.value(), "**hi** there");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn pasted_tab_separated_text_stays_text_like_in_teams(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let pasted = "x := 1\t// one\ny := 2\t// two";
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(pasted.to_owned()));
        typist.press("secondary-v");
        assert_eq!(typist.value(), pasted);
        assert!(
            typist
                .draft()
                .lines()
                .iter()
                .all(|kind| *kind == teams_core::LineKind::Text)
        );
    }

    #[gpui_kit::test]
    fn copy_and_paste_keeps_a_link_only_with_its_clipboard_metadata(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("Minutes");
        typist.press("secondary-a ctrl-k");
        typist.type_text("https://example.org/old");
        typist.press("enter secondary-a secondary-c backspace secondary-v");
        assert_eq!(
            typist.draft().link_in(0..7).as_deref(),
            Some("https://example.org/old")
        );

        typist.press("secondary-a backspace");
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("Minutes".into()));
        typist.press("secondary-v");
        assert_eq!(typist.value(), "Minutes");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn copy_and_paste_inside_the_composer_keeps_formatting(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("`code` ");
        typist.press("secondary-a secondary-c end secondary-v");
        assert_eq!(typist.value(), "code code ");
        assert_eq!(typist.draft().state(5..9, &MarkKind::Code), FormatState::On);
    }

    #[gpui_kit::test]
    fn undo_brings_the_formatting_back_with_the_text(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("~~old~~");
        typist.press("secondary-a");
        typist.type_text("new");
        typist.press("secondary-z secondary-z");
        assert_eq!(typist.value(), "old");
        assert_eq!(
            typist.draft().state(0..3, &MarkKind::Strike),
            FormatState::On
        );
    }

    #[gpui_kit::test]
    fn ctrl_k_turns_the_selection_into_a_link(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("see docs");
        typist.press("shift-left shift-left shift-left shift-left ctrl-k");
        let composer = typist.composer.clone();
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).link_editor.is_some())
        );
        typist.type_text("example.com");
        typist.press("enter");
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).link_editor.is_none())
        );
        assert_eq!(
            typist.outgoing().html(),
            "<p>see <a href=\"https://example.com\">docs</a></p>"
        );
    }

    #[gpui_kit::test]
    fn an_address_pasted_over_a_selected_text_becomes_its_link(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("see docs");
        typist.press("shift-left shift-left shift-left shift-left");
        let copy = |typist: &mut Typist<'_>, text: &str| {
            typist
                .cx
                .write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_owned()));
        };
        copy(&mut typist, " https://example.com/a\n");
        typist.press("secondary-v");
        assert_eq!(
            typist.outgoing().html(),
            "<p>see <a href=\"https://example.com/a\">docs</a></p>"
        );
        typist.press("secondary-z");
        assert_eq!(typist.outgoing().html(), "<p>see docs</p>");
        typist.press("end shift-left shift-left shift-left shift-left secondary-v");

        copy(&mut typist, "https://example.com/b");
        typist.press("end shift-left secondary-v");
        assert_eq!(
            typist.outgoing().html(),
            "<p>see <a href=\"https://example.com/b\">docs</a></p>",
            "a part of a link changes the whole link"
        );

        copy(&mut typist, "two https://example.com/c");
        typist.press("secondary-a secondary-v");
        assert_eq!(typist.value(), "two https://example.com/c");
        copy(&mut typist, "https://example.com/d");
        typist.press("secondary-a secondary-shift-v");
        assert_eq!(typist.value(), "https://example.com/d");
        copy(&mut typist, "https://example.com/e");
        typist.press("secondary-a secondary-v");
        assert_eq!(typist.value(), "https://example.com/e");
    }

    #[gpui_kit::test]
    fn undo_takes_back_bold_before_the_typing_and_redo_restores_it(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("shift-left shift-left ctrl-b");
        typist.press("secondary-z");
        assert_eq!(typist.value(), "hello");
        assert!(typist.draft().marks().is_empty());
        typist.press(REDO);
        assert_eq!(typist.draft().state(3..5, &MarkKind::Bold), FormatState::On);
    }

    #[gpui_kit::test]
    fn undo_after_typing_undoes_the_typing_not_an_older_bold(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("shift-left shift-left ctrl-b end");
        typist.type_text(" x");
        typist.press("backspace backspace");
        assert_eq!(typist.value(), "hello");
        typist.press("secondary-z");
        assert_ne!(typist.value(), "hello");
        assert_eq!(typist.draft().state(3..5, &MarkKind::Bold), FormatState::On);
    }

    #[gpui_kit::test]
    fn backspace_after_a_fence_gives_it_back_for_a_language(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        assert_eq!(typist.draft().lines(), [teams_core::LineKind::Code(None)]);
        typist.press("backspace");
        assert_eq!(typist.value(), "```");
        typist.type_text("py");
        typist.press("enter");
        assert_eq!(
            typist.draft().lines(),
            [teams_core::LineKind::Code(Some("python".into()))]
        );
    }

    #[gpui_kit::test]
    fn the_language_picker_in_the_header_sets_the_whole_code_block(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        use super::super::code_language::{CODE_LANGUAGE_ROW_TAG, CODE_LANGUAGE_TAG};

        let mut typist = typist(cx);
        typist.type_text("x");
        typist.press("shift-enter");
        typist.type_text("```");
        typist.type_text("a");
        typist.press("enter");
        typist.type_text("b");
        let composer = typist.composer.clone();
        let handle = typist.handle;
        let mut visual = VisualTestContext::from_window(handle, typist.cx);
        visual.update(|window, cx| window.render_frame(cx));
        let header = visual
            .debug_bounds(CODE_LANGUAGE_TAG)
            .expect("a header on the block");
        visual.simulate_click(header.center(), Default::default());
        visual.run_until_parked();
        assert_eq!(
            composer.read_with(&visual, |composer, _| composer.code_language_menu),
            Some(1)
        );
        visual.update(|window, cx| window.render_frame(cx));
        let row = visual
            .debug_bounds(Box::leak(
                format!("{CODE_LANGUAGE_ROW_TAG}dart").into_boxed_str(),
            ))
            .expect("Dart in the open menu");
        visual.simulate_click(row.center(), Default::default());
        visual.run_until_parked();
        let draft = composer.read_with(&visual, |composer, _| composer.draft.clone());
        let dart = teams_core::LineKind::Code(Some("dart".into()));
        assert_eq!(
            draft.lines(),
            [teams_core::LineKind::Text, dart.clone(), dart]
        );
        assert_eq!(
            draft.to_html(),
            "<p>x</p><pre class=\"language-dart skipProofing\" spellcheck=\"false\"><code>a<br>b</code></pre>"
        );
    }

    #[gpui_kit::test]
    fn code_typed_after_picking_a_language_is_highlighted(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.choose_code_language(0, "python", window, cx)
            })
        });
        typist.type_text("def f():");
        typist.press("enter");
        typist.type_text("class A: pass");
        let draft = typist.draft();
        assert_eq!(
            draft.lines()[1],
            teams_core::LineKind::Code(Some("python".into()))
        );
        let style = super::super::draft_style(&draft, "Mono".into());
        let words: Vec<_> = style
            .text
            .iter()
            .map(|decoration| &draft.text()[decoration.range.clone()])
            .collect();
        for keyword in ["def", "class", "pass"] {
            assert!(words.contains(&keyword), "{keyword} in {words:?}");
        }
    }

    #[gpui_kit::test]
    fn copied_code_leaves_its_header_behind_and_escape_closes_the_picker(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("x");
        typist.press("shift-enter");
        typist.type_text("```");
        typist.type_text("a");
        let composer = typist.composer.clone();
        let (input, end) = typist.cx.update(|cx| {
            let composer = composer.read(cx);
            (composer.input.clone(), composer.draft.text().len())
        });
        typist.act(|_, cx| {
            input.update(cx, |state, cx| state.set_selected_range(0..end, cx));
            composer.update(cx, |composer, cx| {
                composer.copy_selection(cx);
                composer.code_language_menu = Some(1);
            })
        });
        let copied = typist.cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("x\na"));
        typist.press("escape");
        assert_eq!(
            typist.cx.update(|cx| composer.read(cx).code_language_menu),
            None
        );
    }

    #[gpui_kit::test]
    fn delete_at_a_code_line_end_joins_without_padding(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text("a");
        typist.press("enter");
        typist.type_text("b");
        typist.press("up end delete");
        assert_eq!(
            typist.outgoing().draft.to_html(),
            "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>ab</code></pre>"
        );
    }

    #[gpui_kit::test]
    fn copied_code_has_no_padding_in_the_plain_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text("  x");
        typist.press("secondary-a secondary-c");
        let text = typist.cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(text.as_deref(), Some("  x"));
    }

    #[gpui_kit::test]
    fn a_refused_link_keeps_the_field_open_and_says_why(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("docs");
        typist.press("secondary-a ctrl-k");
        typist.type_text("javascript:alert(1)");
        typist.press("enter");
        let composer = typist.composer.clone();
        assert!(typist.cx.update(|cx| {
            composer
                .read(cx)
                .link_editor
                .as_ref()
                .is_some_and(|editor| editor.refused)
        }));
        assert!(typist.draft().marks().is_empty());
        typist.type_text("x");
        assert!(typist.cx.update(|cx| {
            composer
                .read(cx)
                .link_editor
                .as_ref()
                .is_some_and(|editor| !editor.refused)
        }));
    }

    #[gpui_kit::test]
    fn undo_takes_back_a_list_toggle_then_the_bold_before_it(cx: &mut TestAppContext) {
        use teams_core::{FormatState, LineKind, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("secondary-a ctrl-b");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.press_format(super::super::FormatButton::Bulleted, window, cx)
            })
        });
        assert_eq!(typist.value(), "• hello");
        typist.press("secondary-z");
        assert_eq!(typist.value(), "hello");
        assert_eq!(typist.draft().state(0..5, &MarkKind::Bold), FormatState::On);
        typist.press("secondary-z");
        assert!(typist.draft().marks().is_empty());
        assert_eq!(typist.draft().lines(), [LineKind::Text]);
    }

    #[gpui_kit::test]
    fn redo_brings_back_typing_and_bold_in_order(cx: &mut TestAppContext) {
        use teams_core::{FormatState, MarkKind};

        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("secondary-a ctrl-b secondary-z secondary-z");
        assert_eq!(typist.value(), "");
        typist.press(REDO);
        assert_eq!(typist.value(), "hello");
        assert!(typist.draft().marks().is_empty());
        typist.press(REDO);
        assert_eq!(typist.draft().state(0..5, &MarkKind::Bold), FormatState::On);
    }

    fn cursor(typist: &mut Typist<'_>) -> usize {
        let composer = typist.composer.clone();
        typist
            .cx
            .update(|cx| composer.read(cx).input.read(cx).cursor())
    }

    #[gpui_kit::test]
    fn typing_elsewhere_is_its_own_undo_step_and_undo_puts_the_caret_there(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        typist.type_text("hello");
        typist.press("home");
        typist.type_text("X");
        typist.press("end secondary-z");
        assert_eq!(typist.value(), "hello");
        assert_eq!(cursor(&mut typist), 0);
        typist.press(REDO);
        assert_eq!(typist.value(), "Xhello");
        assert_eq!(cursor(&mut typist), 1);
    }

    #[gpui_kit::test]
    fn undo_keeps_the_scroll_position(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        for line in 0..14 {
            typist.type_text(&format!("line {line}"));
            typist.press("shift-enter");
        }
        typist.type_text("end");
        let composer = typist.composer.clone();
        let scroll = |typist: &mut Typist<'_>| {
            typist
                .cx
                .update(|cx| composer.read(cx).input.read(cx).scroll_offset().y)
        };
        typist.act(|window, cx| window.render_frame(cx));
        let before = scroll(&mut typist);
        assert!(before < gpui_kit::px(0.));
        typist.press("secondary-z");
        typist.act(|window, cx| window.render_frame(cx));
        assert_eq!(scroll(&mut typist), before);
    }

    #[gpui_kit::test]
    fn a_smiley_taken_back_with_undo_is_sent_as_typed(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("ok :) ");
        assert!(typist.value().contains('🙂'));
        typist.press("secondary-z");
        assert_eq!(typist.value(), "ok :) ");
        assert_eq!(typist.outgoing().text(), "ok :)");
    }

    #[gpui_kit::test]
    fn an_undo_with_nothing_to_undo_leaves_conversions_working(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.press("secondary-z");
        typist.type_text("**a**");
        assert_eq!(typist.value(), "a");
    }

    #[gpui_kit::test]
    fn code_blocks_take_markdown_and_smileys_literally(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text(":) :team-wave: ");
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("**x**".to_owned()));
        typist.press("secondary-v");
        assert_eq!(
            typist.value(),
            format!("{}:) :team-wave: **x**", teams_core::CODE_HEADER_MARK)
        );
        let composer = typist.composer.clone();
        assert!(
            typist
                .cx
                .update(|cx| composer.read(cx).paste_hint.is_none())
        );
        let outgoing = typist.outgoing();
        assert_eq!(
            outgoing.draft.to_html(),
            "<pre class=\"language-plaintext skipProofing\" spellcheck=\"false\"><code>:) :team-wave: **x**</code></pre>"
        );
    }

    #[gpui_kit::test]
    fn quotes_continue_on_shift_enter_and_send_as_blockquote(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(">quoted");
        typist.press("shift-enter");
        typist.type_text("more");
        let outgoing = typist.outgoing();
        assert_eq!(
            outgoing.html(),
            "<blockquote><p>quoted</p><p>more</p></blockquote>"
        );
        assert_eq!(outgoing.text(), "quoted\nmore");
    }

    #[gpui_kit::test]
    fn enter_in_a_quote_adds_a_line_and_enter_on_the_empty_one_leaves_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(">quoted");
        typist.press("enter");
        typist.type_text("more");
        typist.press("enter enter");
        typist.type_text("after");
        assert_eq!(typist.value(), "quoted\nmore\nafter");
        assert_eq!(
            typist.outgoing().html(),
            "<blockquote><p>quoted</p><p>more</p></blockquote><p>after</p>"
        );
    }

    #[gpui_kit::test]
    fn enter_on_an_empty_quote_line_leaves_it_with_the_format_bar_open(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.press("ctrl-shift-x");
        typist.type_text(">quoted");
        typist.press("enter enter");
        typist.type_text("after");
        assert_eq!(
            typist.outgoing().html(),
            "<blockquote><p>quoted</p></blockquote><p>after</p>"
        );
    }

    #[gpui_kit::test]
    fn down_at_the_end_of_a_quote_leaves_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(">quoted");
        typist.press("down");
        typist.type_text("after");
        assert_eq!(
            typist.outgoing().html(),
            "<blockquote><p>quoted</p></blockquote><p>after</p>"
        );
    }

    #[gpui_kit::test]
    fn only_right_leaves_a_quote_at_the_end_of_english_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text(">quoted");
        typist.press("left");
        typist.press("right");
        typist.type_text("!");
        typist.press("right");
        typist.type_text("after");
        assert_eq!(
            typist.outgoing().html(),
            "<blockquote><p>quoted!</p></blockquote><p>after</p>"
        );
    }

    fn insert_table(typist: &mut Typist<'_>, rows: usize, columns: usize) {
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.insert_table(rows, columns, window, cx)
            });
            window.render_frame(cx);
        });
    }

    #[gpui_kit::test]
    fn the_first_word_of_an_ime_counts_before_it_is_committed(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler as _;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let started = |typist: &Typist<'_>| {
            let composer = composer.clone();
            typist
                .cx
                .read(|cx| composer.read(cx).has_uncommitted_start(cx))
        };
        assert!(!started(&typist));
        typist.act(|window, cx| {
            let input = composer.read(cx).input.clone();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ka", None, window, cx)
            });
        });
        assert!(started(&typist));
        typist.press("backspace");
        typist.press("backspace");
        assert!(!started(&typist));
    }

    #[gpui_kit::test]
    fn ime_text_in_a_table_cell_counts_as_composing(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler as _;

        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 1);
        let composer = typist.composer.clone();
        let composing = |typist: &mut Typist<'_>| {
            let composer = composer.clone();
            typist
                .cx
                .update_window(typist.handle, |_, window, cx| {
                    composer.update(cx, |composer, cx| composer.is_composing(window, cx))
                })
                .unwrap()
        };
        assert!(!composing(&mut typist));
        let cell = typist
            .cx
            .update_window(typist.handle, |_, window, cx| {
                composer.read(cx).focused_cell_input(window, cx)
            })
            .unwrap()
            .expect("the new table's cell has the keyboard");
        typist.act(|window, cx| {
            cell.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ka", None, window, cx)
            });
        });
        assert!(composing(&mut typist));
        typist.act(|window, cx| cell.update(cx, |state, cx| state.unmark_text(window, cx)));
        assert!(!composing(&mut typist));
    }

    #[gpui_kit::test]
    fn the_mention_picker_filters_while_an_ime_composes(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler as _;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".to_owned())
            })
        });
        let mark = |typist: &mut Typist<'_>, text: &str| {
            let input = typist.cx.update(|cx| composer.read(cx).input.clone());
            typist.act(|window, cx| {
                input.update(cx, |state, cx| {
                    state.replace_and_mark_text_in_range(None, text, None, window, cx)
                })
            });
        };
        let names = |typist: &mut Typist<'_>| -> Vec<String> {
            typist.cx.update(|cx| {
                let popup = composer.read(cx).popup.as_ref().expect("an open picker");
                popup
                    .candidates
                    .iter()
                    .map(|candidate| candidate.display_name().to_owned())
                    .collect()
            })
        };

        typist.type_text("@");
        let everybody = names(&mut typist);
        assert!(everybody.len() > 1);
        mark(&mut typist, "m");
        mark(&mut typist, "ma");
        assert_eq!(names(&mut typist), ["Mara Lindqvist", "Everyone"]);
        mark(&mut typist, "");
        assert_eq!(names(&mut typist), everybody);

        mark(&mut typist, "ma");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.accept_mention(window, cx))
        });
        assert_eq!(typist.value(), "@Mara Lindqvist ");
        assert_eq!(typist.draft().text(), "@Mara Lindqvist ");
        assert_eq!(typist.outgoing().mentions.len(), 1);

        mark(&mut typist, "＠ma");
        assert_eq!(names(&mut typist), ["Mara Lindqvist", "Everyone"]);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.accept_mention(window, cx))
        });
        assert_eq!(typist.value(), "@Mara Lindqvist @Mara Lindqvist ");
    }

    #[gpui_kit::test]
    fn someone_who_is_not_in_the_chat_is_not_listed(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, _| {
                crate::demo::seed(&state.store);
                state.directory.me = crate::data::me(&state.store);
                state.sidebar.chats = ["demo-chat-mara", "demo-chat-release"]
                    .iter()
                    .filter_map(|id| state.store.chat(id).unwrap())
                    .collect();
            });
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-mara".into())
            });
        });
        for chat in ["demo-chat-mara", "demo-chat-release"] {
            for (typed, listed) in [("ask @mara", true), ("ask @tobias", false)] {
                typist.act(|_, cx| {
                    composer.update(cx, |composer, _| {
                        composer.conversation_id = Some(chat.into())
                    })
                });
                typist.type_text(typed);
                let people = typist.cx.update(|cx| {
                    let popup = composer.read(cx).popup.as_ref().expect("an open picker");
                    let is_person = |row: &&teams_core::MentionCandidate| {
                        matches!(row, teams_core::MentionCandidate::Person(_))
                    };
                    popup.candidates.iter().filter(is_person).count()
                });
                assert_eq!(people, usize::from(listed), "{chat} {typed}");
                typist.press("secondary-a backspace");
            }
        }
    }

    #[gpui_kit::test]
    fn sharing_contact_info_names_people_without_mentioning_them(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("demo-chat-mara".into());
                composer.app.update(cx, |state, _| {
                    crate::demo::seed(&state.store);
                    state.directory.me = crate::data::me(&state.store);
                })
            })
        });
        typist.type_text("ask @zzz");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let popup = composer.popup.as_mut().expect("an open picker");
                assert_eq!(popup.actions(), [super::super::MentionAction::ShareContact]);
                assert_eq!(popup.highlighted, None, "Enter still sends");
                popup.highlighted = Some(popup.candidates.len());
                composer.accept_mention(window, cx);
            });
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
            composer.update(cx, |composer, cx| {
                let pick = |id: &str, name: &str| crate::views::new_chat::Pick {
                    user_id: id.into(),
                    name: name.into(),
                    mail: None,
                    aliases: Vec::new(),
                    organization: None,
                };
                let picks = [pick("ada", "Ada Example"), pick("bo", "Bo Sample")];
                composer.insert_contacts(4..8, &picks, window, cx);
            });
        });
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.text(), "ask @Ada Example @Bo Sample");
        let targets: Vec<_> = outgoing.mentions.iter().map(|it| &it.target).collect();
        let contact = |id: &str| teams_core::MentionTarget::Contact { user_id: id.into() };
        assert_eq!(targets, [&contact("ada"), &contact("bo")]);
        let content =
            teams_core::compose_content(&outgoing.html(), &outgoing.mentions, Default::default())
                .unwrap();
        assert!(!content.html.contains('@'), "{}", content.html);
        assert!(
            content.properties["mentions"]
                .as_str()
                .unwrap()
                .contains("share-contact")
        );
    }

    #[gpui_kit::test]
    fn the_mention_picker_offers_to_add_someone_to_a_group_chat(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, _| {
                crate::demo::seed(&state.store);
                state.directory.me = crate::data::me(&state.store);
                state.sidebar.chats = ["demo-chat-mara", "demo-chat-release"]
                    .iter()
                    .filter_map(|id| state.store.chat(id).unwrap())
                    .collect();
            })
        });
        let open_in = |typist: &mut Typist<'_>, chat_id: &str, text: &str| {
            typist.act(|_, cx| {
                composer.update(cx, |composer, _| {
                    composer.close_popup();
                    composer.conversation_id = Some(chat_id.to_owned())
                })
            });
            typist.type_text(text);
        };
        let popup = |typist: &mut Typist<'_>| {
            typist.cx.update(|cx| {
                let popup = composer.read(cx).popup.as_ref().expect("an open picker");
                (popup.candidates.len(), popup.add_someone, popup.highlighted)
            })
        };
        let dialog_open = |typist: &mut Typist<'_>| {
            let mut open = false;
            typist.act(|window, cx| open = window.has_active_dialog(cx));
            open
        };

        open_in(&mut typist, "demo-chat-mara", "@");
        assert!(!popup(&mut typist).1, "a 1:1 chat has no such row");

        typist.act(|window, cx| {
            let input = composer.read(cx).input.clone();
            input.update(cx, |state, cx| state.set_value("", window, cx))
        });
        open_in(&mut typist, "demo-chat-release", "@");
        // Four members and Everyone; the fifth person of the demo is not in this chat.
        assert_eq!(popup(&mut typist), (5, true, Some(0)));
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.app.update(cx, |state, _| state.mode.demo = false)
            })
        });
        typist.type_text("every");
        assert_eq!(
            popup(&mut typist),
            (1, true, None),
            "people the text rules out go before the lookup answers, Everyone is not picked"
        );
        typist.act(|window, cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, _| state.mode.demo = true);
            let input = composer.read(cx).input.clone();
            input.update(cx, |state, cx| state.set_value("", window, cx))
        });

        open_in(&mut typist, "demo-chat-release", "@zzz");
        assert_eq!(popup(&mut typist), (1, true, None), "Everyone only");
        let takes_enter = typist
            .cx
            .update(|cx| composer.read(cx).popup_row_is_highlighted());
        assert!(!takes_enter, "Enter sends while nobody matches");

        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.accept_mention(window, cx))
        });
        assert!(!dialog_open(&mut typist));

        open_in(&mut typist, "demo-chat-release", "z");
        typist.press("down down");
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.apply_candidates("zzzz", Vec::new(), false, cx)
            })
        });
        assert_eq!(
            popup(&mut typist),
            (0, true, Some(0)),
            "a late answer keeps the row"
        );
        typist.press("enter");
        assert!(dialog_open(&mut typist));
        assert_eq!(typist.value(), "@zzzz", "the typed text stays");
    }

    /// The names in the picker after typing `text`, and the one Enter would pick.
    fn picker_after(
        typist: &mut Typist<'_>,
        conversation: &str,
        text: &str,
    ) -> (Vec<String>, Option<String>) {
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer
                    .input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                composer.close_popup();
                composer.conversation_id = Some(conversation.to_owned());
            })
        });
        typist.type_text(text);
        typist.cx.update(|cx| {
            let Some(popup) = composer.read(cx).popup.as_ref() else {
                return Default::default();
            };
            let names: Vec<String> = popup
                .candidates
                .iter()
                .map(|candidate| candidate.display_name().to_owned())
                .collect();
            let picked = popup.highlighted.and_then(|row| names.get(row).cloned());
            (names, picked)
        })
    }

    const GROUP: &str = "demo-chat-release";
    const MEETING: &str = "demo-chat-meeting-standup";

    #[gpui_kit::test]
    fn everyone_ends_the_picker_of_group_and_meeting_chats_only(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        for chat in [GROUP, MEETING] {
            for (text, picked) in [
                ("@", Some("Mara Lindqvist")),
                ("@mara", Some("Mara Lindqvist")),
                ("@mara li", Some("Mara Lindqvist")),
                ("@ev", Some("Everyone")),
                ("@one", None),
                ("@nobody", None),
            ] {
                let (names, row) = picker_after(&mut typist, chat, text);
                assert_eq!(
                    names.last().map(String::as_str),
                    Some("Everyone"),
                    "{chat} {text}"
                );
                assert_eq!(row.as_deref(), picked, "{chat} {text}");
            }
            for text in ["@5 pm let's", "@nobody x", "@ x", "a@ev"] {
                let (names, _) = picker_after(&mut typist, chat, text);
                assert!(names.is_empty(), "{chat} {text}: {names:?}");
            }
        }
        for conversation in ["demo-chat-mara", "demo-channel-1-1"] {
            for text in ["@", "@mara", "@ev", "@nobody"] {
                let (names, _) = picker_after(&mut typist, conversation, text);
                assert!(
                    !names.contains(&"Everyone".to_owned()),
                    "{conversation} {text}"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn an_edit_offers_people_but_not_everyone(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.editing = Some(super::super::EditPreview {
                    message_id: "own-message".into(),
                    excerpt: String::new(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                })
            })
        });
        for chat in [GROUP, MEETING] {
            let (names, _) = picker_after(&mut typist, chat, "@mara");
            assert_eq!(names, ["Mara Lindqvist"], "{chat}");
            for text in ["@ev", "@nobody"] {
                assert!(picker_after(&mut typist, chat, text).0.is_empty(), "{text}");
            }
        }
    }

    #[gpui_kit::test]
    fn enter_beside_an_unpicked_everyone_sends_and_an_arrow_key_reaches_it(
        cx: &mut TestAppContext,
    ) {
        for chat in [GROUP, MEETING] {
            let mut typist = typist(cx);
            let composer = typist.composer.clone();
            picker_after(&mut typist, chat, "@nobody");
            assert!(
                !typist
                    .cx
                    .update(|cx| composer.read(cx).popup_row_is_highlighted())
            );
            typist.press("enter");
            assert_eq!(typist.value(), "", "the text was sent as typed");

            picker_after(&mut typist, chat, "@nobody");
            typist.press("down enter");
            let mentions = typist.outgoing().mentions;
            assert!(matches!(
                &mentions[..],
                [teams_core::MentionInput { target: teams_core::MentionTarget::Everyone { chat_id }, .. }]
                    if chat_id == chat
            ));
        }
    }

    #[gpui_kit::test]
    fn up_moves_the_caret_unless_a_row_is_highlighted(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        for (word, moves_caret) in [("@oncall", true), ("@ev", false), ("@mara", false)] {
            picker_after(&mut typist, GROUP, "");
            typist.type_text("first line");
            typist.press("shift-enter");
            typist.type_text(word);
            typist.press("up");
            assert_eq!(
                cursor(&mut typist) <= "first line".len(),
                moves_caret,
                "{word}"
            );
        }

        for word in ["@oncall", "@nobody"] {
            picker_after(&mut typist, GROUP, "");
            typist.type_text("first line");
            typist.press("shift-enter");
            typist.type_text(word);
            typist.press("up down");
            assert!(cursor(&mut typist) > "first line".len(), "{word}");
        }
        picker_after(&mut typist, GROUP, "@oncall");
        typist.press("down up enter");
        assert_eq!(typist.outgoing().mentions.len(), 1, "Up stays in the list");
    }

    #[gpui_kit::test]
    fn enter_after_down_picks_everyone_only_if_the_answer_adds_nobody(cx: &mut TestAppContext) {
        let everyone = || teams_core::MentionCandidate::Everyone {
            chat_id: GROUP.into(),
        };
        let ryan = || {
            teams_core::MentionCandidate::Person(teams_core::PersonCandidate {
                user_id: "ryan".into(),
                display_name: "Ryan Example".into(),
                mail: None,
                job_title: None,
                source: teams_core::PersonSource::Directory,
            })
        };
        for (answer, mentions) in [(vec![everyone()], 1), (vec![ryan(), everyone()], 0)] {
            let mut typist = typist(cx);
            let composer = typist.composer.clone();
            picker_after(&mut typist, GROUP, "@ry");
            typist.press("down");
            typist.act(|_, cx| {
                composer.update(cx, |composer, cx| {
                    composer.apply_candidates("ry", answer, false, cx)
                })
            });
            typist.press("enter");
            assert_eq!(typist.outgoing().mentions.len(), mentions);
            if mentions == 0 {
                assert_eq!(typist.value(), "@ry", "neither picked nor sent");
            }
        }
    }

    #[gpui_kit::test]
    fn a_first_and_a_final_answer_keep_the_row_picked_by_key(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let channel = "demo-channel-1-1";
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some(channel.into())
            })
        });
        typist.type_text("@Mar");
        let named = |id: &str| teams_core::MentionCandidate::Channel {
            channel_id: id.into(),
            name: format!("Mar {id}"),
        };
        let answer = |typist: &mut Typist, ids: &[&str], keep| {
            let rows = ids.iter().map(|id| named(id)).collect();
            typist.act(|_, cx| {
                composer.update(cx, |composer, cx| {
                    let query = composer.popup.as_ref().unwrap().query.clone();
                    composer.apply_candidates(&query, rows, keep, cx);
                })
            });
            typist
                .cx
                .update(|cx| composer.read(cx).popup.as_ref().unwrap().highlighted)
        };
        assert_eq!(answer(&mut typist, &["a", "b"], false), Some(0));
        typist.press("down");
        assert_eq!(answer(&mut typist, &["c", "a", "b"], false), Some(2));
        assert_eq!(answer(&mut typist, &["c", "a"], true), None);
        assert_eq!(answer(&mut typist, &["a", "c"], true), None);
        typist.press("enter");
        assert_eq!(typist.value(), "@Mar");
    }

    #[gpui_kit::test]
    fn enter_after_a_late_roster_displaces_a_mention_neither_picks_nor_sends(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let channel = "demo-channel-1-1";
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some(channel.into())
            })
        });
        typist.type_text("@Mar");
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                let popup = composer.popup.as_ref().unwrap();
                assert_eq!(popup.highlighted, Some(0));
                let query = popup.query.clone();
                let replacement = teams_core::MentionCandidate::Channel {
                    channel_id: "other".into(),
                    name: "Marketing".into(),
                };
                composer.apply_candidates(&query, vec![replacement], true, cx);
                assert!(composer.popup.as_ref().unwrap().highlighted.is_none());
            })
        });
        typist.press("enter");
        assert_eq!(typist.value(), "@Mar");
        assert!(typist.cx.update(|cx| composer.read(cx).popup.is_some()));
        typist.press("down");
        typist.press("enter");
        assert!(typist.value().contains("Marketing"));
    }

    /// What the open list says at once, and its rows as (name, picked).
    fn spoken_list(typist: &mut Typist<'_>) -> (String, Vec<(String, bool)>) {
        let mut tree = serde_json::Value::Null;
        typist.act(|window, cx| {
            window.render_frame(cx);
            tree = serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        });
        let nodes = tree["nodes"].as_object().expect("nodes");
        let aria: Vec<_> = nodes.values().map(|node| &node["aria"]).collect();
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        let live: Vec<_> = aria
            .iter()
            .filter(|aria| aria["live"] == "Polite")
            .collect();
        let mut rows: Vec<_> = aria
            .iter()
            .filter(|aria| aria["role"] == "ListBoxOption")
            .collect();
        rows.sort_by_key(|row| row["position_in_set"].as_u64());
        let list = aria.iter().find(|aria| aria["role"] == "ListBox");
        assert_eq!(
            list.map_or(0, |list| list["size_of_set"].as_u64().unwrap()) as usize,
            rows.len()
        );
        assert!(
            rows.iter()
                .enumerate()
                .all(|(index, row)| row["position_in_set"] == index)
        );
        let rows = rows
            .iter()
            .map(|row| (text(&row["label"]), row["selected"] == true));
        assert!(live.len() <= 1, "{live:?}");
        (
            live.first()
                .map(|aria| text(&aria["value"]))
                .unwrap_or_default(),
            rows.collect(),
        )
    }

    fn press_row(typist: &mut Typist<'_>, name: &str) {
        let click = gpui_kit::AccessibleAction::Click;
        typist.act(|window, cx| window.request_a11y_action_for_test(name, click, cx));
    }

    #[gpui_kit::test]
    fn the_lists_that_open_while_typing_say_the_row_that_enter_picks(cx: &mut TestAppContext) {
        let _english = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        typist.act(|window, _| window.activate_a11y_for_test());
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".into())
            })
        });
        for text in ["@", ":smi", "/"] {
            typist.type_text(text);
            let (first, rows) = spoken_list(&mut typist);
            assert!(rows.len() > 1, "{text}: {rows:?}");
            let picked: Vec<_> = rows.iter().filter(|row| row.1).collect();
            assert_eq!(picked, [&(first.clone(), true)], "{text}");

            typist.press("down");
            let (second, rows) = spoken_list(&mut typist);
            assert_eq!(rows[1], (second.clone(), true), "{text}");
            assert_ne!(first, second, "{text}");

            typist.press("escape");
            assert_eq!(spoken_list(&mut typist), Default::default(), "{text}");
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| composer.set_text("", window, cx))
            });
        }
    }

    #[gpui_kit::test]
    fn a_press_of_a_screen_reader_picks_the_same_as_enter(cx: &mut TestAppContext) {
        let _english = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        typist.act(|window, _| window.activate_a11y_for_test());
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".into())
            })
        });
        for text in ["@", ":smi", "/"] {
            let mut name = None;
            let results = [false, true].map(|by_enter| {
                typist.type_text(text);
                let (_, rows) = spoken_list(&mut typist);
                // The first lower row whose name starts no other: `press_row` looks for that. A
                // picked emoji moves up in the list, so the second turn looks for its name.
                let is_only = |name: &str| {
                    let same = rows.iter().filter(|row| row.0.starts_with(name));
                    same.count() == 1
                };
                let name: &String = name.get_or_insert_with(|| {
                    let mut lower = rows[1..].iter().map(|row| row.0.clone());
                    lower.find(|name| is_only(name)).unwrap()
                });
                let row = rows.iter().position(|row| row.0 == *name).unwrap();
                if by_enter {
                    typist.press(&format!("{}enter", "down ".repeat(row)));
                } else {
                    press_row(&mut typist, name);
                }
                assert_eq!(spoken_list(&mut typist), Default::default(), "{text}");
                let value = typist.value();
                typist.act(|window, cx| {
                    composer.update(cx, |composer, cx| composer.set_text("", window, cx))
                });
                value
            });
            assert_eq!(results[0], results[1], "{text}");
            assert_ne!(results[0], text);
        }
    }

    #[gpui_kit::test]
    fn a_late_mention_answer_scrolls_to_the_row_it_highlights(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".into())
            })
        });
        typist.type_text("@");
        let mut people = crate::demo::mention_candidates("demo-chat-release", "", None);
        people.extend(people.clone());
        let answer = |typist: &mut Typist<'_>, people: Vec<_>| {
            typist.act(|_, cx| {
                composer.update(cx, |composer, cx| {
                    composer.apply_candidates("", people, false, cx)
                })
            });
        };
        let popup = |typist: &mut Typist<'_>| {
            typist.cx.update(|cx| {
                let popup = composer.read(cx).popup.as_ref().expect("an open picker");
                (popup.highlighted, popup.scroll.offset().y)
            })
        };

        answer(&mut typist, people.clone());
        for _ in 1..people.len() {
            typist.press("down");
        }
        let (highlighted, offset) = popup(&mut typist);
        assert_eq!(highlighted, Some(people.len() - 1));
        assert!(
            offset < gpui_kit::px(0.),
            "the arrow keys scrolled the list"
        );

        // The row picked by key comes first now, and the list follows it.
        answer(&mut typist, people.iter().rev().cloned().collect());
        assert_eq!(popup(&mut typist), (Some(0), gpui_kit::px(0.)));
    }

    #[gpui_kit::test]
    fn enter_does_not_send_a_mention_whose_lookup_is_still_running(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("demo-chat-release".into());
                composer.app.update(cx, |state, _| state.mode.demo = false);
            })
        });
        typist.type_text("@ada");
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.lookup = Some(cx.spawn(async |_, _| std::future::pending().await))
            })
        });
        typist.press("enter");
        assert_eq!(typist.value(), "@ada");
        let open = typist.cx.update(|cx| composer.read(cx).popup.is_some());
        assert!(open, "the answer can still arrive");
        typist.press("shift-enter");
        assert_eq!(typist.value(), "@ada\n", "a new line sends nothing");
    }

    #[gpui_kit::test]
    fn deleting_back_to_bare_at_drops_channel_team_and_tag_candidates(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("demo-channel-1-1".into());
                composer.app.update(cx, |state, _| state.mode.demo = false);
            })
        });
        typist.type_text("@t");
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.apply_candidates(
                    "t",
                    vec![
                        teams_core::MentionCandidate::Channel {
                            channel_id: "c1".into(),
                            name: "General".into(),
                        },
                        teams_core::MentionCandidate::Team {
                            team_id: "t1".into(),
                            name: "Platform".into(),
                        },
                        teams_core::MentionCandidate::Tag {
                            tag_id: "tag1".into(),
                            name: "Triage".into(),
                            member_count: Some(2),
                        },
                    ],
                    false,
                    cx,
                )
            })
        });
        typist.press("backspace");
        let remaining = typist.cx.update(|cx| {
            composer
                .read(cx)
                .popup
                .as_ref()
                .map(|popup| popup.candidates.clone())
                .unwrap_or_default()
        });
        assert!(remaining.is_empty());
    }

    #[gpui_kit::test]
    fn a_closed_mention_picker_stays_closed_while_an_ime_composes(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler as _;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.conversation_id = Some("demo-chat-release".to_owned())
            })
        });
        typist.type_text("@");
        let input = typist.cx.update(|cx| composer.read(cx).input.clone());
        typist.act(|window, cx| {
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ma", None, window, cx)
            })
        });
        assert!(typist.cx.update(|cx| composer.read(cx).popup_is_open()));
        typist.act(|_, cx| composer.update(cx, |composer, _| composer.close_popup()));
        typist.act(|_, cx| input.update(cx, |_, cx| cx.notify()));
        let open = typist.cx.update(|cx| composer.read(cx).popup.is_some());
        assert!(!open, "a caret blink must not reopen the picker");
    }

    #[gpui_kit::test]
    fn a_table_takes_tab_grows_a_row_at_the_end_and_sends_as_teams_html(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("before");
        insert_table(&mut typist, 1, 2);
        typist.type_text("a");
        typist.press("tab");
        typist.type_text("b");
        typist.press("tab");
        typist.act(|window, cx| window.render_frame(cx));
        typist.type_text("c");
        typist.press("down");
        typist.type_text("after");
        assert_eq!(
            typist.outgoing().html(),
            "<p>before</p><figure class=\"table\"><table class=\"copy-paste-table\"><tbody><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>&nbsp;</td></tr></tbody></table></figure><p>after</p>"
        );
    }

    fn format_bar_open(typist: &mut Typist<'_>) -> bool {
        let composer = typist.composer.clone();
        typist.cx.update(|cx| composer.read(cx).format_bar_open())
    }

    #[gpui_kit::test]
    fn the_chat_subject_shows_with_the_format_bar_that_is_shown_not_one_that_is_only_set(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::component::input::InputState;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let app = typist.cx.update(|cx| composer.read(cx).app.clone());
        typist.act(|window, cx| {
            let subject = cx.new(|cx| InputState::new(window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_chat_subject(Some(subject), cx);
                composer.set_format_bar(false, cx);
            });
        });
        let shown = |typist: &mut Typist<'_>| {
            let composer = typist.composer.clone();
            typist.cx.update(|cx| {
                composer.update(cx, |composer, cx| {
                    composer.render_chat_subject(cx).is_some()
                })
            })
        };
        // The bar is closed: the empty line stays out of the way.
        assert!(!shown(&mut typist));
        typist.act(|_, cx| composer.update(cx, |composer, cx| composer.set_format_bar(true, cx)));
        assert!(shown(&mut typist));
        // Markdown mode hides the bar, so a bar that is only set must not reveal the line.
        typist.act(|_, cx| app.update(cx, |state, _| state.markdown_mode = true));
        assert!(!shown(&mut typist));
        typist.act(|_, cx| app.update(cx, |state, _| state.markdown_mode = false));
        assert!(shown(&mut typist));
    }

    #[gpui_kit::test]
    fn ctrl_shift_x_opens_the_format_bar_per_conversation(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let open_chat = |typist: &mut Typist<'_>, id: &'static str| {
            let composer = composer.clone();
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.set_conversation(id, window, cx);
                    composer.focus(window, cx);
                })
            });
        };
        open_chat(&mut typist, "chat-one");
        assert!(!format_bar_open(&mut typist));
        typist.press("ctrl-shift-x");
        assert!(format_bar_open(&mut typist));
        open_chat(&mut typist, "chat-two");
        assert!(!format_bar_open(&mut typist));
        open_chat(&mut typist, "chat-one");
        assert!(format_bar_open(&mut typist));
        typist.press("ctrl-shift-x");
        assert!(!format_bar_open(&mut typist));
    }

    #[gpui_kit::test]
    fn ctrl_alt_x_strikes_through_now_that_ctrl_shift_x_is_format(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("gone");
        typist.press("secondary-a ctrl-alt-x");
        assert_eq!(typist.outgoing().html(), "<p><s>gone</s></p>");
        assert!(!format_bar_open(&mut typist));
    }

    #[gpui_kit::test]
    fn the_format_bar_shows_the_style_at_the_caret_without_a_selection(cx: &mut TestAppContext) {
        use teams_core::FormatState;

        use super::super::FormatButton;

        let mut typist = typist(cx);
        typist.press("ctrl-shift-x ctrl-b");
        let composer = typist.composer.clone();
        let bold = |typist: &mut Typist<'_>| {
            let composer = composer.clone();
            typist.cx.update(|cx| {
                let composer = composer.read(cx);
                let caret = composer.selection(cx);
                composer.button_state(FormatButton::Bold, &caret, None)
            })
        };
        assert_eq!(bold(&mut typist).format, FormatState::On);
        typist.type_text("x");
        assert_eq!(bold(&mut typist).format, FormatState::On);
        typist.press("ctrl-b");
        assert_eq!(bold(&mut typist).format, FormatState::Off);
        assert!(bold(&mut typist).enabled);
    }

    #[gpui_kit::test]
    fn the_format_bar_inserts_a_table_without_a_selection(cx: &mut TestAppContext) {
        use super::super::FormatButton;

        let mut typist = typist(cx);
        typist.press("ctrl-shift-x");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.press_format(FormatButton::Table, window, cx)
            })
        });
        let picker_open = typist
            .cx
            .update(|cx| composer.read(cx).table_picker.is_some());
        assert!(picker_open);
        insert_table(&mut typist, 2, 2);
        assert!(typist.draft().lines()[0].is_table());
    }

    /// What is said at once in the menu that is open, and the names of the menus and groups.
    fn spoken_menu(typist: &mut Typist<'_>) -> (String, Vec<String>) {
        let mut tree = serde_json::Value::Null;
        typist.act(|window, cx| {
            window.render_frame(cx);
            tree = serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        });
        let nodes = tree["nodes"].as_object().expect("nodes");
        let aria: Vec<_> = nodes.values().map(|node| &node["aria"]).collect();
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        let live: Vec<_> = (aria.iter())
            .filter(|aria| aria["live"] == "Polite")
            .map(|aria| text(&aria["value"]))
            .collect();
        assert!(live.len() <= 1, "{live:?}");
        let menus: Vec<_> = (aria.iter())
            .filter(|aria| aria["role"] == "Menu" || aria["role"] == "Group")
            .map(|aria| text(&aria["label"]))
            .collect();
        (live.concat(), menus)
    }

    #[gpui_kit::test]
    fn the_arrow_keys_and_enter_work_in_the_menus_of_the_format_bar(cx: &mut TestAppContext) {
        use super::super::FormatButton;
        use teams_core::SizeStep;

        let _english = crate::i18n::locale_test_lock();
        let mut typist = typist(cx);
        typist.act(|window, _| window.activate_a11y_for_test());
        let composer = typist.composer.clone();
        let open = |typist: &mut Typist<'_>, button| {
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| composer.press_format(button, window, cx))
            })
        };
        typist.press("ctrl-shift-x");
        typist.type_text("a");

        open(&mut typist, FormatButton::ParagraphStyle);
        let (said, menus) = spoken_menu(&mut typist);
        assert_eq!(said, "Paragraph");
        let name = FormatButton::ParagraphStyle.menu_label();
        assert!(menus.contains(&name), "{name}: {menus:?}");
        typist.press("down down");
        assert_eq!(spoken_menu(&mut typist).0, "Heading 2");
        typist.press("enter");
        assert_eq!(typist.draft().heading_at(0), Some(2));
        assert_eq!(spoken_menu(&mut typist).0, "");

        // Opened again, it starts at what the text has now.
        open(&mut typist, FormatButton::ParagraphStyle);
        assert_eq!(spoken_menu(&mut typist).0, "Heading 2");
        typist.press("up up enter");
        assert_eq!(typist.draft().heading_at(0), None);

        typist.press("shift-left");
        open(&mut typist, FormatButton::FontSize);
        assert_eq!(spoken_menu(&mut typist).0, "Medium");
        typist.press("down enter");
        open(&mut typist, FormatButton::FontColor);
        assert_eq!(spoken_menu(&mut typist).0, "Automatic");
        typist.press("right right enter");
        let style = typist.draft().style_at(1);
        assert!(
            style.contains(&teams_core::MarkKind::Size(SizeStep::Small)),
            "{style:?}"
        );
        assert!(
            style.contains(&teams_core::MarkKind::Color(0xCD5937)),
            "{style:?}"
        );
        assert_eq!(typist.value(), "a");

        typist.press("right");
        open(&mut typist, FormatButton::Table);
        typist.press("up down right right");
        let (said, _) = spoken_menu(&mut typist);
        assert!(said.contains('2') && said.contains('3'), "{said}");
        typist.press("enter");
        let draft = typist.draft();
        let table = (0..3).find_map(|line| draft.table(line)).expect("table");
        assert_eq!((table.row_count(), table.column_count()), (2, 3));
    }

    /// Its toolbar went away with the selection.
    #[gpui_kit::test]
    fn a_format_menu_that_is_not_drawn_leaves_the_keys_to_the_text(cx: &mut TestAppContext) {
        use super::super::format_menus::FormatPopup;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.type_text("ab");
        typist.act(|_, cx| {
            composer.update(cx, |composer, _| {
                composer.format_popup = Some(FormatPopup::FontColor)
            })
        });
        typist.press("left");
        typist.type_text("x");
        assert_eq!(typist.value(), "axb");
    }

    #[gpui_kit::test]
    fn ctrl_alt_plus_and_minus_open_the_teams_row_and_column_menus(cx: &mut TestAppContext) {
        use super::super::table::TableLineMenu;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        let menu = |typist: &mut Typist<'_>| {
            let composer = composer.clone();
            typist
                .cx
                .update(|cx| composer.read(cx).table_menu.map(|menu| menu.kind))
        };
        typist.press("ctrl-alt-=");
        assert_eq!(menu(&mut typist), None);
        insert_table(&mut typist, 1, 1);
        typist.type_text("a");
        typist.press("ctrl-alt-=");
        assert_eq!(menu(&mut typist), Some(TableLineMenu::Insert));
        assert!(format_bar_open(&mut typist));
        typist.press("enter");
        assert_eq!(menu(&mut typist), None);
        let shape = |typist: &mut Typist<'_>| {
            let draft = typist.draft();
            let table = draft.table(0).expect("table").clone();
            (table.row_count(), table.column_count())
        };
        assert_eq!(shape(&mut typist), (1, 2));
        typist.press("ctrl-alt-- enter");
        assert_eq!(shape(&mut typist), (1, 1));
        typist.press("ctrl-alt-- escape");
        assert_eq!(menu(&mut typist), None);
        assert_eq!(shape(&mut typist), (1, 1));
    }

    #[gpui_kit::test]
    fn select_all_highlights_a_table_until_a_cell_is_clicked(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        use super::super::table::SELECTED_TABLE_TAG;

        let mut typist = typist(cx);
        typist.type_text("before");
        insert_table(&mut typist, 1, 2);
        typist.type_text("a");
        typist.press("down");
        typist.type_text("after");
        let handle = typist.handle;
        let mut visual = VisualTestContext::from_window(handle, typist.cx);
        visual.update(|window, cx| window.render_frame(cx));
        assert!(visual.debug_bounds(SELECTED_TABLE_TAG).is_none());
        visual.simulate_keystrokes("secondary-a");
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        let table = visual
            .debug_bounds(SELECTED_TABLE_TAG)
            .expect("selected table");
        let cell = gpui_kit::point(table.left() + table.size.width / 4., table.center().y);
        visual.simulate_click(cell, Default::default());
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual.update(|window, cx| typist.composer.read(cx).in_table(window, cx)),
            "the cell takes focus"
        );
        assert!(
            visual.update(|_, cx| typist.composer.read(cx).selection(cx).is_empty()),
            "the draft selection collapses"
        );
        assert!(visual.debug_bounds(SELECTED_TABLE_TAG).is_none());
    }

    #[gpui_kit::test]
    fn deleting_the_last_column_deletes_the_table(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 1);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::DeleteColumn, window, cx)
            });
        });
        assert!(typist.draft().lines().iter().all(|kind| !kind.is_table()));
    }

    #[gpui_kit::test]
    fn a_pasted_markdown_table_becomes_a_table(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "| A | B |\n|---|---|\n| 1 | 2 |".to_owned(),
            ));
        typist.press("secondary-v");
        assert!(typist.draft().lines()[0].is_table());
        assert_eq!(
            typist.outgoing().html(),
            "<figure class=\"table\"><table class=\"copy-paste-table\"><thead>\
             <tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr>\
             </tbody></table></figure>"
        );
    }

    #[gpui_kit::test]
    fn a_pasted_table_row_can_be_deleted_from_the_compact_composer(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "Name\nKeep\nRemove".to_owned(),
            ));
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(
                "<table><tr><th>Name</th></tr><tr><td>Keep</td></tr><tr><td>Remove</td></tr></table>"
                    .to_owned(),
            );
        });
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.focus_table_line(0, true, window, cx)
            });
        });
        assert!(!format_bar_open(&mut typist));
        let mut visual = VisualTestContext::from_window(typist.handle, typist.cx);
        visual.update(|window, cx| window.render_frame(cx));
        let button = visual
            .debug_bounds("composer/table-remove")
            .expect("Remove control");
        visual.simulate_click(button.center(), Default::default());
        visual.update(|window, cx| window.render_frame(cx));
        let row = visual
            .debug_bounds("composer/table-menu-DeleteRow")
            .expect("Delete row action");
        visual.simulate_click(row.center(), Default::default());
        let rows = visual.update(|_, cx| composer.read(cx).draft.table(0).unwrap().rows.clone());
        assert_eq!(rows, [["Name"], ["Keep"]]);
    }

    #[gpui_kit::test]
    fn a_whole_table_row_and_column_can_be_selected_and_copied(cx: &mut TestAppContext) {
        use super::super::table::{SelectTableLine, TableLine};
        use gpui_kit::VisualTestContext;

        let mut typist = typist(cx);
        insert_table(&mut typist, 2, 2);
        typist.type_text("A");
        typist.press("tab");
        typist.type_text("B");
        typist.press("tab");
        typist.type_text("C");
        typist.press("tab");
        typist.type_text("D");
        let composer = typist.composer.clone();

        let mut visual = VisualTestContext::from_window(typist.handle, typist.cx);
        visual.update(|window, cx| {
            let (id, cell) = composer
                .read(cx)
                .focused_cell(window, cx)
                .expect("focused cell");
            let action = SelectTableLine::new(id, cell, TableLine::Row(cell.row));
            window.dispatch_action(Box::new(action), cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-1-0")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-1-1")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-0-1")
                .is_none()
        );
        let other_cell = visual
            .debug_bounds("composer/table-selected-cell-1-0")
            .unwrap();
        let position = gpui_kit::point(other_cell.left() + gpui_kit::px(6.), other_cell.center().y);
        let right = gpui_kit::MouseButton::Right;
        visual.simulate_mouse_move(position, None, Default::default());
        visual.simulate_mouse_up(position, right, Default::default());
        let column =
            visual.update(|_, cx| composer.read(cx).active_cell.as_ref().unwrap().1.column);
        assert_eq!(column, 1);
        visual.simulate_mouse_down(position, right, Default::default());
        visual.simulate_mouse_up(position, right, Default::default());
        visual.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                let (id, cell) = composer.active_cell.clone().unwrap();
                assert_eq!(cell.column, 0);
                assert!(composer.table_selection.is_some());
                composer.focus_cell(&id, teams_core::Cell::new(1, 1), window, cx);
            });
        });
        visual.simulate_keystrokes("secondary-c");
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("C\tD")
        );

        visual.update(|window, cx| {
            let (id, cell) = composer
                .read(cx)
                .focused_cell(window, cx)
                .expect("focused cell");
            let action = SelectTableLine::new(id, cell, TableLine::Column(cell.column));
            window.dispatch_action(Box::new(action), cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-0-1")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-1-1")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-1-0")
                .is_none()
        );
        visual.simulate_keystrokes("secondary-c");
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("B\nD")
        );
        visual.simulate_keystrokes("secondary-a");
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual
                .debug_bounds("composer/table-selected-cell-0-1")
                .is_none()
        );
        visual.simulate_keystrokes("delete");
        let cells = visual.update(|_, cx| composer.read(cx).draft.table(0).unwrap().rows.clone());
        assert_eq!(cells, [["A", "B"], ["C", ""]]);

        visual.update(|window, cx| {
            let (id, cell) = composer.read(cx).focused_cell(window, cx).unwrap();
            window.dispatch_action(
                Box::new(SelectTableLine::new(
                    id,
                    cell,
                    TableLine::Column(cell.column),
                )),
                cx,
            );
        });
        visual.simulate_keystrokes("delete");
        let cells = visual.update(|_, cx| composer.read(cx).draft.table(0).unwrap().rows.clone());
        assert_eq!(cells, [["A", ""], ["C", ""]]);
    }

    #[gpui_kit::test]
    fn typing_after_a_pasted_table_goes_below_it(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "| A | B |\n|---|---|\n| 1 | 2 |".to_owned(),
            ));
        typist.press("secondary-v");
        typist.type_text("x");
        let draft = typist.draft();
        assert!(draft.lines()[0].is_table());
        let table = draft.table(0).unwrap();
        assert_eq!(
            table.cell(teams_core::Cell { row: 0, column: 0 }),
            Some("A")
        );
        assert!(draft.text().ends_with("\nx"));
    }

    #[gpui_kit::test]
    fn plain_text_pasted_in_a_table_cell_stays_in_the_cell(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("before");
        insert_table(&mut typist, 1, 2);
        typist.type_text("a");
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("pasted".to_owned()));
        typist.press("secondary-v");
        let html = typist.outgoing().html();
        assert!(html.contains("<td>apasted</td>"), "{html}");
    }

    use super::super::markdown::{COMPOSER_PREVIEW_TAG, PREVIEW_SWITCH_TAG, Place};
    use super::super::plus_menu::PlusAction;
    use gpui_kit::{Modifiers, VisualTestContext};

    fn markdown_typist(cx: &mut TestAppContext) -> Typist<'_> {
        let typist = typist(cx);
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, _| state.markdown_mode = true);
        });
        typist
    }

    #[gpui_kit::test]
    fn back_in_rich_text_the_typed_markdown_is_formatted(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| composer.update(cx, |composer, _| composer.writes_markdown = true));
        typist.type_text("**hi** there");
        let run = |typist: &mut Typist, action| {
            let composer = typist.composer.clone();
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.run_plus_action(action, window, cx)
                })
            });
        };
        run(&mut typist, PlusAction::RichText);
        let app = typist.cx.update(|cx| composer.read(cx).app.clone());
        assert!(!typist.cx.update(|cx| app.read(cx).markdown_mode));
        assert_eq!(typist.outgoing().html(), "<p><b>hi</b> there</p>");

        typist.press("secondary-z");
        assert_eq!(typist.outgoing().text(), "**hi** there");
        run(&mut typist, PlusAction::Markdown);
        assert_eq!(typist.outgoing().html(), "<p><b>hi</b> there</p>");
        let typed = typist.cx.update(|cx| composer.read(cx).typed_text(cx));
        assert_eq!(typed, "**hi** there");
    }

    #[gpui_kit::test]
    fn the_change_of_mode_keeps_the_last_space_and_forgets_undone_text(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        typist.act(|_, cx| composer.update(cx, |composer, _| composer.writes_markdown = true));
        let rich = |typist: &mut Typist| {
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.run_plus_action(PlusAction::RichText, window, cx)
                })
            })
        };
        typist.type_text("**a** b");
        typist.press("secondary-z");
        let before = typist.cx.update(|cx| composer.read(cx).typed_text(cx));
        assert_ne!(before, "**a** b");
        rich(&mut typist);
        typist.press("secondary-z");
        let after = typist.cx.update(|cx| composer.read(cx).typed_text(cx));
        assert_eq!(after, before);

        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("", window, cx);
                composer.run_plus_action(PlusAction::Markdown, window, cx);
            })
        });
        typist.type_text("**see** this ");
        rich(&mut typist);
        typist.type_text("link");
        assert_eq!(typist.outgoing().html(), "<p><b>see</b> this link</p>");
    }

    #[gpui_kit::test]
    fn a_mention_stays_one_when_the_mode_changes(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        let mention = teams_core::MentionInput::user("bo-id", "Bo Berg");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.writes_markdown = true;
                composer.load_proposal("@Bo Berg", &[mention], Vec::new(), window, cx);
            })
        });
        typist.type_text(" **now**");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.run_plus_action(PlusAction::RichText, window, cx)
            })
        });
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.html(), "<p>@Bo Berg <b>now</b></p>");
        assert_eq!(outgoing.mentions.len(), 1);
    }

    #[gpui_kit::test]
    fn the_preview_takes_the_place_of_the_box_until_the_text_changes(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        let handle = typist.handle;
        let shows = |typist: &mut Typist, tag: &'static str| {
            let mut visual = VisualTestContext::from_window(handle, typist.cx);
            visual.run_until_parked();
            visual.debug_bounds(tag)
        };
        assert!(shows(&mut typist, PREVIEW_SWITCH_TAG).is_none());
        typist.act(|_, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_message_look(|row, place, _, _| {
                    assert_eq!(place, Place::Chat);
                    assert!(!row.blocks.is_empty());
                    gpui_kit::IntoElement::into_any_element(gpui_kit::div())
                });
                cx.notify();
            })
        });
        let press_switch = |typist: &mut Typist| {
            let at = shows(typist, PREVIEW_SWITCH_TAG).expect("the switch");
            let mut visual = VisualTestContext::from_window(handle, typist.cx);
            visual.simulate_click(at.center(), Modifiers::default());
        };
        press_switch(&mut typist);
        assert!(shows(&mut typist, COMPOSER_PREVIEW_TAG).is_none());
        typist.act(|window, cx| composer.update(cx, |composer, cx| composer.focus(window, cx)));
        typist.type_text("**hi**");
        press_switch(&mut typist);
        assert!(shows(&mut typist, COMPOSER_PREVIEW_TAG).is_some());
        press_switch(&mut typist);
        assert!(shows(&mut typist, COMPOSER_PREVIEW_TAG).is_none());
        typist.type_text("!");
        assert_eq!(typist.outgoing().html(), "<p><b>hi</b>!</p>");
        press_switch(&mut typist);
        typist.press("escape");
        assert!(shows(&mut typist, COMPOSER_PREVIEW_TAG).is_none());
        typist.type_text("?");
        assert_eq!(typist.outgoing().html(), "<p><b>hi</b>!?</p>");
        press_switch(&mut typist);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.add_text("more", window, cx))
        });
        assert!(shows(&mut typist, COMPOSER_PREVIEW_TAG).is_none());
    }

    /// Opens a sent message for editing in Markdown mode, types `extra` at its end and saves.
    fn saved_markdown_edit(cx: &mut TestAppContext, sent: &str, extra: &str) -> String {
        let mut typist = markdown_typist(cx);
        let mut edit = super::outgoing_with("", vec![]);
        edit.draft = teams_core::Draft::from_spans(&teams_core::html_to_spans(sent));
        edit.edit = Some(super::super::EditPreview {
            message_id: "own-message".into(),
            excerpt: edit.text(),
            scheduled: None,
            post: false,
            kept: Default::default(),
        });
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.begin_edit(edit, window, cx))
        });
        typist.press("secondary-end");
        typist.type_text(extra);
        typist.outgoing().html()
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_without_changes_keeps_bold(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<b>bold</b> word", "");
        assert_eq!(html, "<p><b>bold</b> word</p>");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_inline_formatting(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(
            cx,
            "<b>bold</b> <i>soft</i> <s>old</s> <code>run</code> word",
            "s",
        );
        assert_eq!(
            html,
            "<p><b>bold</b> <i>soft</i> <s>old</s> <code>run</code> words</p>"
        );
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_links(cx: &mut TestAppContext) {
        let sent = r#"<a href="https://example.com">site</a> word"#;
        let html = saved_markdown_edit(cx, sent, "s");
        assert_eq!(html, format!("<p>{sent}s</p>"));
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_markers_inside_inline_code(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<code>**kwargs**</code> word", "s");
        assert_eq!(html, "<p><code>**kwargs**</code> words</p>");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_headings(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<h1>Title</h1>", "s");
        assert_eq!(html, "<h1>Titles</h1>");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_quotes(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<blockquote>quote</blockquote>", "s");
        assert_eq!(html, "<blockquote><p>quotes</p></blockquote>");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_code_blocks(cx: &mut TestAppContext) {
        let sent = r#"<pre class="language-python"><code>x = 1</code></pre>"#;
        let html = saved_markdown_edit(cx, sent, "0");
        assert!(html.contains("<code>x = 10</code></pre>"), "{html:?}");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_does_not_empty_a_table_message(cx: &mut TestAppContext) {
        let sent = "<table><tr><td>1</td><td>2</td></tr></table>";
        let html = saved_markdown_edit(cx, sent, "");
        assert!(html.contains("<td>1</td><td>2</td>"), "{html:?}");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_a_table_below_text(cx: &mut TestAppContext) {
        let sent = "<p>intro</p><table><tr><td>1</td><td>2</td></tr></table>";
        let html = saved_markdown_edit(cx, sent, "");
        assert!(html.contains("<td>1</td><td>2</td>"), "{html:?}");
    }

    #[gpui_kit::test]
    fn markdown_mode_sends_a_typed_code_block(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        typist.type_text("```rust");
        typist.press("shift-enter");
        typist.type_text("let a = 1;");
        typist.press("shift-enter");
        typist.type_text("```");
        let html = typist.outgoing().html();
        assert!(html.contains("<code>let a = 1;</code></pre>"), "{html:?}");
    }

    #[gpui_kit::test]
    fn markdown_mode_sends_a_pasted_unclosed_fence_as_typed(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "before\n```\nafter".to_owned(),
            ));
        typist.press("secondary-v");
        assert_eq!(
            typist.outgoing().html(),
            "<p>before</p><p>```</p><p>after</p>"
        );
    }

    #[gpui_kit::test]
    fn markdown_mode_formats_a_message_with_a_mention(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx)
            });
        });
        typist.type_text("**bold** @Mara");
        typist.press("tab");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(mentions.len(), 1);
        assert_eq!(html, r#"<p><b>bold</b> <at id="0">Mara Lindqvist</at></p>"#);
    }

    #[gpui_kit::test]
    fn markdown_mode_formats_a_message_with_an_image(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        typist.type_text("**bold** ");
        paste_image(&mut typist, 2);
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.images.len(), 1);
        assert_eq!(
            outgoing.html(),
            r#"<p><b>bold</b> <img src="../hostedContents/1/$value"></p>"#
        );
    }

    #[gpui_kit::test]
    fn markdown_typed_in_an_edit_is_formatted_beside_the_old_formatting(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<b>bold</b> word", " _new_ [l](https://example.com) x");
        assert_eq!(
            html,
            r#"<p><b>bold</b> word <i>new</i> <a href="https://example.com">l</a> x</p>"#
        );
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_keeps_literal_markers_in_bold(cx: &mut TestAppContext) {
        let html = saved_markdown_edit(cx, "<b>a **literal** b</b>", " _new_");
        assert_eq!(html, "<p><b>a **literal** b <i>new</i></b></p>");
    }

    #[gpui_kit::test]
    fn a_markdown_mode_edit_with_a_mention_keeps_literal_markers_in_bold(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                let mut edit = super::outgoing_with("", vec![]);
                edit.draft = teams_core::Draft::from_spans(&teams_core::html_to_spans(
                    "<b>**literal**</b> hi",
                ));
                edit.edit = Some(super::super::EditPreview {
                    message_id: "own-message".into(),
                    excerpt: edit.text(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.begin_edit(edit, window, cx);
            });
        });
        typist.press("secondary-end");
        typist.type_text(" @Mara");
        typist.press("tab");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(mentions.len(), 1);
        assert_eq!(
            html,
            r#"<p><b>**literal**</b> hi <at id="0">Mara Lindqvist</at></p>"#
        );
    }

    #[gpui_kit::test]
    fn markdown_mode_types_on_after_a_closed_code_block(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        typist.type_text("  **@** ```");
        typist.press("secondary-a");
        typist.type_text("```");
        typist.press("shift-enter");
        typist.type_text("**a**");
        typist.press("shift-enter");
        typist.type_text("```**b**");
        let html = typist.outgoing().html();
        assert!(
            html.ends_with("<code>**a**</code></pre><p><b>b</b></p>"),
            "{html:?}"
        );
    }

    #[gpui_kit::test]
    fn markdown_mode_keeps_a_mention_after_leading_blank_lines(cx: &mut TestAppContext) {
        let mut typist = markdown_typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx)
            });
        });
        typist.press("shift-enter");
        typist.type_text("  _hi_ @Mara");
        typist.press("tab");
        let outgoing = typist.outgoing();
        let (html, mentions) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(mentions.len(), 1);
        assert_eq!(html, r#"<p><i>hi</i> <at id="0">Mara Lindqvist</at></p>"#);
    }

    #[gpui_kit::test]
    fn markdown_mode_pastes_html_as_plain_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.cx.update(|cx| {
            let app = composer.read(cx).app.clone();
            app.update(cx, |state, _| state.markdown_mode = true);
        });
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(
                "<table><thead><tr><th>A</th><th>B</th></tr></thead>\
                 <tbody><tr><td>1</td><td>2</td></tr></tbody></table>"
                    .to_owned(),
            )
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("A\tB\n1\t2".to_owned()));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert!(!typist.draft().lines()[0].is_table());
        let html = typist.outgoing().html();
        assert!(html.contains('A') && html.contains('1'), "{html}");
    }

    /// Pastes a clipboard that has HTML and nothing else, as PowerShell's `Set-Clipboard -AsHtml`
    /// leaves it.
    fn paste_only_html(typist: &mut Typist, html: &str) {
        press_with_only_html(typist, "secondary-v", html);
    }

    fn press_with_only_html(typist: &mut Typist, keys: &str, html: &str) {
        use crate::views::composer::upload::TEST_CLIPBOARD_HTML;

        TEST_CLIPBOARD_HTML.with(|slot| *slot.borrow_mut() = Some(html.to_owned()));
        typist.press(keys);
        TEST_CLIPBOARD_HTML.with(|slot| slot.borrow_mut().take());
    }

    #[gpui_kit::test]
    fn a_clipboard_with_only_html_is_pasted_with_its_formatting(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        assert!(typist.cx.read_from_clipboard().is_none());
        paste_only_html(&mut typist, "<b>Hello</b>, <i>World</i>!");
        assert_eq!(typist.value(), "Hello, World!");
        let html = typist.outgoing().html();
        assert!(html.contains("<b>Hello</b>"), "{html}");

        for html in [
            "<p>Bye</p>",
            "<span style=\"color: red\">Bye</span>",
            "<b>B\u{fffc}ye</b>",
            "<b>B&#xfffc;y&#xfffb;e</b>",
        ] {
            typist.press("secondary-a");
            paste_only_html(&mut typist, html);
            assert_eq!(typist.value(), "Bye");
        }

        let row = "<tr><td>one</td><td>two</td></tr>".repeat(1001);
        typist.press("secondary-a");
        paste_only_html(&mut typist, &format!("<table>{row}</table>"));
        assert!(typist.value().starts_with("one"), "too large for a table");

        let long = "<td>a</td>".repeat(10_000);
        let short = "<tr><td>b</td></tr>".repeat(9_999);
        typist.press("secondary-a");
        paste_only_html(
            &mut typist,
            &format!("<table><tr>{long}</tr>{short}</table>"),
        );
        assert!(typist.value().ends_with("b\nb"), "one row is far longer");
    }

    #[gpui_kit::test]
    fn only_html_becomes_plain_text_where_no_formatting_goes(cx: &mut TestAppContext) {
        let mut code = typist(cx);
        code.type_text("```");
        paste_only_html(&mut code, "<b>let</b> x;");
        let html = code.outgoing().html();
        assert!(html.contains("let x;"), "{html}");

        let mut table = typist(cx);
        insert_table(&mut table, 1, 2);
        table.type_text("a");
        paste_only_html(&mut table, "<i>pasted</i>");
        let html = table.outgoing().html();
        assert!(html.contains("<td>apasted</td>"), "{html}");

        let mut plain = typist(cx);
        press_with_only_html(&mut plain, "secondary-shift-v", "<b>Hello</b>");
        assert_eq!(plain.value(), "Hello");
        assert!(!plain.outgoing().html().contains("<b>"));

        let mut markdown = markdown_typist(cx);
        paste_only_html(&mut markdown, "<b>Hello</b>");
        assert_eq!(markdown.value(), "Hello");
        assert!(!markdown.outgoing().html().contains("<b>"));
    }

    #[gpui_kit::test]
    fn pasting_an_empty_clipboard_keeps_the_selected_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("stay");
        typist.press("secondary-a");
        typist.press("secondary-v");
        assert_eq!(typist.value(), "stay");
    }

    #[gpui_kit::test]
    fn a_paste_still_reading_the_clipboard_stays_in_its_chat(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let item = gpui_kit::ClipboardItem::new_string("for chat A".to_owned());
        crate::views::composer::upload::TEST_CLIPBOARD_HTML
            .with(|html| *html.borrow_mut() = Some("<p><b>for chat A</b></p>".to_owned()));
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat-a", window, cx);
                composer.paste(&item, window, cx);
                composer.set_conversation("chat-b", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        cx.update(|cx| assert_eq!(composer.read(cx).draft.text(), ""));
    }

    #[gpui_kit::test]
    fn undoing_a_column_insert_keeps_the_keyboard_in_the_table(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 3);
        typist.type_text("a");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::InsertColumnRight, window, cx);
            });
        });
        typist.press("secondary-z");
        typist.type_text("b");
        let html = typist.outgoing().html();
        assert!(
            html.contains("<tr><td>ab</td><td>&nbsp;</td><td>&nbsp;</td></tr></tbody>"),
            "typing goes on in the cell the column was inserted from: {html}"
        );
    }

    #[gpui_kit::test]
    fn undoing_a_table_insert_from_its_cell_keeps_the_keyboard_in_the_composer(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        typist.type_text("hi ");
        insert_table(&mut typist, 1, 1);
        typist.press("secondary-z");
        assert!(
            typist.draft().lines().iter().all(|kind| !kind.is_table()),
            "the table is undone"
        );
        typist.type_text("there");
        assert_eq!(typist.value(), "hi there");
    }

    #[gpui_kit::test]
    fn undoing_a_table_insert_does_not_send_the_keyboard_to_an_older_table(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 1);
        let composer = typist.composer.clone();
        typist.act(|window, cx| composer.update(cx, |composer, cx| composer.focus(window, cx)));
        typist.type_text("hi ");
        insert_table(&mut typist, 1, 1);
        typist.press("secondary-z");
        typist.type_text("there");
        let html = typist.outgoing().html();
        assert!(
            html.contains("there") && !html.contains("there</td>"),
            "typing goes on in the composer text: {html}"
        );
    }

    #[gpui_kit::test]
    fn undo_in_a_table_brought_back_by_redo_keeps_the_keyboard_in_its_cell(
        cx: &mut TestAppContext,
    ) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 3);
        typist.press("secondary-z");
        typist.press(REDO);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let id = composer.tables.keys().next().cloned().expect("table");
                composer.focus_cell(&id, teams_core::Cell::new(0, 0), window, cx);
            });
        });
        typist.type_text("a");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::InsertColumnRight, window, cx);
            });
        });
        typist.press("secondary-z");
        typist.type_text("b");
        let html = typist.outgoing().html();
        assert!(
            html.contains("<tr><td>ab</td><td>&nbsp;</td><td>&nbsp;</td></tr></tbody>"),
            "typing goes on in the cell the column was inserted from: {html}"
        );
    }

    #[gpui_kit::test]
    fn undoing_a_last_row_delete_gives_the_keyboard_back_to_that_row(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 2, 1);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let (id, _) = composer.focused_cell(window, cx).expect("focused cell");
                composer.focus_cell(&id, teams_core::Cell::new(1, 0), window, cx);
            });
        });
        typist.type_text("x");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::DeleteRow, window, cx);
            });
        });
        typist.press("secondary-z");
        typist.type_text("y");
        let html = typist.outgoing().html();
        assert!(
            html.contains("<tbody><tr><td>&nbsp;</td></tr><tr><td>xy</td></tr></tbody>"),
            "typing goes on in the restored row: {html}"
        );
    }

    #[gpui_kit::test]
    fn redoing_a_last_row_delete_gives_the_keyboard_to_the_row_left(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 2, 1);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let (id, _) = composer.focused_cell(window, cx).expect("focused cell");
                composer.focus_cell(&id, teams_core::Cell::new(1, 0), window, cx);
            });
        });
        typist.type_text("x");
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::DeleteRow, window, cx);
            });
        });
        // The undo gives the keyboard back to the restored row; the redo takes that row away.
        typist.press("secondary-z");
        typist.press(REDO);
        typist.type_text("y");
        let html = typist.outgoing().html();
        assert!(
            html.contains("<tbody><tr><td>y</td></tr></tbody>"),
            "typing goes on in the row left: {html}"
        );
    }

    #[gpui_kit::test]
    fn a_format_switched_in_a_cell_does_not_follow_a_row_insert(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 2);
        typist.press("ctrl-b");
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.edit_table(teams_core::TableEdit::InsertRowAbove, window, cx);
            });
        });
        typist.type_text("fresh");
        assert!(
            typist.outgoing().html().contains("<tr><td>fresh</td>"),
            "{}",
            typist.outgoing().html()
        );
    }

    #[gpui_kit::test]
    fn pasted_html_keeps_its_formatting_like_teams(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(
                "<meta charset='utf-8'><p><strong>Created</strong></p>\
                 <ul><li>Agent: <code>AI__MCP__DEV</code></li></ul>\
                 <table><thead><tr><th>Check</th><th>Result</th></tr></thead>\
                 <tbody><tr><td>Sync</td><td>Ran <code>SV__X</code></td></tr></tbody></table>"
                    .to_owned(),
            )
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "Created\nAgent: AI__MCP__DEV\nCheck\tResult\nSync\tRan SV__X".to_owned(),
            ));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert_eq!(
            typist.outgoing().html(),
            "<p><b>Created</b></p><ul><li>Agent: <code>AI__MCP__DEV</code></li></ul><figure class=\"table\"><table class=\"copy-paste-table\"><thead><tr><th>Check</th><th>Result</th></tr></thead><tbody><tr><td>Sync</td><td>Ran <code>SV__X</code></td></tr></tbody></table></figure>"
        );
    }

    #[gpui_kit::test]
    fn an_image_in_pasted_html_goes_in_at_its_place(cx: &mut TestAppContext) {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let mut typist = typist(cx);
        typist.type_text("xy");
        typist.press("left");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><b>see</b> <img src=\"data:image/png;base64,{png}\">!</p>"
            ))
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("see !".to_owned()));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert_eq!(typist.value(), "xsee \u{FFFC}!y");
        let outgoing = typist.outgoing();
        assert_eq!(outgoing.images.len(), 1);
        assert_eq!(
            outgoing.html(),
            "<p>x<b>see</b> <img src=\"../hostedContents/1/$value\">!y</p>"
        );
    }

    #[gpui_kit::test]
    fn format_keys_style_the_text_in_a_table_cell(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        insert_table(&mut typist, 1, 2);
        typist.type_text("a");
        typist.press("ctrl-b");
        typist.type_text("bc");
        typist.press("tab");
        typist.type_text("xy");
        typist.press("shift-left ctrl-i");
        assert_eq!(
            typist.outgoing().html(),
            "<figure class=\"table\"><table class=\"copy-paste-table\"><tbody>\
             <tr><td>a<b>bc</b></td><td>x<i>y</i></td></tr></tbody></table></figure>"
        );
    }

    #[gpui_kit::test]
    fn ctrl_shift_v_pastes_markdown_as_plain_text(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                "**hi** there".to_owned(),
            ));
        typist.press("ctrl-shift-v");
        assert_eq!(typist.value(), "**hi** there");
        assert!(typist.draft().marks().is_empty());
    }

    #[gpui_kit::test]
    fn demo_upload_runs_to_done_and_a_file_alone_can_be_sent(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let (handle, composer) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Composer::new(app, window, cx))
            })
            .unwrap()
        });
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("plan.pdf");
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                composer.add_paths(vec![path], window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert!(composer.tray.blocks_send());
            assert!(!composer.can_send(cx));
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert!(composer.can_send(cx));
            let outgoing = composer
                .outgoing(cx)
                .expect("an attachment alone is a message");
            assert_eq!(outgoing.text(), "");
            assert_eq!(outgoing.files.len(), 1);
            assert_eq!(outgoing.files[0].name, "plan.pdf");
        });
    }

    fn attach(composer: &mut Composer, file_name: &str, cx: &mut gpui_kit::Context<Composer>) {
        let file = mcp::ProposalFile {
            name: file_name.into(),
            path: None,
            bytes: b"plan".to_vec().into(),
        };
        composer.add_proposal_files(&[file], cx);
    }

    fn attached(composer: &Composer) -> Vec<&str> {
        let items = composer.tray.items().iter();
        items.map(|item| item.name.as_str()).collect()
    }

    fn list_chats(composer: &Composer, ids: &[&str], cx: &mut gpui_kit::App) {
        let chats = ids.iter().map(|id| store::ChatRecord {
            id: (*id).to_owned(),
            ..Default::default()
        });
        let chats = chats.collect();
        composer
            .app
            .update(cx, |state, _| state.sidebar.chats = chats);
    }

    fn finish_uploads(cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn an_attached_file_waits_in_its_chat(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["chat", "other"], cx);
                composer.set_conversation("chat", window, cx);
                composer.set_text("the plan", window, cx);
                attach(composer, "plan.pdf", cx);
                assert!(composer.tray.blocks_send(), "still uploading");
                composer.set_conversation("other", window, cx);
                assert!(attached(composer).is_empty());
                assert!(!composer.can_send(cx));
                assert!(composer.has_files_elsewhere(cx));
                attach(composer, "other.pdf", cx);
                composer.set_conversation("", window, cx);
                assert!(attached(composer).is_empty(), "not in New chat either");
            });
        })
        .unwrap();
        finish_uploads(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                assert_eq!(attached(composer), ["plan.pdf"]);
                assert!(composer.can_send(cx), "the upload went on meanwhile");
                assert_eq!(composer.current_draft(cx).text(), "the plan");
                composer.submit_current(window, cx);
                composer.set_conversation("other", window, cx);
                assert_eq!(attached(composer), ["other.pdf"]);
                composer.set_conversation("chat", window, cx);
                assert!(attached(composer).is_empty(), "it was sent");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_attached_file_waits_during_an_edit_and_follows_a_new_chat_id(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["chat", "other", "new"], cx);
                composer.set_conversation("chat", window, cx);
                composer.set_text("a sent message", window, cx);
                let mut sent = composer.unsent(cx).unwrap();
                sent.edit = Some(super::super::EditPreview {
                    message_id: "1".into(),
                    excerpt: String::new(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.set_text("", window, cx);
                attach(composer, "plan.pdf", cx);
                composer.begin_edit(sent, window, cx);
                composer.set_conversation("other", window, cx);
                composer.rekey_conversation("chat", "new", false, cx);
                composer.set_conversation("chat", window, cx);
                assert!(attached(composer).is_empty());
                composer.set_conversation("new", window, cx);
                assert_eq!(attached(composer), ["plan.pdf"]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_added_to_an_edit_does_not_join_the_waiting_ones(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["chat", "other"], cx);
                composer.set_conversation("chat", window, cx);
                composer.set_text("a sent message", window, cx);
                let mut sent = composer.unsent(cx).unwrap();
                sent.edit = Some(super::super::EditPreview {
                    message_id: "1".into(),
                    excerpt: String::new(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.set_text("", window, cx);
                attach(composer, "draft.pdf", cx);
                composer.begin_edit(sent, window, cx);
                attach(composer, "edit.pdf", cx);
                assert_eq!(attached(composer), ["edit.pdf"]);
                assert!(composer.has_files_elsewhere(cx));
                composer.leave_conversation("other", None, cx);
                composer.set_conversation("other", window, cx);
                composer.set_conversation("chat", window, cx);
                assert_eq!(attached(composer), ["draft.pdf"]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_scheduled_while_another_chat_is_open_does_not_come_back(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["chat", "other"], cx);
                composer.set_conversation("chat", window, cx);
                attach(composer, "plan.pdf", cx);
            });
        })
        .unwrap();
        finish_uploads(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                begin_scheduling(composer, cx);
                attach(composer, "later.pdf", cx);
                composer.set_conversation("other", window, cx);
                composer.finish_schedule("chat", None, window, cx);
                composer.set_conversation("chat", window, cx);
                assert_eq!(attached(composer), ["later.pdf"]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn other_recipients_take_no_file_that_waited_in_a_chat(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["bob"], cx);
                composer.set_conversation("bob", window, cx);
                attach(composer, "for bob.pdf", cx);
                composer.set_conversation("", window, cx);
                composer.carry_images_into("bob".to_owned());
                composer.set_conversation("bob", window, cx);
                attach(composer, "new.pdf", cx);
                composer.tray.set_notice("not shared".into());
                composer.carry_images_into(String::new());
                composer.set_conversation("", window, cx);
                assert!(attached(composer).is_empty());
                composer.set_conversation("bob", window, cx);
                assert_eq!(attached(composer), ["for bob.pdf"]);
                assert_eq!(composer.tray.notice(), Some("not shared"));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn no_file_waits_in_a_deleted_chat(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["left", "deleted"], cx);
                composer.set_conversation("left", window, cx);
                attach(composer, "a.pdf", cx);
                composer.set_conversation("deleted", window, cx);
                attach(composer, "b.pdf", cx);
                assert!(composer.has_files_elsewhere(cx));
                list_chats(composer, &[], cx);
                composer.set_conversation("other", window, cx);
                assert!(!composer.has_files_elsewhere(cx));
                composer.set_conversation("deleted", window, cx);
                assert!(attached(composer).is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_waiting_in_a_chat_that_turned_external_is_refused_there(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                list_chats(composer, &["mixed"], cx);
                composer.set_conversation("mixed", window, cx);
                attach(composer, "plan.pdf", cx);
                composer.set_conversation("other", window, cx);
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                    app.directory.external.insert("ann".into(), None);
                });
                composer.set_conversation("mixed", window, cx);
                assert!(attached(composer).is_empty());
                assert_eq!(
                    composer.tray.notice(),
                    Some(crate::i18n::tr("attachments.files_external").as_str())
                );
            });
        })
        .unwrap();
    }

    fn demo_composer(
        cx: &mut TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<Composer>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let (handle, composer) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Composer::new(app, window, cx))
            })
            .unwrap()
        });
        (handle, composer)
    }

    fn small_png(directory: &std::path::Path) -> std::path::PathBuf {
        let path = directory.join("dot.png");
        image::RgbaImage::new(2, 2).save(&path).unwrap();
        path
    }

    #[gpui_kit::test]
    fn picking_a_new_mention_during_an_edit_skips_an_earlier_literal(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-channel-1-1", window, cx);
                composer.set_text("@Mara Lindqvist asked", window, cx);
                let mut draft = composer.compose(cx);
                draft.edit = Some(super::super::EditPreview {
                    message_id: "reply".into(),
                    excerpt: draft.text(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.begin_edit(draft, window, cx);
            });
        });
        typist.press("end");
        typist.type_text(" @Mara");
        typist.press("tab");
        let outgoing = typist.outgoing();
        let (html, placed) = teams_core::apply_mentions(&outgoing.html(), &outgoing.mentions);
        assert_eq!(
            html,
            r#"<p>@Mara Lindqvist asked <at id="0">Mara Lindqvist</at></p>"#
        );
        assert_eq!(placed.len(), 1);
    }

    #[gpui_kit::test]
    fn a_time_is_suggested_while_the_other_person_does_not_work(cx: &mut TestAppContext) {
        use super::ComposerEvent;
        use chrono::Datelike as _;
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        let (handle, composer) = demo_composer(cx);
        let chat = "demo-chat-mara";
        let tomorrow = chrono::Utc::now().date_naive().succ_opt().unwrap();
        let known = teams_core::SendSuggestion {
            hours: graph::MailboxWorkingHours {
                days: vec![tomorrow.weekday()],
                start: chrono::NaiveTime::from_hms_opt(7, 0, 0).unwrap(),
                end: chrono::NaiveTime::from_hms_opt(16, 0, 0).unwrap(),
                time_zone: Some("UTC".to_owned()),
                locale: None,
            },
            quiet_until: None,
        };
        let answer = teams_core::SendSuggestionAnswer::Known(known);
        let app = cx.update(|cx| composer.read(cx).app.clone());
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation(chat, window, cx);
                composer.set_text("Can you look at the plan?", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let redrawn = Rc::new(Cell::new(false));
        let redraws = redrawn.clone();
        let _redraws = cx.update(|cx| cx.observe(&composer, move |_, _| redraws.set(true)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.send_suggestions.keep(chat, answer);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(redrawn.get(), "the answer came after the last key press");
        let sent = Rc::new(RefCell::new(Vec::new()));
        let events = sent.clone();
        let _events = cx.update(|cx| {
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::Schedule { send_at, .. } = event {
                    events.borrow_mut().push(*send_at);
                }
            })
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation(chat, window, cx);
                composer.set_text("Hi", window, cx);
                assert_eq!(composer.suggested_send_time(cx), None);
                let short = "Is it done?";
                composer.set_text(short, window, cx);
                assert!(short.len() < 17, "the HTML around it counts too");
                assert!(composer.suggested_send_time(cx).is_some());
                composer.set_text("Can you look at the plan?", window, cx);
                let at = composer.suggested_send_time(cx).expect("a time");
                assert_eq!(at.with_timezone(&chrono::Utc).date_naive(), tomorrow);
                composer.schedule_at(at, window, cx);
                composer.fail_schedule(cx);
                assert_eq!(composer.suggested_send_time(cx), Some(at));
                composer.submit_current(window, cx);
                composer.set_text("And the other one too?", window, cx);
                assert_eq!(composer.suggested_send_time(cx), None);
            });
        })
        .unwrap();
        assert_eq!(sent.borrow().len(), 1);
    }

    #[gpui_kit::test]
    fn a_message_that_is_not_scheduled_stays_important(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc};

        use super::super::{ComposerEvent, EditPreview};
        use store::MessageImportance::{High, Normal};

        let (handle, composer) = demo_composer(cx);
        let sent = Rc::new(RefCell::new(Vec::new()));
        let events = sent.clone();
        let _events = cx.update(|cx| {
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::Schedule { outgoing, .. } = event {
                    events.borrow_mut().push(outgoing.importance);
                }
            })
        });
        let tomorrow = chrono::Local::now() + chrono::Duration::days(1);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                composer.set_text("No merges on Friday", window, cx);
                composer.set_importance(High);
                composer.schedule_at(tomorrow, window, cx);
                assert_eq!(composer.importance, Normal);
                composer.fail_schedule(cx);
                assert_eq!(composer.importance, High);

                let mut sent = composer.unsent(cx).unwrap();
                sent.importance = Normal;
                sent.edit = Some(EditPreview {
                    message_id: "m1".into(),
                    excerpt: String::new(),
                    scheduled: None,
                    post: false,
                    kept: Default::default(),
                });
                composer.schedule_at(tomorrow, window, cx);
                composer.begin_edit(sent, window, cx);
                composer.fail_schedule(cx);
                assert_eq!(composer.importance, Normal, "an edit of a sent message");
                composer.cancel_edit(window, cx);
                assert_eq!(composer.importance, High);

                composer.schedule_at(tomorrow, window, cx);
                composer.set_conversation("other-chat", window, cx);
                composer.fail_schedule(cx);
                assert_eq!(composer.importance, Normal, "the message of another chat");
            });
        })
        .unwrap();
        assert_eq!(*sent.borrow(), [Normal, Normal, Normal]);
    }

    #[gpui_kit::test]
    fn an_edit_takes_its_own_attachments_and_gives_those_of_the_draft_back(
        cx: &mut TestAppContext,
    ) {
        use super::super::{EditPreview, Outgoing};

        let (handle, composer) = demo_composer(cx);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("plan.pdf");
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        let added = directory.path().join("added.txt");
        std::fs::write(&added, b"new").unwrap();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                composer.add_paths(vec![path], window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let draft = Outgoing {
                    banner: None,
                    draft: teams_core::Draft::plain("old"),
                    subject: None,
                    mentions: Vec::new(),
                    link_preview: None,
                    replies: Vec::new(),
                    edit: Some(EditPreview {
                        message_id: "m1".into(),
                        excerpt: "old".into(),
                        scheduled: None,
                        post: false,
                        kept: Default::default(),
                    }),
                    images: Vec::new(),
                    files: Vec::new(),
                    importance: Default::default(),
                    share_in_main: false,
                    limit_replies: false,
                    cross_post_channels: Vec::new(),
                    cards: Vec::new(),
                };
                composer.set_text("half reply", window, cx);
                composer.begin_edit(draft, window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.add_app_card(
                    teams_core::OutgoingCard {
                        id: "card".to_owned(),
                        app_id: "app".to_owned(),
                        app_name: "Task Board".to_owned(),
                        app_icon: None,
                        content_type: "application/vnd.microsoft.card.adaptive".to_owned(),
                        content: "{}".to_owned(),
                    },
                    cx,
                )
            });
        });
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert!(composer.tray.items().is_empty());
            assert!(composer.outgoing(cx).unwrap().cards.is_empty());
            let outgoing = composer.outgoing(cx).unwrap();
            assert!(outgoing.files.is_empty());
            assert_eq!(outgoing.text(), "old");
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.add_paths(vec![added.clone()], window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.choose_importance(store::MessageImportance::High, window, cx);
                let outgoing = composer.outgoing(cx).unwrap();
                let names: Vec<_> = outgoing.files.iter().map(|file| &file.name).collect();
                assert_eq!(names, ["added.txt"]);
                assert_eq!(outgoing.importance, store::MessageImportance::High);
                composer.cancel_edit(window, cx);
                assert_eq!(composer.importance, store::MessageImportance::Normal);
                assert_eq!(composer.outgoing(cx).unwrap().cards.len(), 1);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.tray.items().len(), 1);
            assert!(composer.can_send(cx));
            assert_eq!(composer.outgoing(cx).unwrap().text(), "half reply");
        });
    }

    /// The keys the line below the box names, `None` while the line is not drawn.
    fn hinted_keys(typist: &mut Typist<'_>) -> Option<&'static str> {
        let mut tree = String::new();
        typist.act(|window, cx| {
            window.activate_a11y_for_test();
            window.render_frame(cx);
            tree = window
                .debug_a11y_tree_json()
                .expect("an accessibility tree");
        });
        ["shift-enter", "enter"].into_iter().find(|keys| {
            let key = crate::views::shortcuts::display_keys(keys);
            let sentence = crate::i18n::tr_with("composer.enter_hint", &[("key", &key)]);
            tree.contains(&format!("\"{sentence}\""))
        })
    }

    #[gpui_kit::test]
    fn the_hint_names_the_key_that_starts_a_new_line(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        assert_eq!(hinted_keys(&mut typist), None, "an empty box has no hint");
        typist.type_text("one");
        assert_eq!(hinted_keys(&mut typist), Some("shift-enter"));
        typist.press("shift-enter");
        typist.type_text("two");
        assert_eq!(typist.value(), "one\ntwo");

        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| composer.toggle_format_bar(window, cx));
        });
        assert_eq!(hinted_keys(&mut typist), Some("enter"));
        typist.press("enter");
        typist.type_text("three");
        assert_eq!(typist.value(), "one\ntwo\nthree");
    }

    #[gpui_kit::test]
    fn a_click_on_the_key_of_the_hint_opens_the_chat_settings(cx: &mut TestAppContext) {
        use super::super::enter_hint::ENTER_HINT_KEY_TAG;
        use crate::app_state::AppEvent;
        use state::settings_section::SettingsSection;

        let mut typist = typist(cx);
        typist.type_text("hello");
        assert!(hinted_keys(&mut typist).is_some());
        let app = typist.cx.update(|cx| typist.composer.read(cx).app.clone());
        let opened = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = opened.clone();
        let _subscription = typist.cx.update(|cx| {
            cx.subscribe(&app, move |_, event, _| {
                if matches!(event, AppEvent::Settings(SettingsSection::Chats)) {
                    seen.set(true);
                }
            })
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(typist.handle, typist.cx);
        let key = visual.debug_bounds(ENTER_HINT_KEY_TAG).expect("the key");
        visual.simulate_click(key.center(), Default::default());
        visual.run_until_parked();
        assert!(opened.get());
    }

    #[gpui_kit::test]
    fn enter_in_a_channel_post_starts_a_new_line(cx: &mut TestAppContext) {
        use gpui_kit::component::input::InputState;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            let subject = cx.new(|cx| InputState::new(window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_post_layout(Some(subject), cx)
            });
        });
        typist.type_text("Dear all,");
        typist.press("enter");
        typist.type_text("hello");
        assert_eq!(typist.value(), "Dear all,\nhello");
    }

    #[gpui_kit::test]
    fn editing_a_post_shows_and_saves_its_subject(cx: &mut TestAppContext) {
        use gpui_kit::component::input::InputState;

        use super::super::{EditPreview, Outgoing};

        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            let subject = cx.new(|cx| InputState::new(window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-channel", window, cx);
                composer.set_post_layout(Some(subject), cx);
                composer.set_post_subject("Draft subject", window, cx);
                let draft = Outgoing {
                    banner: None,
                    draft: teams_core::Draft::plain("old body"),
                    subject: Some("Release plan".into()),
                    mentions: Vec::new(),
                    link_preview: None,
                    replies: Vec::new(),
                    edit: Some(EditPreview {
                        message_id: "m1".into(),
                        excerpt: "old body".into(),
                        scheduled: None,
                        post: true,
                        kept: Default::default(),
                    }),
                    images: Vec::new(),
                    files: Vec::new(),
                    importance: Default::default(),
                    share_in_main: false,
                    limit_replies: false,
                    cross_post_channels: Vec::new(),
                    cards: Vec::new(),
                };
                composer.begin_edit(draft, window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert!(composer.post_layout());
            let outgoing = composer.outgoing(cx).unwrap();
            assert_eq!(outgoing.subject.as_deref(), Some("Release plan"));
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| composer.cancel_edit(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(
                composer.post_subject_text(cx).as_deref(),
                Some("Draft subject")
            );
        });
    }

    #[gpui_kit::test]
    fn an_edit_moves_between_thread_and_feed_without_losing_the_title(cx: &mut TestAppContext) {
        use gpui_kit::component::input::InputState;

        use super::super::{EditPreview, Outgoing};

        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            let subject = cx.new(|cx| InputState::new(window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-channel", window, cx);
                let draft = Outgoing {
                    banner: None,
                    draft: teams_core::Draft::plain("old body"),
                    subject: None,
                    mentions: Vec::new(),
                    link_preview: None,
                    replies: Vec::new(),
                    edit: Some(EditPreview {
                        message_id: "m1".into(),
                        excerpt: "old body".into(),
                        scheduled: None,
                        post: false,
                        kept: Default::default(),
                    }),
                    images: Vec::new(),
                    files: Vec::new(),
                    importance: Default::default(),
                    share_in_main: false,
                    limit_replies: false,
                    cross_post_channels: Vec::new(),
                    cards: Vec::new(),
                };
                composer.begin_edit(draft, window, cx);
                composer.edit_as_post(Some("Release plan"), window, cx);
                assert!(!composer.is_editing_post(), "a thread has no subject field");

                composer.set_post_layout(Some(subject.clone()), cx);
                composer.set_post_subject("Draft subject", window, cx);
                composer.edit_as_post(Some("Release plan"), window, cx);
                let outgoing = composer.outgoing(cx).unwrap();
                assert_eq!(outgoing.subject.as_deref(), Some("Release plan"));
                assert!(outgoing.edit.unwrap().post);

                composer.set_post_layout(None, cx);
                let outgoing = composer.outgoing(cx).unwrap();
                assert!(!outgoing.edit.unwrap().post, "the title stays as it is");

                composer.set_post_layout(Some(subject), cx);
                composer.cancel_edit(window, cx);
                assert_eq!(
                    composer.post_subject_text(cx).as_deref(),
                    Some("Draft subject")
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn draft_images_follow_only_into_the_chat_that_was_chosen(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let directory = tempfile::tempdir().unwrap();
        let path = small_png(directory.path());
        for (carry, chosen, expected) in [
            (Some("chat-a"), "chat-a", 1),
            (None, "chat-b", 0),
            (Some("chat-a"), "chat-b", 0),
        ] {
            cx.update_window(handle, |_, window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.set_conversation("", window, cx);
                    composer.add_paths(vec![path.clone()], window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                composer.update(cx, |composer, cx| {
                    if let Some(chat) = carry {
                        composer.carry_images_into(chat.to_owned());
                    }
                    composer.set_conversation(chosen, window, cx);
                });
            })
            .unwrap();
            cx.update(|cx| assert_eq!(composer.read(cx).tray.items().len(), expected));
        }
    }

    #[gpui_kit::test]
    fn a_quote_removed_while_scheduling_keeps_the_message(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat", window, cx);
                composer.set_text("later", window, cx);
                let quote = crate::outgoing::ReplyPreview {
                    message_id: "1".into(),
                    author: "Ada".into(),
                    excerpt: "question".into(),
                };
                composer.add_reply(quote, cx);
                let content = super::super::schedule::scheduled_content(&composer.compose(cx));
                composer.scheduling = Some(content.clone());
                composer.retain_replies(|_| false, cx);
                composer.finish_schedule("chat", None, window, cx);
                assert_eq!(composer.current_draft(cx).text(), "later");

                composer.scheduling = Some((content.0, Vec::new(), Vec::new()));
                composer.finish_schedule("chat", None, window, cx);
                assert!(composer.current_draft(cx).is_blank());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_scheduled_message_with_files_needs_no_text(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let file = teams_core::FileReference {
            attachment_id: "f1".into(),
            content_url: "https://contoso.sharepoint.com/plan.docx".into(),
            name: "plan.docx".into(),
        };
        for (files, sendable) in [(vec![file], true), (Vec::new(), false)] {
            let content = teams_core::compose_content_with_files(
                "<p>see attached</p>",
                &[],
                Default::default(),
                &files,
            )
            .unwrap();
            let send_at = chrono::Utc::now() + chrono::Duration::hours(1);
            let draft = teams_core::ScheduledDraft {
                id: "later".into(),
                client_message_id: "client".into(),
                inner_thread_id: "chat".into(),
                send_at,
                html: content.html,
                properties: content.properties,
                delivery_state: None,
            };
            cx.update_window(handle, |_, window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.set_conversation("chat", window, cx);
                    let mut outgoing = crate::scheduled_rows::scheduled_outgoing(&draft);
                    outgoing.edit = Some(super::super::EditPreview {
                        message_id: draft.id.clone(),
                        excerpt: String::new(),
                        scheduled: Some(send_at),
                        post: false,
                        kept: Default::default(),
                    });
                    composer
                        .app
                        .update(cx, |state, _| state.scheduled = vec![draft]);
                    composer.begin_edit(outgoing, window, cx);
                    composer.set_text("", window, cx);
                    assert_eq!(composer.can_send(cx), sendable);
                    composer.cancel_edit(window, cx);
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn scheduling_clears_the_rekeyed_message_but_keeps_the_target_draft(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("new", window, cx);
                composer.set_text("keep this", window, cx);
                composer.set_conversation("old", window, cx);
                composer.set_text("later", window, cx);
                composer.scheduling = Some(super::super::schedule::scheduled_content(
                    &composer.compose(cx),
                ));
                composer.scheduling_for = Some("old".into());
                let store = composer.app.read(cx).store.clone();
                let recovered = teams_core::RecoveredChat {
                    conversation_id: "new".into(),
                    kept_target_draft: store.rekey_chat("old", "new").unwrap(),
                };
                composer.finish_schedule("old", Some(&recovered), window, cx);
                assert_eq!(composer.conversation_id.as_deref(), Some("new"));
                assert_eq!(composer.current_draft(cx).text(), "keep this");
                assert_eq!(store.draft("new").unwrap().unwrap().preview, "keep this");
                assert!(store.draft("old").unwrap().is_none());

                composer.set_text("keep this and more", window, cx);
                composer.set_conversation("old", window, cx);
                assert_eq!(
                    store.draft("new").unwrap().unwrap().preview,
                    "keep this and more"
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_thread_can_be_scheduled_in_a_channel_but_not_in_a_chat(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        let (handle, composer) = demo_composer(cx);
        let (chat, channel, notes) = (
            "demo-chat-release",
            "demo-channel-1-1",
            teams_core::NOTES_CHAT_ID,
        );
        let cases = [
            (chat, None, None),
            (chat, Some("root"), Some("blocked_chat_thread")),
            (channel, None, None),
            (channel, Some("root"), None),
            (notes, None, Some("blocked_notes")),
            (notes, Some("root"), Some("blocked_notes")),
            ("", None, Some("blocked_new_chat")),
        ];
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                crate::demo::seed(&composer.app.read(cx).store);
                for (conversation, thread, blocker) in cases {
                    composer.set_conversation_thread(conversation, thread, window, cx);
                    composer.set_text("later", window, cx);
                    let blocker =
                        blocker.map(|key| crate::i18n::tr(&format!("composer.schedule.{key}")));
                    assert_eq!(
                        composer.schedule_blocker(cx),
                        blocker,
                        "{conversation:?} {thread:?}"
                    );
                }
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_sharepoint_link_says_who_cannot_open_it_until_they_may(cx: &mut TestAppContext) {
        const LINK: &str = "https://contoso.sharepoint.com/:w:/s/team/plan";
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                crate::demo::seed(&composer.app.read(cx).store);
                let text = |composer: &Composer| composer.link.access.text();
                for (conversation, written, shown) in [
                    ("demo-chat-release", LINK, true),
                    ("demo-chat-release", "https://example.com/plan", false),
                    ("demo-channel-1-1", LINK, false),
                ] {
                    composer.set_conversation_thread(conversation, None, window, cx);
                    composer.set_text(written, window, cx);
                    assert_eq!(text(composer).is_some(), shown, "{conversation} {written}");
                }
                composer.set_conversation_thread("demo-chat-release", None, window, cx);
                composer.set_text(LINK, window, cx);
                composer.grant_link_access(teams_core::ShareRole::Read, cx);
                assert_eq!(text(composer), None);
                composer.set_text(&format!("https://example.com and {LINK}"), window, cx);
                assert_eq!(text(composer), None);
                composer.set_text("", window, cx);
                composer.set_text(LINK, window, cx);
                assert!(text(composer).is_some());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_time_takes_back_the_choice_of_thread_and_channel(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                crate::demo::seed(&composer.app.read(cx).store);
                composer.set_conversation_thread("demo-channel-1-1", Some("root"), window, cx);
                composer.set_text("later", window, cx);
                composer.set_share_in_main(true, cx);
                assert_eq!(composer.schedule_blocker(cx), None);
                composer.open_schedule_picker(cx);
                assert!(composer.shares_in_main(), "no time is chosen yet");
                composer.activate_schedule_row(window, cx);
                assert!(composer.is_scheduling());
                assert!(!composer.shares_in_main());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_reply_scheduled_in_one_thread_leaves_the_drafts_of_the_others(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                composer.set_conversation("channel", window, cx);
                composer.set_text("new post", window, cx);
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                composer.set_text("same words", window, cx);
                begin_scheduling(composer, cx);
                // A stored draft leaves the files of the message out.
                composer.scheduling.as_mut().unwrap().2 = vec!["f1".into()];
                composer.set_conversation_thread("channel", Some("b"), window, cx);
                composer.set_text("same words", window, cx);

                composer.finish_schedule("channel", None, window, cx);
                assert_eq!(composer.current_draft(cx).text(), "same words");
                assert!(store.draft("channel;messageid=a").unwrap().is_none());
                assert_eq!(store.draft("channel").unwrap().unwrap().preview, "new post");
            });
        })
        .unwrap();
    }

    fn begin_scheduling(composer: &mut Composer, cx: &gpui_kit::App) {
        composer.scheduling = Some(super::super::schedule::scheduled_content(
            &composer.compose(cx),
        ));
        composer.scheduling_for = composer.conversation_id.clone();
        composer.scheduling_thread = composer.draft_thread.clone();
    }

    #[gpui_kit::test]
    fn text_typed_after_scheduling_survives_a_move_to_another_thread(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                composer.set_text("later", window, cx);
                begin_scheduling(composer, cx);
                composer.set_text("later and more", window, cx);
                composer.set_conversation_thread("channel", Some("b"), window, cx);
                composer.finish_schedule("channel", None, window, cx);
                let kept = store.draft("channel;messageid=a").unwrap().unwrap();
                assert_eq!(kept.preview, "later and more");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_subject_added_after_scheduling_keeps_the_post_draft(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                let subject = cx.new(|cx| super::super::InputState::new(window, cx));
                composer.set_post_layout(Some(subject.clone()), cx);
                composer.set_conversation("channel", window, cx);
                composer.set_text("later", window, cx);
                begin_scheduling(composer, cx);
                subject.update(cx, |input, cx| input.set_value("Plan", window, cx));
                composer.leave_conversation("other", None, cx);
                composer.set_conversation("other", window, cx);
                composer.finish_schedule("channel", None, window, cx);
                assert!(store.draft("channel").unwrap().is_some());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_box_without_changes_leaves_the_draft_of_another_window(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                let key = "channel;messageid=a";
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                composer.set_text("typed in the call pane", window, cx);
                composer.save_draft_now(cx);
                let written = store.draft(key).unwrap().unwrap();
                store.delete_draft(key).unwrap();
                composer.set_conversation("channel", window, cx);
                let other_window_writes = || {
                    store
                        .save_draft(&store::DraftRecord {
                            updated_at: chrono::Utc::now(),
                            ..written.clone()
                        })
                        .unwrap()
                };
                let preview = || store.draft(key).unwrap().map(|draft| draft.preview);
                let theirs = Some("typed in the call pane".to_owned());

                // Never touched.
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                other_window_writes();
                composer.set_conversation("channel", window, cx);
                assert_eq!(preview(), theirs);

                // Emptied, and that is stored already.
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                composer.set_text("mine", window, cx);
                composer.save_draft_now(cx);
                composer.set_text("", window, cx);
                composer.save_draft_now(cx);
                assert_eq!(preview(), None);
                other_window_writes();
                composer.set_conversation("channel", window, cx);
                assert_eq!(preview(), theirs);

                // Loaded with text that the other window sends meanwhile.
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                composer.set_text("mine", window, cx);
                composer.set_conversation("channel", window, cx);
                composer.set_conversation_thread("channel", Some("a"), window, cx);
                assert_eq!(composer.current_draft(cx).text(), "mine");
                store.delete_draft(key).unwrap();
                composer.set_conversation("channel", window, cx);
                assert_eq!(preview(), None);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_draft_cleared_just_before_a_rekey_stays_cleared(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                composer.set_conversation("old", window, cx);
                composer.set_text("saved", window, cx);
                composer.save_draft_now(cx);
                composer.set_text("", window, cx);
                composer.schedule_draft_save(cx);
                let kept = store.rekey_chat("old", "new").unwrap();
                composer.rekey_conversation("old", "new", kept, cx);
                assert!(store.draft("new").unwrap().is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_new_chat_that_lands_in_one_with_a_draft_keeps_that_draft(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let store = composer.app.read(cx).store.clone();
                let preview = |store: &store::Store| store.draft("known").unwrap().unwrap().preview;
                composer.set_conversation("known", window, cx);
                composer.set_text("keep this", window, cx);
                composer.set_conversation("", window, cx);
                composer.set_text("follow up", window, cx);
                composer.keep_target_draft("known");
                composer.carry_images_into("known".into());
                composer.set_conversation("known", window, cx);
                assert_eq!(composer.current_draft(cx).text(), "follow up");
                composer.save_draft_now(cx);
                assert_eq!(preview(&store), "keep this");

                composer.submit_current(window, cx);
                assert_eq!(composer.current_draft(cx).text(), "keep this");
                composer.set_text("keep this and more", window, cx);
                composer.set_conversation("other", window, cx);
                assert_eq!(preview(&store), "keep this and more");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn each_conversation_keeps_its_own_draft(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat-a", window, cx);
                composer.set_text("**hello** there", window, cx);
                composer.set_conversation("chat-b", window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert!(composer.draft.is_blank());
            let stored = composer
                .app
                .read(cx)
                .store
                .draft("chat-a")
                .unwrap()
                .unwrap();
            assert_eq!(stored.preview, "hello there");
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("other", window, cx);
                composer.set_conversation("chat-a", window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.draft.text(), "hello there");
            assert!(composer.draft.to_html().contains("<b>"));
            assert!(
                composer
                    .app
                    .read(cx)
                    .store
                    .draft("chat-b")
                    .unwrap()
                    .is_some()
            );
        });
    }

    #[gpui_kit::test]
    fn only_a_new_post_of_a_channel_can_limit_who_replies(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};

        use super::super::plus_menu::PlusAction;
        use super::super::reply_limit::REPLY_LIMIT_TAGS;

        const CHANNEL: &str = "demo-channel-1-2";
        let (handle, composer) = placed_composer(true, cx);
        cx.update(|cx| {
            let app = composer.read(cx).app.clone();
            crate::demo::seed(&app.read(cx).store);
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let click = |visual: &mut VisualTestContext, tag: &'static str| {
            visual.run_until_parked();
            let row = visual.debug_bounds(tag)?;
            visual.simulate_click(row.center(), Modifiers::default());
            visual.run_until_parked();
            Some(())
        };
        let mut choose = |chat: &str, visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                composer.update(cx, |composer, cx| {
                    composer.set_conversation(chat, window, cx);
                    composer.set_text("hello", window, cx);
                    composer.plus_menu = true;
                    cx.notify();
                });
            });
            click(visual, PlusAction::WhoCanReply.tag())?;
            click(visual, REPLY_LIMIT_TAGS[1])
        };
        assert!(choose("demo-chat-mara", &mut visual).is_none());
        assert!(choose(CHANNEL, &mut visual).is_some());
        visual.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                assert!(composer.unsent(cx).unwrap().limit_replies);
                composer.set_conversation("demo-chat-mara", window, cx);
                assert!(!composer.limits_replies(cx));
                composer.set_conversation(CHANNEL, window, cx);
                assert!(composer.unsent(cx).unwrap().limit_replies);
                composer.set_conversation_thread(CHANNEL, Some("root"), window, cx);
                assert!(!composer.limits_replies(cx));
            });
        });
    }

    #[gpui_kit::test]
    fn a_post_draft_keeps_subject_and_banner_across_a_channel_switch(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui_kit::component::input::InputState;

        use super::super::ComposerEvent;

        let (handle, composer) = demo_composer(cx);
        let restored = Rc::new(RefCell::new(Vec::new()));
        cx.update_window(handle, |_, window, cx| {
            let seen = restored.clone();
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::RestorePost(subject) = event {
                    seen.borrow_mut().push(subject.clone());
                }
            })
            .detach();
            let subject = cx.new(|cx| InputState::new(window, cx));
            subject.update(cx, |input, cx| input.set_value("Code freeze", window, cx));
            composer.update(cx, |composer, cx| {
                composer.set_conversation("channel-a", window, cx);
                composer.set_post_layout(Some(subject), cx);
                composer.toggle_announcement(window, cx);
                let headline = composer.announcement.as_ref().unwrap().headline.clone();
                headline.update(cx, |input, cx| input.set_value("Release 43", window, cx));
                composer.leave_conversation("channel-b", None, cx);
                composer.set_post_layout(None, cx);
                composer.set_conversation("channel-b", window, cx);
                composer.set_conversation("channel-a", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let composer = composer.read(cx);
            let draft = composer.announcement.as_ref().unwrap();
            assert_eq!(draft.headline.read(cx).value().as_ref(), "Release 43");
            assert_eq!(*restored.borrow(), vec![Some("Code freeze".to_owned())]);
        });
    }

    #[gpui_kit::test]
    fn sending_clears_the_stored_draft_and_a_blank_composer_deletes_it(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat-a", window, cx);
                composer.set_text("hi", window, cx);
                composer.save_draft_now(cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            assert!(
                composer
                    .read(cx)
                    .app
                    .read(cx)
                    .store
                    .draft("chat-a")
                    .unwrap()
                    .is_some()
            );
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| composer.submit_current(window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            assert!(
                composer
                    .read(cx)
                    .app
                    .read(cx)
                    .store
                    .draft("chat-a")
                    .unwrap()
                    .is_none()
            );
        });
    }

    #[gpui_kit::test]
    fn a_draft_target_change_drops_the_files_of_the_old_target_and_keeps_images(
        cx: &mut TestAppContext,
    ) {
        let (handle, composer) = demo_composer(cx);
        let directory = tempfile::tempdir().unwrap();
        let png = small_png(directory.path());
        let pdf = directory.path().join("plan.pdf");
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("bob-chat", window, cx);
                composer.add_paths(vec![png, pdf], window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(composer.read(cx).tray.items().len(), 2));
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.carry_images_into(String::new());
                composer.set_conversation("", window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.tray.items().len(), 1);
            assert_eq!(composer.tray.items()[0].name, "dot.png");
            assert_eq!(
                composer.destination(cx),
                crate::views::attachment_tray::Destination::NewChat
            );
        });
    }

    #[gpui_kit::test]
    fn a_large_pasted_screenshot_in_a_chat_stays_inline_like_teams(cx: &mut TestAppContext) {
        use gpui_kit::{Image, ImageFormat};

        use crate::views::attachment_tray::ItemKind;

        let (handle, composer) = demo_composer(cx);
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.resize(3 * 1024 * 1024, 0);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("demo-chat", window, cx);
                let pasted = Image::from_bytes(ImageFormat::Png, bytes);
                composer.add_pasted_image(pasted, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let items = composer.read(cx).tray.items();
            assert_eq!(items.len(), 1);
            assert!(matches!(items[0].kind, ItemKind::Image { .. }));
        });
    }

    #[gpui_kit::test]
    fn two_quick_pastes_both_land(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let item = gpui_kit::ClipboardItem::new_string("hello".to_owned());
        super::super::upload::TEST_CLIPBOARD_HTML
            .with(|html| *html.borrow_mut() = Some("<p><b>hello</b></p>".to_owned()));
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat-a", window, cx);
                composer.paste(&item, window, cx);
                composer.paste(&item, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        cx.update(|cx| assert_eq!(composer.read(cx).draft.text(), "hellohello"));
    }

    #[gpui_kit::test]
    fn a_paste_after_markdown_mode_is_switched_on_stays_plain(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let item = gpui_kit::ClipboardItem::new_string("bold".to_owned());
        super::super::upload::TEST_CLIPBOARD_HTML
            .with(|html| *html.borrow_mut() = Some("<p><b>bold</b></p>".to_owned()));
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_conversation("chat-a", window, cx);
                composer.paste(&item, window, cx);
                let app = composer.app.clone();
                app.update(cx, |state, _| state.markdown_mode = true);
            });
        })
        .unwrap();
        cx.run_until_parked();
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.draft.text(), "bold");
            assert!(composer.draft.marks().is_empty());
        });
    }

    const ONE_BY_ONE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    #[gpui_kit::test]
    fn an_image_pasted_after_bold_text_is_not_bold(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><b>bold</b><img src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\">plain</p>"
            ))
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("boldplain".to_owned()));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert_eq!(
            typist.outgoing().html(),
            "<p><b>bold</b><img src=\"../hostedContents/1/$value\">plain</p>",
            "image immediately following <b>bold</b> must not be wrapped inside <b>"
        );
    }

    #[gpui_kit::test]
    fn an_image_only_paste_into_a_scheduled_message_pastes_its_text(cx: &mut TestAppContext) {
        use super::super::{EditPreview, Outgoing};

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                let draft = Outgoing {
                    banner: None,
                    draft: teams_core::Draft::plain("keep this"),
                    subject: None,
                    mentions: Vec::new(),
                    link_preview: None,
                    replies: Vec::new(),
                    edit: Some(EditPreview {
                        message_id: "m1".into(),
                        excerpt: "keep this".into(),
                        scheduled: Some(chrono::Utc::now()),
                        post: false,
                        kept: Default::default(),
                    }),
                    images: Vec::new(),
                    files: Vec::new(),
                    importance: Default::default(),
                    share_in_main: false,
                    limit_replies: false,
                    cross_post_channels: Vec::new(),
                    cards: Vec::new(),
                };
                composer.begin_edit(draft, window, cx);
            });
        });
        typist.press("secondary-a");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><img alt=\"logo\" src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\"></p>"
            ))
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("logo".to_owned()));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert_eq!(
            typist.value(),
            "logo",
            "pasting an image-only HTML snippet while editing a scheduled message (where images cannot be added) wiped the selection to {:?} instead of keeping or falling back to plain text",
            typist.value()
        );
    }

    #[gpui_kit::test]
    fn a_meeting_chat_with_an_outsider_hides_the_attach_button(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        use super::super::attach_menu::ATTACH_BUTTON_TAG;
        use crate::views::attachment_tray::Destination;

        let (handle, composer) = demo_composer(cx);
        cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("mixed".to_owned());
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        kind: "meeting".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                    app.directory.external.insert("ann".into(), None);
                });
            })
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| window.render_frame(cx));
        assert!(visual.debug_bounds(ATTACH_BUTTON_TAG).is_none());
        composer.read_with(&visual, |composer, cx| {
            assert_eq!(
                composer.destination(cx),
                Destination::ExternalChat,
                "a dropped or pasted file still gets the reason"
            );
        });
    }

    #[gpui_kit::test]
    fn a_chat_not_stored_yet_hides_the_attach_button_once_a_sync_finds_an_outsider(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::VisualTestContext;

        use super::super::attach_menu::ATTACH_BUTTON_TAG;
        use crate::views::attachment_tray::Destination;

        let (handle, composer) = demo_composer(cx);
        cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("fresh".to_owned());
                composer.app.update(cx, |app, _| app.sidebar.chats.clear());
            })
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual.debug_bounds(ATTACH_BUTTON_TAG).is_some(),
            "members are unknown until the sync stores the chat"
        );
        composer.update(&mut visual, |composer, cx| {
            composer.app.update(cx, |app, cx| {
                app.sidebar.chats = vec![store::ChatRecord {
                    id: "fresh".into(),
                    members: vec![store::MemberRecord {
                        user_id: Some("ann".into()),
                        display_name: "Ann".into(),
                    }],
                    ..Default::default()
                }];
                app.directory.external.insert("ann".into(), None);
                cx.emit(crate::app_state::AppEvent::Sidebar);
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(visual.debug_bounds(ATTACH_BUTTON_TAG).is_none());
        composer.read_with(&visual, |composer, cx| {
            assert_eq!(composer.destination(cx), Destination::ExternalChat);
        });
    }

    /// The message box at the bottom of the window, as in a chat, or at its top, as in a channel.
    struct Placed {
        composer: gpui_kit::Entity<Composer>,
        bottom: bool,
    }

    impl gpui_kit::Render for Placed {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{ParentElement as _, Styled as _, prelude::FluentBuilder as _};

            gpui_kit::div()
                .size_full()
                .flex()
                .flex_col()
                .when(self.bottom, |page| page.justify_end())
                .child(self.composer.clone())
        }
    }

    fn placed_composer(
        bottom: bool,
        cx: &mut TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<Composer>) {
        let (_, composer) = demo_composer(cx);
        let (handle, host) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let app = composer.read(cx).app.clone();
                let composer = cx.new(|cx| Composer::new(app, window, cx));
                cx.new(|_| Placed { composer, bottom })
            })
            .unwrap()
        });
        let composer = cx.read(|cx| host.read(cx).composer.clone());
        (handle, composer)
    }

    const FORMAT_MENUS: [&str; 5] = [
        "composer/format-Highlight",
        "composer/format-FontColor",
        "composer/format-FontSize",
        "composer/format-ParagraphStyle",
        "composer/format-Table",
    ];

    /// Clicks a button and tells which menus are open afterwards.
    fn click_menu_button(
        composer: &gpui_kit::Entity<Composer>,
        visual: &mut gpui_kit::VisualTestContext,
        tag: &'static str,
    ) -> super::super::menu_press::OpenMenus {
        visual.update(|window, cx| window.render_frame(cx));
        let button = visual.debug_bounds(tag).unwrap_or_else(|| panic!("{tag}"));
        visual.simulate_click(button.center(), Default::default());
        visual.run_until_parked();
        composer.read_with(visual, |composer, _| composer.open_menus())
    }

    #[gpui_kit::test]
    fn a_second_click_on_its_button_closes_a_menu(cx: &mut TestAppContext) {
        use super::super::attach_menu::ATTACH_BUTTON_TAG;
        use super::super::menu_press::OpenMenus;
        use super::super::plus_menu::COMPOSER_PLUS_TAG;
        use super::super::rewrite::ADJUST_CHIP_TAG;

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, cx| {
            composer.conversation_id = Some("chat".to_owned());
            composer.app.update(cx, |app, _| {
                app.sidebar.chats = vec![store::ChatRecord {
                    id: "chat".into(),
                    ..Default::default()
                }];
            });
            composer.set_format_bar(true, cx);
        });
        let other_menus = [COMPOSER_PLUS_TAG, ATTACH_BUTTON_TAG];
        // The Copilot row hides the other buttons, so its menu comes last.
        let tags = other_menus.into_iter().chain(FORMAT_MENUS);
        for tag in tags.chain([ADJUST_CHIP_TAG]) {
            if tag == ADJUST_CHIP_TAG {
                composer.update_in(&mut visual, |composer, window, cx| {
                    composer.open_rewrite(window, cx)
                });
            }
            for _ in 0..2 {
                let opened = click_menu_button(&composer, &mut visual, tag);
                assert_ne!(opened, OpenMenus::default(), "{tag} opens");
                let closed = click_menu_button(&composer, &mut visual, tag);
                assert_eq!(closed, OpenMenus::default(), "{tag} closes");
            }
        }
    }

    #[gpui_kit::test]
    fn a_format_menu_leaves_its_button_free_at_the_top_of_a_window(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;

        let (handle, composer) = placed_composer(false, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, cx| {
            composer.set_format_bar(true, cx)
        });
        for tag in FORMAT_MENUS {
            let opened = click_menu_button(&composer, &mut visual, tag);
            assert_ne!(opened, OpenMenus::default(), "{tag} opens");
            let closed = click_menu_button(&composer, &mut visual, tag);
            assert_eq!(closed, OpenMenus::default(), "{tag} closes");
        }
    }

    fn plus_menu_is_in_the_window(bottom: bool, cx: &mut TestAppContext) {
        use super::super::COMPOSER_INPUT_TAG;
        use super::super::plus_menu::{COMPOSER_PLUS_TAG, PLUS_MENU_TAG};

        let (handle, composer) = placed_composer(bottom, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, _| {
            composer.conversation_id = Some("chat".to_owned())
        });
        assert!(click_menu_button(&composer, &mut visual, COMPOSER_PLUS_TAG).plus);
        visual.update(|window, cx| window.render_frame(cx));
        let menu = visual.debug_bounds(PLUS_MENU_TAG).unwrap();
        let height = visual.update(|window, _| window.viewport_size().height);
        assert!(menu.top() >= gpui_kit::px(0.) && menu.bottom() <= height);
        let input = visual.debug_bounds(COMPOSER_INPUT_TAG).unwrap();
        assert_eq!(menu.bottom() <= input.top(), bottom);
    }

    #[gpui_kit::test]
    fn a_menu_opens_above_a_box_at_the_bottom(cx: &mut TestAppContext) {
        plus_menu_is_in_the_window(true, cx);
    }

    #[gpui_kit::test]
    fn a_menu_opens_below_a_box_at_the_top(cx: &mut TestAppContext) {
        plus_menu_is_in_the_window(false, cx);
    }

    #[gpui_kit::test]
    fn a_click_on_another_button_moves_to_its_menu(cx: &mut TestAppContext) {
        use super::super::format_menus::FormatPopup;

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, cx| {
            composer.set_format_bar(true, cx)
        });
        for (tag, popup) in [
            ("composer/format-Highlight", FormatPopup::Highlight),
            ("composer/format-FontColor", FormatPopup::FontColor),
            ("composer/format-Highlight", FormatPopup::Highlight),
        ] {
            let open = click_menu_button(&composer, &mut visual, tag);
            assert_eq!(open.format_popup, Some(popup));
        }
    }

    #[gpui_kit::test]
    fn a_menu_within_more_options_closes_first(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, cx| {
            composer.set_format_bar(true, cx)
        });
        for height in [900., 650., 600.] {
            visual.simulate_resize(gpui_kit::size(gpui_kit::px(420.), gpui_kit::px(height)));
            let mut click = |tag| click_menu_button(&composer, &mut visual, tag);
            assert!(click("composer/format-More").format_overflow);
            // The first and the last row with a menu.
            for tag in ["composer/format-ParagraphStyle", "composer/format-Table"] {
                let opened = click(tag);
                assert!(
                    opened.format_popup.is_some() || opened.table_picker,
                    "{tag} opens at {height}"
                );
                let after = click(tag);
                assert!(
                    after.format_popup.is_none() && !after.table_picker && after.format_overflow,
                    "{tag} closes at {height}"
                );
            }
            assert_eq!(click("composer/format-More"), OpenMenus::default());
        }
    }

    #[gpui_kit::test]
    fn an_edit_has_the_pictures_of_the_message_in_its_text(cx: &mut TestAppContext) {
        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let urls = ["https://pictures.example/a", "https://pictures.example/b"];
        let elements = urls.map(|url| format!("<img src=\"{url}\">"));
        let picture = |index: usize| {
            crate::outgoing::OutgoingImage::Remote(super::super::RemoteImage {
                kind: crate::remote_image::RemoteKind::Sent(elements[index].clone()),
                url: urls[index].into(),
                title: String::new(),
                width: 0,
                height: 0,
            })
        };
        composer.update_in(&mut visual, |composer, window, cx| {
            // A personal account can add nothing, and still keeps what is there.
            composer.app.update(cx, |app, _| app.mode.demo = false);
            assert!(composer.app.read(cx).engine.is_none());
            let mut sent = composer.compose(cx);
            sent.draft = teams_core::Draft::plain("\u{FFFC}\n\u{FFFC}");
            sent.images = vec![picture(0), picture(1)];
            sent.edit = Some(super::super::EditPreview {
                message_id: "1".into(),
                excerpt: String::new(),
                scheduled: None,
                post: false,
                kept: super::super::KeptAttachments {
                    placed: urls.map(str::to_owned).to_vec(),
                    files: false,
                    ..Default::default()
                },
            });
            composer.begin_edit(sent, window, cx);
            let html = composer.outgoing(cx).expect("needs no text").html();
            assert!(html.find(&elements[0]) < html.find(&elements[1]), "{html}");
            let ids = composer.live_image_ids(cx);
            composer.remove_image_token(ids[0], window, cx);
        });
        visual.run_until_parked();
        composer.update_in(&mut visual, |composer, window, cx| {
            let outgoing = composer.outgoing(cx).expect("one picture is left");
            assert!(!outgoing.html().contains(&elements[0]));
            assert!(outgoing.html().contains(&elements[1]));
            assert_eq!(outgoing.extras().placed_pictures[..2], urls);
            let ids = composer.live_image_ids(cx);
            composer.remove_image_token(ids[0], window, cx);
        });
        visual.run_until_parked();
        composer.read_with(&visual, |composer, cx| {
            assert!(composer.outgoing(cx).is_none(), "nothing is left to save");
        });
    }

    #[gpui_kit::test]
    fn escape_closes_the_emoji_window_and_keeps_the_edit(cx: &mut TestAppContext) {
        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(700.), gpui_kit::px(900.)));
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.set_text("a sent message", window, cx);
            let mut sent = composer.unsent(cx).unwrap();
            sent.edit = Some(super::super::EditPreview {
                message_id: "1".into(),
                excerpt: String::new(),
                scheduled: None,
                post: false,
                kept: Default::default(),
            });
            composer.begin_edit(sent, window, cx);
        });
        visual.update(|window, cx| window.render_frame(cx));
        let picker = composer.read_with(&visual, |composer, _| composer.fun_picker.clone());
        click_menu_button(&composer, &mut visual, "composer/fun");
        assert!(visual.update(|_, cx| picker.read(cx).is_open(cx)));
        for editing in [true, false] {
            visual.simulate_keystrokes("escape");
            assert!(!visual.update(|_, cx| picker.read(cx).is_open(cx)));
            let edit = composer.read_with(&visual, |composer, _| composer.editing.is_some());
            assert_eq!(edit, editing);
        }
    }

    #[gpui_kit::test]
    fn escape_closes_one_format_menu_after_the_other(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(420.), gpui_kit::px(900.)));
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.set_format_bar(true, cx);
            composer.focus(window, cx);
        });
        click_menu_button(&composer, &mut visual, "composer/format-More");
        click_menu_button(&composer, &mut visual, "composer/format-ParagraphStyle");
        visual.simulate_keystrokes("escape");
        let open = composer.read_with(&visual, |composer, _| composer.open_menus());
        assert!(open.format_popup.is_none() && open.format_overflow);
        visual.simulate_keystrokes("escape");
        let open = composer.read_with(&visual, |composer, _| composer.open_menus());
        assert_eq!(open, OpenMenus::default());
    }

    /// A table menu left behind unseen would take the next Enter and delete a column.
    #[gpui_kit::test]
    fn escape_closes_a_table_menu_before_the_more_options_around_it(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;
        use super::super::table::{TableLineMenu, TableMenu};

        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.set_format_bar(true, cx);
            composer.focus(window, cx);
            composer.format_overflow = true;
            composer.table_menu = Some(TableMenu::new(TableLineMenu::Remove));
        });
        visual.update(|window, cx| window.render_frame(cx));
        visual.simulate_keystrokes("escape");
        let open = composer.read_with(&visual, |composer, _| composer.open_menus());
        assert!(open.table_menu.is_none() && open.format_overflow);
        visual.simulate_keystrokes("escape");
        let open = composer.read_with(&visual, |composer, _| composer.open_menus());
        assert_eq!(open, OpenMenus::default());
    }

    #[gpui_kit::test]
    fn a_right_click_on_a_link_opens_the_menu(cx: &mut TestAppContext) {
        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| {
            composer.update(cx, |composer, cx| {
                let end = composer
                    .draft
                    .insert_link(0, "the release notes", "https://a.b");
                composer.commit(Some(end), window, cx);
            })
        });
        visual.update(|window, cx| window.render_frame(cx));
        let input = visual
            .debug_bounds(super::super::COMPOSER_INPUT_TAG)
            .unwrap();
        let position = gpui_kit::point(input.left() + gpui_kit::px(20.), input.center().y);
        let right = gpui_kit::MouseButton::Right;
        visual.simulate_mouse_down(position, right, Default::default());
        visual.simulate_mouse_up(position, right, Default::default());
        visual.run_until_parked();
        composer.read_with(&visual, |composer, cx| {
            let cursor = composer.selection(cx);
            assert!(cursor.is_empty() && cursor.start < 17);
            assert!(composer.draft.link_around(&cursor).is_some());
        });
    }

    #[gpui_kit::test]
    fn a_second_click_on_the_link_button_closes_its_field(cx: &mut TestAppContext) {
        let (handle, composer) = placed_composer(true, cx);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        composer.update(&mut visual, |composer, cx| {
            composer.set_format_bar(true, cx)
        });
        for open in [true, false, true] {
            click_menu_button(&composer, &mut visual, "composer/format-Link");
            let shown = composer.read_with(&visual, |composer, _| composer.link_editor.is_some());
            assert_eq!(shown, open);
        }
    }

    #[gpui_kit::test]
    fn a_second_click_closes_the_language_menu_of_a_code_block(cx: &mut TestAppContext) {
        use super::super::code_language::CODE_LANGUAGE_TAG;
        use super::super::menu_press::OpenMenus;

        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text("a");
        let composer = typist.composer.clone();
        let mut visual = gpui_kit::VisualTestContext::from_window(typist.handle, typist.cx);
        let opened = click_menu_button(&composer, &mut visual, CODE_LANGUAGE_TAG);
        assert_eq!(opened.code_language, Some(0));
        let closed = click_menu_button(&composer, &mut visual, CODE_LANGUAGE_TAG);
        assert_eq!(closed, OpenMenus::default());
    }

    #[gpui_kit::test]
    fn a_format_menu_without_its_toolbar_takes_no_escape(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("hello");
        let composer = typist.composer.clone();
        for (selected, closes) in [(0..5, true), (5..5, false)] {
            typist.act(|_, cx| {
                composer.update(cx, |composer, cx| {
                    composer
                        .input
                        .update(cx, |input, cx| input.set_selected_range(selected, cx));
                    composer.format_popup = Some(super::super::format_menus::FormatPopup::FontSize);
                    assert_eq!(composer.close_format_menu(cx), closes);
                    assert!(composer.format_popup.is_none());
                })
            });
        }
    }

    #[gpui_kit::test]
    fn a_second_click_closes_the_table_menus_of_the_format_bar(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        insert_table(&mut typist, 2, 2);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_format_bar(true, cx);
                composer.focus_table_line(0, true, window, cx)
            });
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(typist.handle, typist.cx);
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(1400.), gpui_kit::px(900.)));
        for tag in [
            "composer/format-TableInsertLine",
            "composer/format-TableRemoveLine",
        ] {
            let opened = click_menu_button(&composer, &mut visual, tag);
            assert!(opened.table_menu.is_some(), "{tag} opens");
            let closed = click_menu_button(&composer, &mut visual, tag);
            assert_eq!(closed, OpenMenus::default(), "{tag} closes");
        }
    }

    #[gpui_kit::test]
    fn a_second_click_closes_the_remove_menu_of_a_table(cx: &mut TestAppContext) {
        use super::super::menu_press::OpenMenus;

        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        insert_table(&mut typist, 2, 2);
        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.focus_table_line(0, true, window, cx)
            });
        });
        let mut visual = gpui_kit::VisualTestContext::from_window(typist.handle, typist.cx);
        let tag = "composer/table-remove";
        assert!(
            click_menu_button(&composer, &mut visual, tag)
                .table_menu
                .is_some()
        );
        assert_eq!(
            click_menu_button(&composer, &mut visual, tag),
            OpenMenus::default()
        );
    }

    #[gpui_kit::test]
    fn a_chat_that_turns_external_closes_the_open_attach_menu(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        use super::super::attach_menu::ATTACH_BUTTON_TAG;

        let (handle, composer) = demo_composer(cx);
        cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("mixed".to_owned());
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        kind: "meeting".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                });
            })
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, cx| window.render_frame(cx));
        let button = visual
            .debug_bounds(ATTACH_BUTTON_TAG)
            .expect("the attach button");
        visual.simulate_click(button.center(), Default::default());
        visual.run_until_parked();
        assert!(composer.read_with(&visual, |composer, _| composer.attach_menu.open));
        composer.update(&mut visual, |composer, cx| {
            composer.app.update(cx, |app, cx| {
                app.directory.external.insert("ann".into(), None);
                cx.emit(crate::app_state::AppEvent::Sidebar);
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            let composer = composer.read(cx);
            assert!(!composer.attach_menu.open);
            assert!(
                composer.has_focus(window, cx),
                "the composer input gets the focus back"
            );
        });
    }

    #[gpui_kit::test]
    fn a_cloud_file_that_arrives_after_the_chat_turns_external_is_refused(cx: &mut TestAppContext) {
        let (_, composer) = demo_composer(cx);
        cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("mixed".to_owned());
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                    app.directory.external.insert("ann".into(), None);
                });
                let file = teams_core::CloudFile {
                    name: "plan.pdf".into(),
                    size: 10,
                    web_url: "https://contoso.sharepoint.com/plan.pdf".into(),
                    drive_id: None,
                    item_id: None,
                    last_opened: None,
                };
                let reference = teams_core::FileReference {
                    attachment_id: "a1".into(),
                    content_url: file.web_url.clone(),
                    name: file.name.clone(),
                };
                composer.accept_cloud_file(Some("left"), file.clone(), reference.clone(), cx);
                assert!(composer.tray.items().is_empty());
                assert_eq!(
                    composer.tray.notice(),
                    None,
                    "a result for a chat left behind is dropped"
                );
                composer.accept_cloud_file(Some("mixed"), file, reference, cx);
                assert!(composer.tray.items().is_empty());
                assert_eq!(
                    composer.tray.notice(),
                    Some(crate::i18n::tr("attachments.files_external").as_str())
                );
            })
        });
    }

    #[gpui_kit::test]
    fn a_file_chip_goes_when_the_chat_turns_external_and_send_refuses_one_put_back(
        cx: &mut TestAppContext,
    ) {
        use std::cell::Cell;
        use std::rc::Rc;

        use super::super::ComposerEvent;
        use crate::views::attachment_tray::{Destination, LoadedFile, UploadResult};

        let (handle, composer) = demo_composer(cx);
        let submitted = Rc::new(Cell::new(false));
        let add_file = |composer: &mut super::super::Composer| {
            let id = composer.tray.add_pending(&["plan.pdf".to_owned()])[0];
            composer.tray.finish_reading(
                id,
                LoadedFile::new(b"%PDF-1.7".to_vec()),
                Destination::Chat,
            );
            composer.tray.finish_upload(id, UploadResult::Failed);
        };
        cx.update_window(handle, |_, _, cx| {
            let seen = submitted.clone();
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if matches!(event, ComposerEvent::Submit(_)) {
                    seen.set(true);
                }
            })
            .detach();
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("mixed".to_owned());
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                });
                add_file(composer);
                composer.app.update(cx, |app, cx| {
                    app.directory.external.insert("ann".into(), None);
                    cx.emit(crate::app_state::AppEvent::Directory);
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                assert!(composer.tray.items().is_empty(), "the chip is gone");
                assert_eq!(
                    composer.tray.notice(),
                    Some(crate::i18n::tr("attachments.files_external").as_str())
                );
                add_file(composer);
                composer.submit_current(window, cx);
                assert!(composer.tray.items().is_empty());
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!submitted.get(), "nothing is sent while a file was refused");
    }

    #[gpui_kit::test]
    fn retrying_a_failed_file_in_a_chat_with_outsiders_removes_it(cx: &mut TestAppContext) {
        use crate::views::attachment_tray::{Destination, LoadedFile, UploadResult};
        use gpui_kit::VisualTestContext;

        let (handle, composer) = demo_composer(cx);
        let id = cx.update(|cx| {
            composer.update(cx, |composer, cx| {
                composer.conversation_id = Some("mixed".to_owned());
                composer.app.update(cx, |app, _| {
                    app.sidebar.chats = vec![store::ChatRecord {
                        id: "mixed".into(),
                        members: vec![store::MemberRecord {
                            user_id: Some("ann".into()),
                            display_name: "Ann".into(),
                        }],
                        ..Default::default()
                    }];
                    app.directory.external.insert("ann".into(), None);
                });
                let id = composer.tray.add_pending(&["plan.pdf".to_owned()])[0];
                composer.tray.finish_reading(
                    id,
                    LoadedFile::new(b"%PDF-1.7".to_vec()),
                    Destination::Chat,
                );
                composer.tray.finish_upload(id, UploadResult::Failed);
                assert!(composer.tray.blocks_send());
                id
            })
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        composer.update_in(&mut visual, |composer, window, cx| {
            composer.retry_attachment(id, window, cx);
            assert!(
                composer.tray.items().is_empty(),
                "the failed file no longer blocks Send"
            );
            assert_eq!(
                composer.tray.notice(),
                Some(crate::i18n::tr("attachments.files_external").as_str())
            );
        });
    }

    #[gpui_kit::test]
    fn pasted_images_that_cannot_be_fetched_take_no_attachment_slot(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let mut html = String::from("<p><b>Header</b>");
        for i in 0..10 {
            html.push_str(&format!("<img src=\"/static/icon-{i}.png\">"));
        }
        html.push_str(&format!(
            "<img src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\"></p>"
        ));
        crate::views::composer::upload::TEST_CLIPBOARD_HTML
            .with(|slot| *slot.borrow_mut() = Some(html));
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("Header".to_owned()));
        typist.press("secondary-v");
        crate::views::composer::upload::TEST_CLIPBOARD_HTML.with(|slot| slot.borrow_mut().take());
        let outgoing = typist.outgoing();
        let composer = typist.composer.clone();
        let notice = typist
            .cx
            .update(|cx| composer.read(cx).tray.notice().map(str::to_owned));
        assert_eq!(
            outgoing.images.len(),
            1,
            "10 relative unfetchable <img> tags must not consume the 10-attachment limit and drop the real PNG; notice = {notice:?}"
        );
    }

    /// An edit of a message that keeps its own file, with these files added.
    fn edit_with_files(ids: &[&str]) -> super::super::Outgoing {
        let mut edit = super::super::Outgoing::from_markdown("the new words");
        edit.edit = Some(super::super::EditPreview {
            message_id: "m1".into(),
            excerpt: String::new(),
            scheduled: None,
            post: false,
            kept: super::super::KeptAttachments {
                files: true,
                ..Default::default()
            },
        });
        let files = ids.iter().map(|id| crate::outgoing::OutgoingFile {
            name: "plan.pdf".into(),
            size: 1,
            kind: teams_core::FileKind::from_name("plan.pdf"),
            reference: teams_core::FileReference {
                attachment_id: (*id).into(),
                content_url: "https://example.test/plan.pdf".into(),
                name: "plan.pdf".into(),
            },
            uploaded: Some(teams_core::UploadedFile {
                drive_id: "drive".into(),
                item_id: (*id).into(),
                name: "plan.pdf".into(),
                web_url: "https://example.test/plan.pdf".into(),
                web_dav_url: None,
                etag: String::new(),
                home_drive: false,
            }),
            access: None,
        });
        edit.files = files.collect();
        edit
    }

    #[gpui_kit::test]
    fn the_files_of_a_sent_message_can_be_taken_out_while_it_is_edited(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let references: Vec<_> = (edit_with_files(&["f1", "f2"]).files.into_iter())
                    .map(|file| file.reference)
                    .collect();
                let mut edit = super::super::Outgoing::from_markdown("");
                edit.files = composer.files_of_edit(&references, cx);
                edit.edit = Some(super::super::EditPreview {
                    message_id: "m1".into(),
                    excerpt: String::new(),
                    scheduled: None,
                    post: false,
                    kept: super::super::KeptAttachments {
                        files: true,
                        shown_files: vec!["f1".into(), "f2".into()],
                        ..Default::default()
                    },
                });
                composer.begin_edit(edit, window, cx);
                assert!(composer.outgoing(cx).unwrap().extras().files.is_empty());

                let first = composer.tray.items()[0].id;
                composer.remove_attachment(first, window, cx);
                let extras = composer.outgoing(cx).unwrap().extras();
                assert_eq!(extras.removed_files, ["f1"]);
                assert!(extras.files.is_empty(), "the other file is not a new one");

                let second = composer.tray.items()[0].id;
                composer.remove_attachment(second, window, cx);
                assert!(composer.outgoing(cx).is_none(), "nothing is left to save");
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_box_leaves_the_files_of_an_edit_that_was_sent(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        let discarded = || {
            super::super::upload::TEST_DISCARDED.with(|ids| std::mem::take(&mut *ids.borrow_mut()))
        };
        for sent_here in [true, false] {
            cx.update_window(handle, |_, window, cx| {
                composer.update(cx, |composer, cx| {
                    let (app, edit) = (composer.app.clone(), edit_with_files(&["shared"]));
                    let keep = |sending, cx: &mut gpui_kit::App| {
                        app.update(cx, |state, _| {
                            (state.failed_edits).keep("chat", None, edit.clone(), sending)
                        })
                        .unwrap()
                    };
                    let number = keep(false, cx);
                    composer.resume_edit(number, edit.clone(), window, cx);
                    if sent_here {
                        composer.submit_current(window, cx);
                        assert!(!composer.is_editing());
                    } else {
                        let both = edit_with_files(&["shared", "added here"]);
                        composer.tray.restore(&[], &both.files);
                    }
                    let sent = keep(true, cx);
                    app.update(cx, |state, _| state.failed_edits.settle(sent, false));
                    composer.keep_failed_edit(cx);
                    composer.cancel_edit(window, cx);
                });
            })
            .unwrap();
            let expected: &[&str] = if sent_here { &[] } else { &["added here"] };
            assert_eq!(discarded(), expected, "sent here: {sent_here}");
        }
    }

    #[gpui_kit::test]
    fn a_waiting_edit_that_keeps_a_file_can_lose_its_text(cx: &mut TestAppContext) {
        let (handle, composer) = demo_composer(cx);
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                let (app, edit) = (composer.app.clone(), edit_with_files(&[]));
                let number = app.update(cx, |state, _| {
                    (state.failed_edits).keep("chat", None, edit.clone(), false)
                });
                composer.resume_edit(number.unwrap(), edit, window, cx);
                composer.set_text("", window, cx);
                composer.keep_failed_edit(cx);
                let waiting =
                    app.update(cx, |state, _| state.take_up_failed_edit("chat", None, None));
                assert_eq!(waiting.unwrap().1.text(), "");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_picture_pasted_before_an_edit_returns_with_the_draft(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        use super::super::{EditPreview, Outgoing};

        let (handle, composer) = demo_composer(cx);
        let edit = Outgoing {
            banner: None,
            draft: teams_core::Draft::plain("original message"),
            subject: None,
            mentions: Vec::new(),
            link_preview: None,
            replies: Vec::new(),
            edit: Some(EditPreview {
                message_id: "m1".into(),
                excerpt: "original message".into(),
                scheduled: None,
                post: false,
                kept: Default::default(),
            }),
            images: Vec::new(),
            files: Vec::new(),
            importance: Default::default(),
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        };
        let item = gpui_kit::ClipboardItem::new_string("pasted".to_owned());
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><b>pasted</b><img src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\"></p>"
            ))
        });
        let editing = Rc::new(Cell::new(false));
        let _observer = cx
            .update_window(handle, |_, window, cx| {
                let editing = editing.clone();
                let observer = cx.observe(&composer, move |composer, cx| {
                    if !editing.get() && !composer.read(cx).tray.items().is_empty() {
                        editing.set(true);
                        let edit = edit.clone();
                        handle
                            .update(cx, |_, window, cx| {
                                composer.update(cx, |composer, cx| {
                                    composer.begin_edit(edit, window, cx);
                                });
                            })
                            .ok();
                    }
                });
                composer.update(cx, |composer, cx| {
                    composer.set_conversation("demo-chat", window, cx);
                    composer.paste(&item, window, cx);
                });
                observer
            })
            .unwrap();
        cx.run_until_parked();
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert!(editing.get());
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.input.read(cx).value().as_ref(), "original message");
            assert!(composer.live_image_ids(cx).is_empty());
        });
        cx.update_window(handle, |_, window, cx| {
            composer.update(cx, |composer, cx| composer.cancel_edit(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(
                composer.draft.text(),
                format!("pasted{}", teams_core::OBJECT_MARK)
            );
            assert_eq!(composer.live_image_ids(cx).len(), 1);
        });
    }

    #[gpui_kit::test]
    fn one_undo_takes_back_a_paste_with_its_pictures(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("hi ");
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><b>hello</b><img src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\"></p>"
            ))
        });
        typist
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("hello".to_owned()));
        typist.press("secondary-v");
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert_eq!(typist.outgoing().images.len(), 1);
        typist.press("secondary-z");
        assert_eq!(typist.value(), "hi ");
        typist.press(REDO);
        assert_eq!(typist.outgoing().images.len(), 1);
    }

    #[gpui_kit::test]
    fn a_pasted_picture_arriving_keeps_the_format_switched_on(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        let (handle, composer) = demo_composer(cx);
        let item = gpui_kit::ClipboardItem::new_string("hi ".to_owned());
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| {
            *html.borrow_mut() = Some(format!(
                "<p><img src=\"data:image/png;base64,{ONE_BY_ONE_PNG_B64}\"> hi </p>"
            ))
        });
        let toggled = Rc::new(Cell::new(false));
        let _observer = cx
            .update_window(handle, |_, window, cx| {
                let toggled = toggled.clone();
                let observer = cx.observe(&composer, move |composer, cx| {
                    if !toggled.get() && !composer.read(cx).tray.items().is_empty() {
                        toggled.set(true);
                        handle
                            .update(cx, |_, window, cx| {
                                composer.update(cx, |composer, cx| {
                                    composer.toggle_mark(teams_core::MarkKind::Bold, window, cx);
                                });
                            })
                            .ok();
                    }
                });
                composer.update(cx, |composer, cx| {
                    composer.set_conversation("demo-chat", window, cx);
                    composer.paste(&item, window, cx);
                });
                observer
            })
            .unwrap();
        cx.run_until_parked();
        super::super::upload::TEST_CLIPBOARD_HTML.with(|html| html.borrow_mut().take());
        assert!(toggled.get());
        cx.update(|cx| {
            let composer = composer.read(cx);
            assert_eq!(composer.live_image_ids(cx).len(), 1);
            let style = composer.pending_style.as_ref().expect("bold still on");
            assert_eq!(style.at, composer.input.read(cx).cursor());
        });
    }

    #[gpui_kit::test]
    fn down_in_a_wrapped_code_line_goes_through_its_rows_first(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.type_text("```");
        typist.type_text(&"word ".repeat(80));
        let caret = |typist: &mut Typist| {
            typist.cx.update(|cx| {
                let composer = composer.read(cx);
                (composer.selection(cx).start, composer.draft.lines().len())
            })
        };
        let (end, _) = caret(&mut typist);
        typist.press("up");
        typist.press("up");
        let (above, _) = caret(&mut typist);
        assert!(above < end);
        typist.press("down");
        let (between, lines) = caret(&mut typist);
        assert!(above < between && between < end);
        assert_eq!(lines, 1);
        typist.press("down");
        assert_eq!(caret(&mut typist).1, 1);
        typist.press("down");
        assert_eq!(caret(&mut typist).1, 2);
    }

    #[gpui_kit::test]
    fn down_on_the_last_line_of_a_code_block_opens_a_line_below(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.type_text("```");
        typist.type_text("first");
        typist.press("shift-enter");
        typist.type_text("second");
        typist.press("up");
        typist.press("down");
        typist.cx.update(|cx| {
            assert_eq!(
                composer.read(cx).draft.lines(),
                [
                    teams_core::LineKind::Code(None),
                    teams_core::LineKind::Code(None)
                ]
            );
        });
        typist.press("left");
        typist.press("down");
        typist.cx.update(|cx| {
            assert_eq!(
                composer.read(cx).draft.lines(),
                [
                    teams_core::LineKind::Code(None),
                    teams_core::LineKind::Code(None),
                    teams_core::LineKind::Text
                ]
            );
        });
        typist.type_text("after");
        let html = typist.outgoing().html();
        assert!(
            html.ends_with("<code>first<br>second</code></pre><p>after</p>"),
            "{html:?}"
        );
    }

    #[gpui_kit::test]
    fn a_code_block_recognises_its_language_from_its_code(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text("fn main() {");
        typist.press("shift-enter");
        typist.type_text("    let mut x = 1;");
        typist.press("shift-enter");
        typist.type_text("    println!(\"{x}\");");
        typist.press("shift-enter");
        typist.type_text("}");
        assert!(
            typist
                .draft()
                .lines()
                .iter()
                .all(|kind| *kind == teams_core::LineKind::Code(Some("rust".into())))
        );
        let html = typist.outgoing().html();
        assert!(html.contains(r#"class="language-rust"#), "{html:?}");
    }

    #[gpui_kit::test]
    fn a_user_chosen_code_language_wins_over_auto_detection(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        typist.type_text("```");
        typist.type_text("fn main() { let mut x = 1; println!(\"{x}\"); }");
        assert_eq!(
            typist.draft().lines(),
            [teams_core::LineKind::Code(Some("rust".into()))]
        );

        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.choose_code_language(0, "python", window, cx);
            });
        });
        typist.type_text(" // more rust");
        assert_eq!(
            typist.draft().lines(),
            [teams_core::LineKind::Code(Some("python".into()))]
        );

        // Undo then redo preserves the manual choice over auto-detection.
        typist.press("secondary-z");
        typist.press("secondary-y");
        assert_eq!(
            typist.draft().lines(),
            [teams_core::LineKind::Code(Some("python".into()))]
        );

        typist.act(|window, cx| {
            composer.update(cx, |composer, cx| {
                composer.choose_code_language(0, teams_core::PLAIN_LANGUAGE, window, cx);
            });
        });
        typist.type_text(" pub fn extra() {}");
        assert_eq!(typist.draft().lines(), [teams_core::LineKind::Code(None)]);
    }

    #[gpui_kit::test]
    fn a_loaded_draft_keeps_a_chosen_language_and_detects_the_rest(cx: &mut TestAppContext) {
        let mut typist = typist(cx);
        let composer = typist.composer.clone();
        for (language, manual) in [(Some("rust"), false), (Some("python"), true), (None, true)] {
            typist.act(|window, cx| {
                composer.update(cx, |composer, cx| {
                    let fence = language.unwrap_or_default();
                    let text = format!("```{fence}\nfn main() {{ println!(\"hi\"); }}\n```");
                    composer.set_text(&text, window, cx);
                    assert_eq!(
                        composer.manual_code_headers.len(),
                        usize::from(manual),
                        "{language:?}"
                    );
                });
            });
            assert_eq!(
                typist.draft().lines(),
                [teams_core::LineKind::Code(language.map(str::to_owned))]
            );
        }
    }

    #[gpui_kit::test]
    fn code_block_auto_detect_can_be_toggled_off_and_back_on(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;

        let mut typist = typist(cx);
        typist.type_text("```");
        typist.type_text("a");
        let composer = typist.composer.clone();
        let handle = typist.handle;
        let mut visual = VisualTestContext::from_window(handle, typist.cx);
        visual.update(|window, cx| window.render_frame(cx));

        let options = visual
            .debug_bounds(super::super::code_language::CODE_OPTIONS_TAG)
            .expect("the '...' button on the code block header");
        visual.simulate_click(options.center(), Default::default());
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));

        let toggle = visual
            .debug_bounds(super::super::code_language::CODE_AUTO_DETECT_TAG)
            .expect("the Auto-detect language row");
        visual.simulate_click(toggle.center(), Default::default());
        visual.run_until_parked();
        assert!(!composer.read_with(&visual, |composer, cx| {
            composer.auto_detect_code_language(cx)
        }));

        // Rust code typed while it is off stays Plain Text.
        drop(visual);
        typist.type_text("fn main() { println!(\"hi\"); }");
        assert_eq!(typist.draft().lines(), [teams_core::LineKind::Code(None)]);
    }

    #[gpui_kit::test]
    fn an_explicit_plaintext_fence_stays_plain_text(cx: &mut TestAppContext) {
        let mut plain = markdown_typist(cx);
        plain.type_text("```plaintext");
        plain.press("shift-enter");
        plain.type_text("fn main() { println!(\"hi\"); }");
        assert!(
            plain
                .draft()
                .lines()
                .iter()
                .all(|kind| *kind == teams_core::LineKind::Code(None))
        );
    }
}

// Dictation apps such as Spokenly paste only when the focused element is a text field.
mod accessibility {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
        Render, StyleRefinement, Styled as _, TestAppContext, Window, WindowOptions, div,
    };
    use store::Store;

    use super::super::Composer;
    use crate::app_state::{AppState, Mode};

    /// Stands for a sibling that animates while the composer's view is cached.
    struct Pulse;

    impl Render for Pulse {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// Holds the composer in a cached view and counts renders, to tell when a redraw reused it.
    struct CachedComposer {
        composer: Entity<Composer>,
        renders: usize,
    }

    impl Render for CachedComposer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div().size_full().child(self.composer.clone())
        }
    }

    struct Host {
        composer: Entity<Composer>,
        cached: Entity<CachedComposer>,
        pulse: Entity<Pulse>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(
                    self.cached
                        .clone()
                        .cached(StyleRefinement::default().size_full()),
                )
                .child(self.pulse.clone())
        }
    }

    fn open_host(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Host>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let (handle, host) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let composer = cx.new(|cx| Composer::new(app, window, cx));
                let cached = cx.new(|_| CachedComposer {
                    composer: composer.clone(),
                    renders: 0,
                });
                let pulse = cx.new(|_| Pulse);
                cx.new(|_| Host {
                    composer,
                    cached,
                    pulse,
                })
            })
            .unwrap()
        });
        (handle, host)
    }

    fn last_tree(window: &Window) -> serde_json::Value {
        let tree = window
            .debug_a11y_tree_json()
            .expect("an accessibility tree");
        serde_json::from_str(&tree).unwrap()
    }

    fn focused_role(window: &Window) -> serde_json::Value {
        let tree = last_tree(window);
        let focused = tree["gpui_focus"].as_str().expect("a focused node");
        tree["nodes"][focused]["aria"]["role"].clone()
    }

    fn node_count(window: &Window) -> usize {
        last_tree(window)["nodes"].as_object().expect("nodes").len()
    }

    /// Redraws after only the sibling changed; returns whether the composer's cached view was reused.
    fn redraw_after_sibling_changes(
        host: &Entity<Host>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let (cached, pulse) = {
            let host = host.read(cx);
            (host.cached.clone(), host.pulse.clone())
        };
        let renders = cached.read(cx).renders;
        pulse.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear(cx);
        cached.read(cx).renders == renders
    }

    fn focus_message_box(host: &Entity<Host>, window: &mut Window, cx: &mut App) {
        let composer = host.read(cx).composer.clone();
        composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    #[gpui_kit::test]
    fn the_message_box_is_the_focused_text_field(cx: &mut TestAppContext) {
        let (handle, host) = open_host(cx);
        let role = cx
            .update_window(handle, |_, window, cx| {
                window.activate_a11y_for_test();
                focus_message_box(&host, window, cx);
                window.render_frame(cx);
                focused_role(window)
            })
            .unwrap();
        assert_eq!(role, "MultilineTextInput");
    }

    #[gpui_kit::test]
    fn the_message_box_stays_focused_while_a_sibling_animates(cx: &mut TestAppContext) {
        let (handle, host) = open_host(cx);
        let outcome = cx
            .update_window(handle, |_, window, cx| {
                window.activate_a11y_for_test();
                focus_message_box(&host, window, cx);
                window.render_frame(cx);
                let reused = redraw_after_sibling_changes(&host, window, cx);
                (reused, focused_role(window))
            })
            .unwrap();
        assert_eq!(outcome, (true, "MultilineTextInput".into()));
    }

    #[gpui_kit::test]
    fn a_cached_message_box_keeps_its_nodes_while_a_sibling_animates(cx: &mut TestAppContext) {
        let (handle, host) = open_host(cx);
        let (built, reused) = cx
            .update_window(handle, |_, window, cx| {
                window.activate_a11y_for_test();
                window.render_frame(cx);
                let built = node_count(window);
                let view_reused = redraw_after_sibling_changes(&host, window, cx);
                assert!(view_reused, "the composer's view was rendered again");
                (built, node_count(window))
            })
            .unwrap();
        assert!(built > 1, "the message box should add nodes");
        assert_eq!(reused, built);
    }

    #[gpui_kit::test]
    fn the_message_box_is_focused_when_accessibility_starts_after_caching(cx: &mut TestAppContext) {
        let (handle, host) = open_host(cx);
        let role = cx
            .update_window(handle, |_, window, cx| {
                focus_message_box(&host, window, cx);
                window.render_frame(cx);
                window.activate_a11y_for_test();
                redraw_after_sibling_changes(&host, window, cx);
                focused_role(window)
            })
            .unwrap();
        assert_eq!(role, "MultilineTextInput");
    }

    #[gpui_kit::test]
    fn paste_and_copy_primary_shortcut_precedence(cx: &mut TestAppContext) {
        use gpui_kit::component::input::{Copy, Paste};
        use gpui_kit::{AsKeystroke, Focusable};

        let (handle, host) = open_host(cx);
        let (paste_key, paste_platform, paste_ctrl, copy_key, copy_platform, copy_ctrl) = cx
            .update_window(handle, |_, window, cx| {
                focus_message_box(&host, window, cx);
                window.render_frame(cx);
                let focus_handle = host.read(cx).composer.read(cx).input.focus_handle(cx);
                let paste_binding = window
                    .highest_precedence_binding_for_action_in(&Paste, &focus_handle)
                    .expect("Paste should have a binding");
                let copy_binding = window
                    .highest_precedence_binding_for_action_in(&Copy, &focus_handle)
                    .expect("Copy should have a binding");
                let pk = paste_binding.keystrokes()[0].as_keystroke();
                let ck = copy_binding.keystrokes()[0].as_keystroke();
                (
                    pk.key.clone(),
                    pk.modifiers.platform,
                    pk.modifiers.control,
                    ck.key.clone(),
                    ck.modifiers.platform,
                    ck.modifiers.control,
                )
            })
            .unwrap();

        #[cfg(target_os = "macos")]
        {
            let _ = (paste_ctrl, copy_ctrl);
            assert_eq!(paste_key, "v");
            assert!(paste_platform);
            assert_eq!(copy_key, "c");
            assert!(copy_platform);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (paste_platform, copy_platform);
            assert_eq!(paste_key, "v");
            assert!(paste_ctrl);
            assert_eq!(copy_key, "c");
            assert!(copy_ctrl);
        }
    }
}

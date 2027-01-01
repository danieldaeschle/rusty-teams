use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::i18n::{tr, tr_with};
use app_ui_kit::key_stops::with_key_stops;
use gpui_kit::*;
use mcp::{MessageAction, ReactionProposal};
use teams_core::{AnnouncementBanner, FileCard, ImageRef, LinkPreview};

use super::channel_lock::WriteLock;
use super::forward_select::SelectionSnapshot;
use super::message_cursor::MessageMarks;
use super::{ConversationView, HoverSlot, PENDING_KEY_PREFIX};
use crate::agent_api::agent_label;
use crate::agents::AgentRun;
use crate::app_state::AppState;
use crate::data::{account_card_images, public_card_images};
use crate::forward_selection::block_reason;
use crate::message_actions::SharedRecap;
use crate::notice::truncated;
use crate::rows::{Delivery, MessageRow, PostRow, ReactionChip, RecordingCard};
use crate::scheduled_rows::SCHEDULED_KEY_PREFIX;
use crate::sidebar_model::ChannelKind;
use crate::translation::TranslationLine;
use crate::views::adaptive_card::{ensure_cards_inputs, request_card_refreshes};
use crate::views::attachments::{FileActions, ImageActions};
use crate::views::call_card::CallActions;
use crate::views::call_notice::{RecapActions, RecapShare};
use crate::views::composer::Composer;
use crate::views::email_post::offers_original;
use crate::views::jump_highlight::JumpHighlight;
use crate::views::message_appear::Appear;
use crate::views::message_context_menu::message_context_menu;
use crate::views::message_row::{
    DeliveryActions, RightPress, RowActions, RowSelect, SharedRowAction,
};
use crate::views::post_card::{PostAction, PostActions};
use crate::views::post_fold::{PostFold, PostFolds};
use crate::views::reaction_proposal_pill::ReactionPill;
use crate::views::spoken::own_words;
use crate::views::toolbar_placement::{PostMessageBounds, TimelineBounds};
use crate::views::translation_line::{LineAction, TranslationActions};
use crate::views::voice_note::voice_note_card;

const MESSAGE_NAME_CHARS: usize = 60;

/// The thread a post of a Threads feed opens: its own, and for a reply that is also a post of the
/// channel the one of its root.
pub(super) fn thread_key(message: &MessageRow) -> String {
    message
        .reply_root
        .clone()
        .unwrap_or_else(|| message.key.clone())
}

pub(super) struct RenderEnv {
    pub view: WeakEntity<ConversationView>,
    pub app: Entity<AppState>,
    pub highlight: Option<JumpHighlight>,
    pub drafting: bool,
    pub reply_editor: Option<(String, Entity<Composer>)>,
    pub timeline: TimelineBounds,
    pub post_message_bounds: PostMessageBounds,
    pub post_folds: PostFolds,
    pub agent_runs: Rc<RefCell<HashMap<String, AgentRun>>>,
    pub reaction_proposals: Rc<RefCell<HashMap<String, ReactionProposal>>>,
    pub forward_selection: Option<SelectionSnapshot>,
    pub right_press: RightPress,
    pub keys: MessageMarks,
    pub appearing: HashMap<String, Appear>,
}

fn boxed(action: impl Fn(&mut App) + 'static) -> Box<dyn Fn(&mut App)> {
    Box::new(action)
}

pub(super) fn recap_share(app: Entity<AppState>, recap: SharedRecap) -> RecapShare {
    let (copy_app, url) = (app.clone(), recap.url.clone());
    RecapShare {
        copy_link: Rc::new(move |cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            copy_app.update(cx, |state, cx| {
                state.raise_notice(tr("shell.link_copied"), None, cx)
            });
        }),
        share: Rc::new(move |cx| {
            app.update(cx, |state, cx| state.request_recap_share(recap.clone(), cx))
        }),
    }
}

impl RenderEnv {
    fn show_own_sender(&self, cx: &App) -> bool {
        self.app.read(cx).account_chat_settings().message_density
            == teams_core::MessageDensity::Compact
    }

    fn request_missing_media(&self, message: &MessageRow, cx: &mut App) {
        let show_own = self.show_own_sender(cx);
        let (senders, missing_images, public_missing, loops) = {
            let app = self.app.read(cx);
            let directory = &app.directory;
            let senders: Vec<String> = ((!message.own || show_own) && !message.series.has_prev)
                .then(|| message.avatar_id())
                .flatten()
                .into_iter()
                .chain(
                    message
                        .reactions
                        .iter()
                        .flat_map(|chip| chip.reactors.iter())
                        .filter_map(|reactor| reactor.user_id.clone()),
                )
                .filter(|sender| directory.needs_avatar(sender))
                .collect();
            let missing_images: Vec<ImageRef> = message
                .images
                .iter()
                .cloned()
                .chain(message.link_preview.as_ref().and_then(LinkPreview::image))
                .chain(
                    message
                        .call
                        .as_ref()
                        .and_then(|call| call.recap.as_ref()?.recording.thumbnail.clone()),
                )
                .chain(message.files.iter().filter_map(FileCard::preview))
                .chain(message.banner.as_ref().and_then(AnnouncementBanner::image))
                .chain(account_card_images(&message.adaptive_cards))
                .chain(
                    message
                        .reactions
                        .iter()
                        .filter_map(ReactionChip::custom_emoji_image),
                )
                .chain(message.jumbo.iter().flatten().filter_map(|emoji| {
                    let key = emoji.id.as_deref()?;
                    chatsvc::custom_emoji(key)?;
                    crate::rows::custom_emoji_image(key)
                }))
                .chain(
                    // A jumbo row draws its emoji big and animated, not its text blocks.
                    (message.jumbo.is_none())
                        .then(|| app_ui_kit::render::blocks::emoji_urls(&message.blocks))
                        .into_iter()
                        .flatten()
                        .map(inline_emoji_image),
                )
                .filter(|image| directory.needs_image(&image.url))
                .collect();
            let public_missing = app.loads_public_images()
                && public_card_images(&message.adaptive_cards)
                    .any(|image| directory.needs_image(&image.url));
            let loops: Vec<String> = directory
                .loops_to_read(&message.files)
                .map(|file| file.open_url.clone())
                .collect();
            (senders, missing_images, public_missing, loops)
        };
        if !senders.is_empty() || !missing_images.is_empty() || public_missing || !loops.is_empty()
        {
            let app = self.app.clone();
            let cards = public_missing.then(|| message.adaptive_cards.clone());
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    if !senders.is_empty() {
                        state.request_avatars(senders, cx);
                    }
                    if !missing_images.is_empty() {
                        state.request_images(missing_images, cx);
                    }
                    if !loops.is_empty() {
                        state.read_loops(loops, cx);
                    }
                    if let Some(cards) = cards {
                        state.request_public_card_images(&cards, cx);
                    }
                });
            });
        }
    }

    /// Asks for the bar's org emoji pictures that are not in yet, while a message shows the bar.
    fn request_quick_reaction_images(&self, quick: &[String], cx: &mut App) {
        if !quick.iter().any(|key| chatsvc::custom_emoji(key).is_some()) {
            return;
        }
        let (app, quick) = (self.app.clone(), quick.to_vec());
        cx.defer(move |cx| {
            app.update(cx, |state, cx| {
                state.request_custom_emoji_images(&quick, cx)
            });
        });
    }

    fn reaction_pill(&self, message: &MessageRow) -> Option<ReactionPill> {
        let proposal = self
            .reaction_proposals
            .borrow()
            .get(&message.key)
            .cloned()?;
        let (accept_view, discard_view) = (self.view.clone(), self.view.clone());
        let (accept_key, discard_key) = (message.key.clone(), message.key.clone());
        let (accept_id, discard_id) = (proposal.id.clone(), proposal.id.clone());
        let (label, new_text) = match &proposal.action {
            MessageAction::React { emoji } => (emoji.clone(), None),
            MessageAction::Unreact { emoji } => {
                (tr_with("proposal.pill_unreact", &[("emoji", emoji)]), None)
            }
            MessageAction::Edit { text, .. } => (tr("proposal.pill_edit"), Some(text.clone())),
            MessageAction::Delete => (tr("proposal.pill_delete"), None),
        };
        Some(ReactionPill {
            agent: agent_label(proposal.agent.as_deref()),
            label,
            new_text,
            message: truncated(&own_words(message), MESSAGE_NAME_CHARS),
            accept: Rc::new(move |window, cx| {
                accept_view
                    .update(cx, |this, cx| {
                        this.accept_change(&accept_key, &accept_id, window, cx)
                    })
                    .ok();
            }),
            discard: Rc::new(move |_, cx| {
                discard_view
                    .update(cx, |this, cx| {
                        this.discard_reaction(&discard_key, &discard_id, cx)
                    })
                    .ok();
            }),
        })
    }

    fn bot_identity(
        &self,
        message: &MessageRow,
        cx: &mut App,
    ) -> Option<crate::card_state::BotIdentity> {
        let application_id = message.application_id.as_deref()?;
        let known = self
            .app
            .read(cx)
            .bot_identity(&message.conversation_id, application_id);
        if known.is_none() {
            let (app, conversation_id) = (self.app.clone(), message.conversation_id.clone());
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    state.request_chat_apps(&conversation_id, cx)
                });
            });
        }
        known
    }

    pub fn message_actions(
        &self,
        message: &MessageRow,
        window: &mut Window,
        cx: &mut App,
    ) -> RowActions {
        let view = &self.view;
        let failed = matches!(message.delivery, Delivery::Failed(_));
        let retry = failed.then(|| {
            let (view, key, handle) = (view.clone(), message.key.clone(), window.window_handle());
            boxed(move |cx| {
                let (view, key) = (view.clone(), key.clone());
                // The click runs inside this window's update, which `handle.update` cannot reenter.
                cx.defer(move |cx| {
                    handle
                        .update(cx, move |_, window, cx| {
                            view.update(cx, |this, cx| this.retry(&key, window, cx))
                                .ok();
                        })
                        .ok();
                });
            })
        });
        let scheduled = view.upgrade().and_then(|entity| {
            entity
                .read(cx)
                .scheduled_row_actions(message, view, window, cx)
        });
        let delete = failed.then(|| {
            let (view, key) = (view.clone(), message.key.clone());
            boxed(move |cx| {
                view.update(cx, |this, cx| this.delete_pending(&key, cx))
                    .ok();
            })
        });
        self.request_missing_media(message, cx);
        let is_real = !self.drafting
            && !message.key.starts_with(PENDING_KEY_PREFIX)
            && scheduled.is_none()
            && message.call.is_none();
        let hovered = is_real.then(|| {
            let (view, key) = (view.clone(), message.key.clone());
            Rc::new(move |hovered: bool, cx: &mut App| {
                view.update(cx, |this, cx| {
                    this.set_hover(HoverSlot::Row, &key, hovered, cx)
                })
                .ok();
            }) as Rc<dyn Fn(bool, &mut App)>
        });
        let (delivery, scheduled_menu, hovered) = match scheduled {
            Some(actions) => (actions.delivery, actions.menu, Some(actions.hovered)),
            None => (
                DeliveryActions {
                    retry,
                    delete,
                    send_now: None,
                },
                None,
                hovered,
            ),
        };
        let actionable = is_real
            && !message.deleted
            && !self.app.read(cx).is_chat_request(&message.conversation_id);
        let (menu, react, reaction_controls, add_reaction) = view
            .upgrade()
            .filter(|_| actionable)
            .map(|entity| {
                let this = entity.read(cx);
                let mine: HashSet<String> = message
                    .reactions
                    .iter()
                    .filter(|chip| chip.mine)
                    .map(|chip| chip.glyph())
                    .collect();
                let refresh =
                    message
                        .adaptive_cards
                        .iter()
                        .enumerate()
                        .find_map(|(index, card)| {
                            card.refresh
                                .as_ref()
                                .map(|refresh| (index, refresh.action.clone()))
                        });
                let visible = this.toolbar_visible(&message.key, cx);
                let menu = visible
                    .then(|| this.message_menu(message, mine.clone(), refresh, view.clone(), cx));
                let react = menu
                    .as_ref()
                    .map(|menu| menu.react.clone())
                    .unwrap_or_else(|| this.reaction_handler(&message.key, view.clone()));
                let controls = (!message.reactions.is_empty())
                    .then(|| this.reaction_controls(&message.key, view.clone()));
                let adder = (!message.reactions.is_empty()).then(|| {
                    menu.as_ref()
                        .map(|menu| menu.reaction_adder())
                        .unwrap_or_else(|| this.reaction_adder(&message.key, mine, view.clone()))
                });
                (menu, Some(react), controls, adder)
            })
            .unwrap_or((None, None, None, None));
        if let Some(menu) = &menu {
            self.request_quick_reaction_images(&menu.quick, cx);
        }
        let right_click_opens_actions = self.app.read(cx).actions_on_right_click;
        let open_context = actionable.then(|| {
            let (view, key) = (view.clone(), message.key.clone());
            let open = Rc::new(
                move |position: Point<Pixels>, window: &mut Window, cx: &mut App| {
                    let selection =
                        gpui_kit::base::TextSelection::selected_text_at(position, window, cx);
                    view.update(cx, |this, cx| {
                        this.open_context_menu(&key, position, selection, window, cx)
                    })
                    .ok();
                },
            );
            crate::views::message_row::RightClickMenu {
                always: right_click_opens_actions,
                open,
            }
        });
        let context_menu = view
            .upgrade()
            .filter(|_| actionable)
            .and_then(|entity| {
                let this = entity.read(cx);
                let open = this.context_menu_for(&message.key)?;
                let mine = message
                    .reactions
                    .iter()
                    .filter(|chip| chip.mine)
                    .map(|chip| chip.glyph())
                    .collect();
                let mut menu = this.message_menu(message, mine, None, view.clone(), cx);
                if this.in_feed() && this.channel_kind(cx) == ChannelKind::Threads {
                    // The same as the toolbar: Teams has only Reply in thread on these posts.
                    menu.reply = None;
                    let (view, key) = (view.clone(), thread_key(message));
                    menu.open_thread = Some(Rc::new(move |window, cx| {
                        view.update(cx, |this, cx| this.open_thread(key.clone(), window, cx))
                            .ok();
                    }));
                }
                if this.answer_lock(message, cx).is_some() {
                    menu.reply = None;
                }
                let (closing, outside) = (view.clone(), view.clone());
                Some((menu, open, closing, outside))
            })
            .map(|(menu, open, closing, outside)| {
                self.request_quick_reaction_images(&menu.quick, cx);
                message_context_menu(
                    menu,
                    &open,
                    Rc::new(move |window, cx| {
                        closing
                            .update(cx, |this, cx| this.close_context_menu(false, window, cx))
                            .ok();
                    }),
                    Rc::new(move |window, cx| {
                        outside
                            .update(cx, |this, cx| this.close_context_menu(true, window, cx))
                            .ok();
                    }),
                    window,
                    cx,
                )
            });
        let reply = (is_real && !message.deleted && !right_click_opens_actions).then(|| {
            let (view, key, handle) = (view.clone(), message.key.clone(), window.window_handle());
            boxed(move |cx| {
                let (view, key) = (view.clone(), key.clone());
                cx.defer(move |cx| {
                    handle
                        .update(cx, move |_, window, cx| {
                            view.update(cx, |this, cx| this.toggle_reply(&key, window, cx))
                                .ok();
                        })
                        .ok();
                });
            })
        });
        let files = (is_real && !message.deleted && !message.files.is_empty())
            .then(|| view.upgrade())
            .flatten()
            .map(|entity| {
                let state = self.app.read(cx);
                let sender = message.sender_id.as_deref().filter(|_| !message.own);
                FileActions {
                    external: sender.is_some_and(|sender| state.directory.is_external(sender)),
                    ..entity.read(cx).file_actions(
                        &state.downloads,
                        &message.key,
                        &message.files,
                        view.clone(),
                        state.web_pages.clone(),
                        cx,
                    )
                }
            });
        let original = (message.email.as_ref())
            .filter(|_| is_real && offers_original(message))
            .and_then(|email| email.original(message.subject.as_deref()));
        let email = original.zip(view.upgrade()).map(|(original, entity)| {
            let state = self.app.read(cx);
            entity.read(cx).file_actions(
                &state.downloads,
                &message.key,
                &[original],
                view.clone(),
                None,
                cx,
            )
        });
        let open_image = (is_real
            && !message.deleted
            && (!message.images.is_empty() || !message.adaptive_cards.is_empty()))
        .then(|| {
            let (open_view, open_key) = (view.clone(), message.key.clone());
            let (share_view, share_key) = (view.clone(), message.key.clone());
            ImageActions {
                open: Rc::new(move |image: &ImageRef, cx: &mut App| {
                    open_view
                        .update(cx, |this, cx| match image.video_url() {
                            Some(clip) => this.play_clip(&open_key, image, clip, cx),
                            None => this.open_image_viewer(&open_key, &image.url, cx),
                        })
                        .ok();
                }),
                share: Some(Rc::new(move |cx: &mut App| {
                    share_view
                        .update(cx, |this, cx| this.forward_message(&share_key, cx))
                        .ok();
                })),
            }
        });
        let bot = self.bot_identity(message, cx);
        let actionable_run = (is_real && !message.deleted)
            .then(|| self.agent_runs.borrow().get(&message.key).cloned())
            .flatten();
        let reaction_proposal = (is_real && !message.deleted)
            .then(|| self.reaction_pill(message))
            .flatten();
        let translation = (is_real && !message.deleted)
            .then(|| self.translation_actions(message))
            .flatten();
        ensure_cards_inputs(
            &self.app,
            &message.adaptive_cards,
            &message.conversation_id,
            &message.key,
            window,
            cx,
        );
        request_card_refreshes(
            &self.app,
            &message.adaptive_cards,
            &message.conversation_id,
            &message.key,
            cx,
        );
        let select = self
            .forward_selection
            .as_ref()
            .map(|snapshot| self.row_select(snapshot, message));
        let selecting = select.is_some();
        let locked = self.reply_lock(cx).is_some();
        let mut menu = menu;
        if let Some(menu) = menu.as_mut().filter(|_| locked) {
            menu.reply = None;
        }
        let open_context = open_context.filter(|_| !selecting);
        let open_menu = open_context.as_ref().map(|menu| menu.open.clone());
        let keys = self.keys.of(message, open_menu);
        let voice = with_key_stops(keys.is_inside(), || {
            self.voice_cards(message, !selecting, cx)
        });
        RowActions {
            under_author: None,
            keys,
            select,
            bot,
            delivery,
            reply: reply.filter(|_| !selecting && !locked),
            open_context,
            right_press: self.right_press.clone(),
            context_menu: context_menu.filter(|_| !selecting),
            hovered: hovered.filter(|_| !selecting),
            menu: menu.filter(|_| !selecting),
            scheduled_menu,
            react: react.filter(|_| !selecting),
            reaction_controls,
            add_reaction: add_reaction.filter(|_| !selecting),
            files: files.filter(|_| !selecting),
            email: email.filter(|_| !selecting),
            open_image: open_image.filter(|_| !selecting),
            voice,
            highlight: self
                .highlight
                .clone()
                .filter(|highlight| highlight.message_key == message.key),
            saved: self
                .app
                .read(cx)
                .is_saved(&message.conversation_id, &message.key),
            reminder: self
                .app
                .read(cx)
                .reminder(&message.conversation_id, &message.key)
                .map(|reminder| {
                    let due = crate::reminders::due_label(reminder.remind_at, chrono::Local::now());
                    crate::i18n::tr_with("message_row.reminder_due", &[("time", due.as_str())])
                        .into()
                }),
            new_post: false,
            read_aloud: window.is_a11y_active(),
            pinned: self
                .app
                .read(cx)
                .is_pinned(&message.conversation_id, &message.key),
            translation,
            timeline: self.timeline.clone(),
            agent_run: actionable_run,
            call: self.call_actions(message, cx),
            reaction_proposal,
            undo_delete: self.undo_delete_action(message, is_real, view, cx),
            compact: self.show_own_sender(cx),
            status_icons: self.app.read(cx).status_icons,
            appear: self.appearing.get(&message.key).cloned(),
        }
    }

    fn voice_cards(&self, message: &MessageRow, can_play: bool, cx: &App) -> Vec<AnyElement> {
        if message.deleted {
            return Vec::new();
        }
        let notes = message.voice_notes.iter().enumerate();
        notes
            .map(|(index, note)| {
                let id = format!("voice-{}-{index}", message.key);
                voice_note_card(&self.app, note, &id, can_play, cx)
            })
            .collect()
    }

    fn row_select(&self, snapshot: &SelectionSnapshot, message: &MessageRow) -> RowSelect {
        let (app, key) = (self.app.clone(), message.key.clone());
        RowSelect {
            checked: snapshot.selection.contains(&message.key),
            blocked: block_reason(message, &snapshot.selection, snapshot.image_count),
            toggle: Rc::new(move |cx| {
                app.update(cx, |state, cx| state.toggle_forward_selected(&key, cx))
            }),
        }
    }

    fn undo_delete_action(
        &self,
        message: &MessageRow,
        is_real: bool,
        view: &WeakEntity<ConversationView>,
        cx: &App,
    ) -> SharedRowAction {
        let restorable = is_real
            && self.app.read(cx).restorable_deletes.can_undo(
                &message.conversation_id,
                &message.key,
                message.own,
                message.deleted,
            );
        restorable.then(|| {
            let (view, key) = (view.clone(), message.key.clone());
            Rc::new(move |cx: &mut App| {
                view.update(cx, |this, cx| this.undo_delete(&key, cx)).ok();
            }) as Rc<dyn Fn(&mut App)>
        })
    }

    fn call_actions(&self, message: &MessageRow, cx: &App) -> CallActions {
        let Some(call) = &message.call else {
            return CallActions::none();
        };
        let app = self.app.clone();
        let conversation_id = message.conversation_id.clone();
        let joinable = call.started && app.read(cx).running_meeting(&conversation_id).is_some();
        let join = joinable.then(|| {
            boxed(move |cx| {
                app.update(cx, |state, cx| {
                    state.join_meeting_call(&conversation_id, cx)
                });
            })
        });
        let open = |recording: &RecordingCard| {
            let (view, message_id, url) = (
                self.view.clone(),
                recording.message_id.clone(),
                recording.url.clone(),
            );
            boxed(move |cx| {
                view.update(cx, |this, cx| {
                    this.open_recording(&message_id, url.as_deref(), cx)
                })
                .ok();
            })
        };
        let recording = call.recap.as_ref().map(|recap| &recap.recording);
        let directory = &self.app.read(cx).directory;
        let me = directory.me.as_ref().map(|me| me.user_id.clone());
        let share = call.recap.as_ref().and_then(|card| {
            Some(recap_share(
                self.app.clone(),
                SharedRecap {
                    url: card.recording.url.clone()?,
                    title: card.title.clone(),
                    date_line: card.date_line.clone(),
                    can_grant: me.is_some() && card.recording.organizer_id == me,
                },
            ))
        });
        let remove_expiration = recording
            .filter(|recording| me.is_some() && recording.organizer_id == me)
            .filter(|recording| recording.expires_in_days.is_some())
            .map(|recording| {
                let (view, message_id) = (self.view.clone(), recording.message_id.clone());
                boxed(move |cx| {
                    view.update(cx, |this, cx| this.keep_call_recording(&message_id, cx))
                        .ok();
                })
            });
        CallActions {
            join,
            recap: RecapActions {
                view_recap: recording.map(open),
                open_recording: recording.map(open),
                transcript: recording.map(open),
                share,
                remove_expiration,
            },
        }
    }

    fn translation_actions(&self, message: &MessageRow) -> Option<TranslationActions> {
        let line = message.translation.as_ref()?;
        let (app, conversation_id, key) = (
            self.app.clone(),
            message.conversation_id.clone(),
            message.key.clone(),
        );
        let translate: LineAction = {
            let (app, conversation_id, key) = (app.clone(), conversation_id.clone(), key.clone());
            Rc::new(move |cx: &mut App| {
                app.update(cx, |state, cx| {
                    state.translate_message(&conversation_id, &key, cx)
                });
            })
        };
        let never = match line {
            TranslationLine::Offer { language_code, .. } => {
                let language_code = language_code.clone();
                Some(Rc::new(move |cx: &mut App| {
                    app.update(cx, |state, cx| {
                        state.never_translate_language(&language_code, cx)
                    });
                }) as LineAction)
            }
            _ => None,
        };
        Some(TranslationActions { translate, never })
    }

    /// Opens the thread on one of its replies.
    pub fn open_thread_at(&self, root_key: String, reply_key: String) -> PostAction {
        let view = self.view.clone();
        Box::new(move |_, cx| {
            view.update(cx, |this, cx| {
                this.jump_into_pane(root_key.clone(), reply_key.clone(), false, cx)
            })
            .ok();
        })
    }

    pub fn open_thread_of(&self, message: &MessageRow) -> PostAction {
        self.open_by_root(message.key.clone(), |this, root_key, window, cx| {
            this.open_thread(root_key, window, cx)
        })
    }

    fn open_by_root(
        &self,
        root_key: String,
        run: fn(&mut ConversationView, String, &mut Window, &mut Context<ConversationView>),
    ) -> PostAction {
        let view = self.view.clone();
        Box::new(move |window, cx| {
            view.update(cx, |this, cx| run(this, root_key.clone(), window, cx))
                .ok();
        })
    }

    pub(super) fn request_author_presence(&self, message: &MessageRow, cx: &mut App) {
        let show_own = self.show_own_sender(cx);
        let Some(sender_id) = message
            .sender_id
            .as_deref()
            .filter(|_| !message.own || show_own)
        else {
            return;
        };
        if !self.app.read(cx).needs_presence_request(sender_id) {
            return;
        }
        let sender_id = sender_id.to_owned();
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| state.request_presence(vec![sender_id], cx));
        });
    }

    fn reply_lock(&self, cx: &App) -> Option<String> {
        let view = self.view.upgrade()?;
        let lock = view.read(cx).channel_lock(true, cx)?;
        Some(lock.text())
    }

    pub fn post_actions(&self, post: &PostRow, window: &mut Window, cx: &mut App) -> PostActions {
        self.request_author_presence(&post.root, cx);
        let message_key = post.root.key.clone();
        let is_local = message_key.starts_with(PENDING_KEY_PREFIX)
            || message_key.starts_with(SCHEDULED_KEY_PREFIX);
        // A reply that was also sent to the channel is a post here, and its thread is its root's.
        let root_key = thread_key(&post.root);
        let open_thread = match post.root.reply_root {
            // The line of a reply that is also a post of the channel: the thread opens on that reply.
            Some(_) => Some(self.open_thread_at(root_key.clone(), message_key.clone())),
            None => Some(
                self.open_by_root(root_key.clone(), |this, root_key, window, cx| {
                    this.open_thread(root_key, window, cx)
                }),
            ),
        };
        let open_reply = (!is_local).then(|| {
            self.open_by_root(root_key.clone(), |this, root_key, window, cx| {
                this.open_reply_editor(root_key, None, window, cx)
            })
        });
        let reply_editor = self
            .reply_editor
            .as_ref()
            .filter(|(open_root, _)| *open_root == root_key)
            .map(|(_, composer)| self.inline_reply_editor(composer));
        let post_lock = (self.view.upgrade())
            .and_then(|view| view.read(cx).post_lock(&post.root, cx))
            .map(WriteLock::text);
        let reply_lock = self.reply_lock(cx).or(post_lock);
        let mut root = self.message_actions(&post.root, window, cx);
        root.new_post = post.is_new;
        let mut replies: Vec<RowActions> = post
            .replies
            .iter()
            .map(|reply| self.message_actions(reply, window, cx))
            .collect();
        if !is_local {
            for actions in std::iter::once(&mut root).chain(replies.iter_mut()) {
                if actions.reply.is_some() {
                    actions.reply = Some(self.reply_in_thread(root_key.clone(), window));
                }
            }
        }
        if reply_lock.is_some() {
            for actions in std::iter::once(&mut root).chain(replies.iter_mut()) {
                actions.reply = None;
                if let Some(menu) = actions.menu.as_mut() {
                    menu.reply = None;
                }
            }
        }
        if post.summary.is_some()
            && !is_local
            && let Some(menu) = root.menu.as_mut()
        {
            let open: PostAction = self
                .open_by_root(root_key.clone(), |this, root_key, window, cx| {
                    this.open_thread(root_key, window, cx)
                });
            menu.open_thread = Some(Rc::from(open));
            // Teams has only Reply in thread on a post of a Threads channel.
            menu.reply = None;
        }
        let (fold_view, fold_root) = (self.view.clone(), root_key);
        PostActions {
            root,
            replies,
            open_thread,
            open_reply: open_reply.filter(|_| reply_lock.is_none()),
            reply_editor: reply_editor.filter(|_| reply_lock.is_none()),
            reply_lock,
            message_bounds: self.post_message_bounds.clone(),
            fold: PostFold {
                folds: self.post_folds.clone(),
                refresh: Rc::new(move |cx| {
                    let root_key = fold_root.clone();
                    fold_view
                        .update(cx, |this, cx| this.remeasure_post(root_key, cx))
                        .ok();
                }),
            },
        }
    }

    fn reply_in_thread(&self, root_key: String, window: &Window) -> Box<dyn Fn(&mut App)> {
        let (view, handle) = (self.view.clone(), window.window_handle());
        boxed(move |cx| {
            let (view, root_key) = (view.clone(), root_key.clone());
            cx.defer(move |cx| {
                handle
                    .update(cx, move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.open_reply_editor(root_key, None, window, cx)
                        })
                        .ok();
                    })
                    .ok();
            });
        })
    }

    fn inline_reply_editor(&self, composer: &Entity<Composer>) -> AnyElement {
        composer.clone().into_any_element()
    }
}

fn inline_emoji_image(url: String) -> ImageRef {
    let hash = url.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    ImageRef {
        id: format!("emoji-{hash:08x}"),
        url,
        width: None,
        height: None,
        alt: None,
    }
}

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::adaptive_card::cards_view;
use super::announcement_banner::announcement_banner;
use super::attachments::{attachments_view, message_body};
use super::avatar::{bot_avatar, person_avatar, with_presence};
use super::call_card::{CallActions, post_call_card};
use super::call_notice::notice_line;
use super::link_preview::{link_preview_card, meeting_join_chip};
use super::message_actions::{add_reaction_pill, message_toolbar};
use super::message_row::{
    BODY_SIZE, RowActions, deleted_tombstone, delivery_note, forwarded_header, has_text,
    on_right_click,
};
use super::profile_card::opens_profile;
use super::reaction_pills::{PILL_HEIGHT, reaction_pills};
use super::reaction_proposal_pill::reaction_pill;
use super::scheduled_toolbar::scheduled_toolbar;
use super::toolbar_placement::placed_toolbar;
use super::translation_line::translation_line;
use super::widgets::{icon, symbol};
use crate::active_appearance;
use crate::agents::run_chip;
use crate::data::Directory;
use crate::rows::{Delivery, MessageRow, PostRow};
use crate::theme;

const ROOT_AVATAR: f32 = 32.;
const REPLY_AVATAR: f32 = 20.;
const REPLY_AVATAR_GAP: f32 = 8.;
const AVATAR_GAP: f32 = 10.;
const CARD_PADDING: f32 = 12.;
const CARD_RADIUS: f32 = 10.;
const CARD_GAP: f32 = 12.;
const PINNED_LABEL: &str = "Pinned";
const SLOTS_PER_POST: usize = 64;
const TOOLBAR_RIGHT_INSET: f32 = 8.;
const SUBJECT_SIZE: f32 = 14.;
const FOOTER_AVATAR: f32 = 20.;
const FOOTER_BUTTON_PADDING: f32 = 6.;
const FOOTER_BUTTON_VERTICAL: f32 = 4.;
const REPLY_IN_THREAD: &str = "Reply in thread";
const NEW_STRIPE_WIDTH: f32 = 3.;
const NEW_BADGE_HEIGHT: f32 = 20.;
const NEW_LABEL: &str = "New";
const POST_IN_CHANNEL: &str = "Post in channel";
const POST_LABEL: &str = "Post";
const ANNOUNCEMENT_LABEL: &str = "Announcement";
pub const POST_IN_CHANNEL_ANNOUNCE_TAG: &str = "post-in-channel/announcement";
pub const POST_CARD_TAG: &str = "post-card";
pub const POST_AVATAR_TAG: &str = "post-card/avatar";
pub const POST_BODY_TAG: &str = "post-card/body";
pub const POST_FOOTER_AVATAR_TAG: &str = "post-card/footer-avatar";
pub const POST_IN_CHANNEL_TAG: &str = "post-in-channel";

pub type PostAction = Box<dyn Fn(&mut Window, &mut App)>;

pub struct PostActions {
    pub root: RowActions,
    pub replies: Vec<RowActions>,
    pub open_thread: Option<PostAction>,
    pub open_reply: Option<PostAction>,
    pub reply_editor: Option<AnyElement>,
    pub folded: bool,
    pub toggle_fold: Option<PostAction>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Root,
    Reply,
}

fn message_index(post_index: usize, slot: usize) -> usize {
    post_index * SLOTS_PER_POST + slot.min(SLOTS_PER_POST - 1)
}

fn edited_marker() -> Div {
    div()
        .text_size(px(11.))
        .italic()
        .text_color(theme::text_muted())
        .child("Edited")
}

fn pinned_marker() -> Div {
    h_flex()
        .gap(px(3.))
        .items_center()
        .text_size(px(11.))
        .text_color(theme::text_muted())
        .child(icon(IconName::Pin, 11., theme::text_muted()))
        .child(PINNED_LABEL)
}

fn message_content(
    row: &MessageRow,
    index: usize,
    directory: &Directory,
    actions: &RowActions,
    cx: &App,
) -> Div {
    let mut content = v_flex().gap(px(6.));
    if row.deleted {
        return content.child(deleted_tombstone(index, actions.undo_delete.clone()));
    }
    if row.forwarded {
        content = content.child(forwarded_header());
    }
    if has_text(row) {
        content = content.child(
            v_flex()
                .gap(px(6.))
                .text_size(px(BODY_SIZE))
                .line_height(relative(1.45))
                .text_color(theme::text_strong())
                .children(message_body(
                    &row.blocks,
                    &row.images,
                    &row.local_images,
                    &row.sent_previews,
                    &format!("message-{index}"),
                    false,
                    directory,
                    actions.open_image.as_ref(),
                    cx,
                )),
        );
    }
    content = content.children(attachments_view(
        &row.blocks,
        &row.images,
        &row.local_images,
        &row.sent_previews,
        &row.files,
        &format!("message-{index}"),
        directory,
        actions.files.as_ref(),
        actions.open_image.as_ref(),
    ));
    content = content.children(
        row.meeting_link
            .clone()
            .map(|url| meeting_join_chip(format!("message-{index}-join"), url)),
    );
    content = content.children(row.link_preview.as_ref().map(|preview| {
        link_preview_card(
            preview,
            format!("message-{index}-link"),
            directory,
            false,
            None,
        )
    }));
    content = content.children(cards_view(
        &row.adaptive_cards,
        &row.conversation_id,
        &row.key,
        actions
            .open_image
            .as_ref()
            .and_then(|actions| actions.share.clone()),
        cx,
    ));
    if !row.reactions.is_empty() {
        content = content.child(
            h_flex()
                .gap(px(4.))
                .flex_wrap()
                .items_center()
                .child(reaction_pills(
                    &row.reactions,
                    index,
                    false,
                    directory,
                    actions.react.clone(),
                    actions.reaction_controls.as_ref(),
                ))
                .children(
                    actions
                        .add_reaction
                        .clone()
                        .map(|adder| add_reaction_pill(adder, PILL_HEIGHT, cx)),
                ),
        );
    }
    content
}

fn message_header(
    row: &MessageRow,
    index: usize,
    author: String,
    profile_user: Option<&str>,
    saved: bool,
    pinned: bool,
) -> Div {
    h_flex()
        .gap(px(6.))
        .items_center()
        .child(author_name(index, author, profile_user))
        .child(
            div()
                .text_size(px(11.))
                .text_color(theme::text_muted())
                .child(row.time.clone()),
        )
        .when(row.edited, |line| line.child(edited_marker()))
        .when(pinned, |line| line.child(pinned_marker()))
        .when(saved, |line| {
            line.child(icon(IconName::Bookmark, 12., theme::accent_text()))
        })
        .when(row.delivery == Delivery::Sending, |line| {
            line.child(symbol("schedule", 13., theme::text_muted()))
        })
}

fn author_name(index: usize, author: String, profile_user: Option<&str>) -> Stateful<Div> {
    opens_profile(
        div().id(ElementId::Name(format!("post-author-{index}").into())),
        profile_user,
    )
    .text_size(px(13.))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(theme::text())
    .child(author)
}

fn message_block(
    row: &MessageRow,
    index: usize,
    role: Role,
    mut actions: RowActions,
    directory: &Directory,
    cx: &App,
) -> Stateful<Div> {
    let size = if role == Role::Root {
        ROOT_AVATAR
    } else {
        REPLY_AVATAR
    };
    let author = actions
        .bot
        .as_ref()
        .map_or_else(|| row.author.clone(), |bot| bot.name.clone());
    let avatar = match (&actions.bot, row.sender_id.as_deref()) {
        (Some(bot), _) => bot_avatar(bot, size),
        (None, Some(sender_id)) if role == Role::Root => with_presence(
            person_avatar(directory, Some(sender_id), &row.author, size),
            directory.presence_of(sender_id),
            size,
            theme::row_hover(),
        )
        .into_any_element(),
        (None, sender_id) => person_avatar(directory, sender_id, &row.author, size),
    };
    if let (Role::Reply, Some(call)) = (role, &row.call) {
        let recap = std::mem::replace(&mut actions.call, CallActions::none()).recap;
        return div()
            .id(ElementId::Name(format!("post-message-{index}").into()))
            .w_full()
            .px(px(CARD_PADDING))
            .pb(px(CARD_PADDING))
            .bg(theme::reply_surface())
            .child(notice_line(call, index, directory, recap));
    }
    let profile_user = row.sender_id.as_deref().filter(|_| actions.bot.is_none());
    let content = match &row.call {
        Some(call) => v_flex().child(post_call_card(
            call,
            index,
            std::mem::replace(&mut actions.call, CallActions::none()),
            directory,
        )),
        None => message_content(row, index, directory, &actions, cx),
    };
    let saved = actions.saved;
    let pinned = actions.pinned && role == Role::Root;
    let RowActions {
        delivery,
        reply,
        hovered,
        menu,
        scheduled_menu,
        highlighted,
        translation: translation_actions,
        timeline,
        agent_run,
        reaction_proposal,
        open_context,
        right_press,
        context_menu,
        ..
    } = actions;
    let note = delivery_note(row, delivery, index);
    let translation = translation_line(row, index, translation_actions.as_ref());
    let subject = row
        .subject
        .clone()
        .filter(|_| role == Role::Root)
        .map(|subject| {
            div()
                .text_size(px(SUBJECT_SIZE))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text())
                .child(subject)
        });
    let banner = row
        .banner
        .as_ref()
        .filter(|_| role == Role::Root && !row.deleted)
        .map(|banner| announcement_banner(banner, directory));
    let details = v_flex()
        .w_full()
        .min_w_0()
        .gap(px(6.))
        .children(banner)
        .children(subject)
        .child(content)
        .children(translation)
        .children(note)
        .children(agent_run.map(|run| run_chip(&run, theme::surface_raised())))
        .children(reaction_proposal.map(|pill| reaction_pill(pill, &row.key)));
    let avatar = opens_profile(
        div().id(ElementId::Name(format!("post-avatar-{index}").into())),
        profile_user,
    )
    .w(px(size))
    .flex_none()
    .child(avatar);
    let layout = match role {
        Role::Root => v_flex()
            .w_full()
            .gap(px(8.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(AVATAR_GAP))
                    .child(avatar.debug_selector(|| POST_AVATAR_TAG.into()))
                    .child(message_header(
                        row,
                        index,
                        author,
                        profile_user,
                        saved,
                        pinned,
                    )),
            )
            .child(details.debug_selector(|| POST_BODY_TAG.into())),
        Role::Reply => h_flex()
            .items_start()
            .gap(px(REPLY_AVATAR_GAP))
            .child(avatar)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(message_header(
                        row,
                        index,
                        author,
                        profile_user,
                        saved,
                        pinned,
                    ))
                    .child(details),
            ),
    };
    div()
        .id(ElementId::Name(format!("post-message-{index}").into()))
        .relative()
        .w_full()
        .p(px(CARD_PADDING))
        .when(role == Role::Reply, |block| {
            block.bg(theme::reply_surface())
        })
        .when(highlighted, |block| block.bg(theme::accent().opacity(0.2)))
        .when_some(hovered, |block, hovered| {
            block.on_hover(move |is_hovered, _, cx| hovered(*is_hovered, cx))
        })
        .map(|block| on_right_click(block, &row.key, right_press, open_context, reply))
        .children(context_menu)
        .child(layout)
        .when_some(menu, |block, menu| {
            block.child(placed_toolbar(
                message_toolbar(menu, cx),
                timeline.clone(),
                TOOLBAR_RIGHT_INSET,
            ))
        })
        .when_some(scheduled_menu, |block, menu| {
            block.child(placed_toolbar(
                scheduled_toolbar(menu),
                timeline.clone(),
                TOOLBAR_RIGHT_INSET,
            ))
        })
}

fn replies_link(label: String, post_index: usize, open: Option<PostAction>) -> Stateful<Div> {
    div()
        .id(ElementId::Name(format!("post-replies-{post_index}").into()))
        .pl(px(CARD_PADDING + REPLY_AVATAR + REPLY_AVATAR_GAP))
        .pr(px(CARD_PADDING))
        .pb(px(8.))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::accent_text())
        .when_some(open, |link, open| {
            link.cursor_pointer()
                .hover(|link| link.text_color(theme::accent_soft()))
                .on_click(move |_, window, cx| open(window, cx))
        })
        .child(label)
}

fn reply_footer(
    post_index: usize,
    open: Option<PostAction>,
    editor: Option<AnyElement>,
    directory: &Directory,
    outline: Option<Hsla>,
) -> Option<Div> {
    let footer = v_flex()
        .w_full()
        .px(px(CARD_PADDING - FOOTER_BUTTON_PADDING))
        .rounded_b(px(CARD_RADIUS))
        .bg(theme::reply_surface());
    let own_avatar = directory.me.as_ref().map(|me| {
        div()
            .debug_selector(|| POST_FOOTER_AVATAR_TAG.into())
            .flex_none()
            .child(person_avatar(
                directory,
                Some(&me.user_id),
                &me.display_name,
                FOOTER_AVATAR,
            ))
    });
    if let Some(editor) = editor {
        return Some(
            footer.px(px(CARD_PADDING)).py(px(8.)).child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .children(own_avatar)
                    .child(div().flex_1().min_w_0().child(editor)),
            ),
        );
    }
    let open = open?;
    Some(
        footer.px(px(CARD_PADDING)).py(px(8.)).child(
            h_flex()
                .w_full()
                .gap(px(AVATAR_GAP))
                .items_center()
                .children(own_avatar)
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("post-reply-{post_index}").into()))
                        .flex_1()
                        .min_w_0()
                        .h(px(36.))
                        .px(px(12.))
                        .items_center()
                        .rounded(px(8.))
                        .bg(theme::surface_raised())
                        .when_some(outline, |button, color| {
                            button.border_1().border_color(color)
                        })
                        .cursor_pointer()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_muted())
                        .hover(|button| {
                            button
                                .bg(theme::popup_hover())
                                .text_color(theme::text_soft())
                        })
                        .on_click(move |_, window, cx| open(window, cx))
                        .child(REPLY_IN_THREAD),
                ),
        ),
    )
}

fn card_action(label: &'static str, glyph: IconName, primary: bool) -> Div {
    let color = if primary {
        theme::accent_text()
    } else {
        theme::text()
    };
    h_flex()
        .h(px(32.))
        .px(px(12.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .when(primary, |action| action.bg(theme::reply_surface()))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(icon(glyph, 14., color))
        .child(label)
}

pub fn post_in_channel_card(
    directory: &Directory,
    open: PostAction,
    announce: PostAction,
    cx: &App,
) -> AnyElement {
    let outline = active_appearance::highlight_color(cx);
    let own_avatar = directory.me.as_ref().map(|me| {
        div().flex_none().child(person_avatar(
            directory,
            Some(&me.user_id),
            &me.display_name,
            ROOT_AVATAR,
        ))
    });
    v_flex()
        .id(POST_IN_CHANNEL_TAG)
        .debug_selector(|| POST_IN_CHANNEL_TAG.into())
        .w_full()
        .p(px(CARD_PADDING))
        .gap(px(CARD_GAP))
        .rounded(px(CARD_RADIUS))
        .bg(theme::surface_raised())
        .when_some(outline, |card, color| card.border_1().border_color(color))
        .cursor_pointer()
        .on_click(move |_, window, cx| open(window, cx))
        .child(
            h_flex()
                .gap(px(AVATAR_GAP))
                .items_center()
                .children(own_avatar)
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                        .child(POST_IN_CHANNEL),
                ),
        )
        .child(
            h_flex()
                .gap(px(4.))
                .child(card_action(POST_LABEL, IconName::MessageSquare, true))
                .child(
                    card_action(ANNOUNCEMENT_LABEL, IconName::Megaphone, false)
                        .id(POST_IN_CHANNEL_ANNOUNCE_TAG)
                        .debug_selector(|| POST_IN_CHANNEL_ANNOUNCE_TAG.into())
                        .hover(|action| action.bg(theme::reply_surface()))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            announce(window, cx);
                        }),
                ),
        )
        .into_any_element()
}

fn new_post_badge(cx: &App) -> Div {
    let highlight = active_appearance::highlight_color_or_accent(cx);
    div()
        .absolute()
        .top(px(CARD_PADDING + (ROOT_AVATAR - NEW_BADGE_HEIGHT) / 2.))
        .right(px(CARD_PADDING))
        .h(px(NEW_BADGE_HEIGHT))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(highlight.opacity(0.18))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(highlight)
        .child(NEW_LABEL)
}

fn new_post_stripe(cx: &App) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w(px(NEW_STRIPE_WIDTH))
        .rounded_l(px(CARD_RADIUS))
        .bg(active_appearance::highlight_color_or_accent(cx))
}

fn post_preview_text(post: &PostRow) -> String {
    if let Some(subject) = post
        .root
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return subject.to_owned();
    }
    "(folded post)".to_owned()
}

fn render_folded_post(
    post: &PostRow,
    index: usize,
    toggle_fold: Option<PostAction>,
    directory: &Directory,
    cx: &App,
) -> AnyElement {
    let total_replies = post.replies.len() + post.hidden_reply_count;
    let reply_badge = (total_replies > 0).then(|| {
        if total_replies == 1 {
            "1 reply".to_owned()
        } else {
            format!("{total_replies} replies")
        }
    });
    let avatar = person_avatar(
        directory,
        post.root.sender_id.as_deref(),
        &post.root.author,
        FOOTER_AVATAR,
    );
    let mut row = h_flex()
        .id(ElementId::Name(format!("post-folded-{index}").into()))
        .debug_selector(|| POST_CARD_TAG.into())
        .relative()
        .w_full()
        .px(px(CARD_PADDING))
        .py(px(8.))
        .gap(px(8.))
        .items_center()
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .hover(|el| el.bg(theme::reply_surface()))
        .cursor_pointer()
        .when_some(toggle_fold, |el, toggle| {
            el.on_click(move |_, window, cx| toggle(window, cx))
        })
        .child(icon(IconName::ChevronRight, 14., theme::text_muted()))
        .child(div().flex_none().child(avatar))
        .child(
            div()
                .flex_none()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_strong())
                .child(post.root.author.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .text_color(theme::text_muted())
                .child(post_preview_text(post)),
        )
        .when_some(reply_badge, |el, label| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(label),
            )
        })
        .child(
            div()
                .flex_none()
                .text_size(px(11.))
                .text_color(theme::text_muted())
                .child(post.root.time.clone()),
        );
    if post.is_new {
        row = row.child(new_post_stripe(cx));
    }
    div()
        .w_full()
        .px(px(20.))
        .pt(px(6.))
        .child(row)
        .into_any_element()
}

pub fn render_post(
    post: &PostRow,
    index: usize,
    actions: PostActions,
    directory: &Directory,
    cx: &App,
) -> AnyElement {
    let PostActions {
        root,
        replies,
        open_thread,
        open_reply,
        reply_editor,
        folded,
        toggle_fold,
    } = actions;
    if folded {
        return render_folded_post(post, index, toggle_fold, directory, cx);
    }
    let mut card = v_flex()
        .debug_selector(|| POST_CARD_TAG.into())
        .relative()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .child(message_block(
            &post.root,
            message_index(index, 0),
            Role::Root,
            root,
            directory,
            cx,
        ));
    if let Some(label) = post.hidden_replies_label() {
        card = card.child(replies_link(label, index, open_thread));
    }
    let has_footer = open_reply.is_some() || reply_editor.is_some();
    let reply_count = post.replies.len();
    for (position, (reply, actions)) in post.replies.iter().zip(replies).enumerate() {
        let closes_card = !has_footer && position + 1 == reply_count;
        card = card.child(
            message_block(
                reply,
                message_index(index, position + 1),
                Role::Reply,
                actions,
                directory,
                cx,
            )
            .when(closes_card, |block| block.rounded_b(px(CARD_RADIUS))),
        );
    }
    let outline = active_appearance::highlight_color(cx);
    card = card.children(reply_footer(
        index,
        open_reply,
        reply_editor,
        directory,
        outline,
    ));
    if let Some(toggle) = toggle_fold {
        let right_inset = if post.is_new {
            CARD_PADDING + 52.
        } else {
            CARD_PADDING
        };
        card = card.child(
            h_flex()
                .id(ElementId::Name(format!("post-fold-{index}").into()))
                .absolute()
                .top(px(CARD_PADDING + (ROOT_AVATAR - 22.) / 2.))
                .right(px(right_inset))
                .size(px(22.))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|el| el.bg(theme::reply_surface()))
                .on_click(move |_, window, cx| toggle(window, cx))
                .child(icon(IconName::ChevronDown, 14., theme::text_muted())),
        );
    }
    if post.is_new {
        card = card.child(new_post_stripe(cx)).child(new_post_badge(cx));
    }
    div()
        .w_full()
        .px(px(20.))
        .pt(px(CARD_GAP))
        .child(card)
        .into_any_element()
}

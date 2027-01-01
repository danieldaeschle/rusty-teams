use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::banner_image::prepare_banner_image;
use teams_core::{AnnouncementBanner, BannerBackground};

use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer, ComposerEvent};
use crate::active_locale::localized_input;
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme;
use crate::views::announcement_banner::{
    BANNER_COLORS, banner_fill, banner_frame, color_label, headline_style,
};
use crate::views::avatar::person_avatar;
use crate::views::widgets::symbol;

pub const POST_CARD_HEADER_TAG: &str = "composer/post/header";
pub const POST_CARD_SUBJECT_TAG: &str = "composer/post/subject";
pub const POST_CARD_DIVIDER_TAG: &str = "composer/post/divider";
pub const POST_CARD_FOOTER_TAG: &str = "composer/post/footer";
pub const POST_CARD_SEND_TAG: &str = "composer/post/send";
pub const POST_ANNOUNCEMENT_TAG: &str = "composer/post/announcement";
pub const POST_ANNOUNCEMENT_TOGGLE_TAG: &str = "composer/post/announcement-toggle";
pub const POST_AUDIENCE_TAG: &str = "composer/post/audience";
const DEMO_AUDIENCE: usize = 24;
/// Teams web: `showAtMentionWarningBannerMinimumThreshold`.
const MENTION_AUDIENCE_THRESHOLD: usize = 20;
const AUDIENCE_HEIGHT: f32 = 32.;
const ANNOUNCEMENT_TOOLTIP: &str = "composer.post.announcement";
const BANNER_IMAGE_TOOLTIP: &str = "composer.post.upload_image";
const HEADLINE_PLACEHOLDER: &str = "composer.post.headline";
pub const SUBJECT_PLACEHOLDER: &str = "composer.post.subject";
const SUBHEADING_PLACEHOLDER: &str = "composer.post.subheading";
const HEADLINE_SIZE: f32 = 32.;
const COMPOSER_BANNER_HEIGHT: f32 = 240.;
const HEADLINE_LINE: f32 = 1.25;
const SWATCH_SIZE: f32 = 18.;
const SWATCH_RING: f32 = 2.;
const SWATCH_GAP: f32 = 6.;
const SWATCH_INSET: f32 = 8.;
const POST_LABEL: &str = "composer.post.post";
const AUTHOR_AVATAR: f32 = 24.;
const CARD_INSET: f32 = 12.;
const SUBJECT_SIZE: f32 = 18.;
const CHAT_SUBJECT_SIZE: f32 = 15.;
const CHAT_SUBJECT_INSET: f32 = 8.;
pub const CHAT_SUBJECT_TAG: &str = "composer/chat-subject";
const SUBJECT_LINE: f32 = 1.4;
const INPUT_TEXT_SCALE: f32 = 0.875;
const SUBJECT_INSET: f32 = 8.;
const TEXT_INSET: f32 = 16.;
const SUBHEADING_GAP: f32 = 8.;

pub(super) struct AnnouncementDraft {
    pub(super) headline: Entity<InputState>,
    #[cfg(target_os = "macos")]
    previous_headline: String,
    color: &'static str,
    image: Option<String>,
    _changes: Subscription,
}

impl AnnouncementDraft {
    fn background(&self) -> BannerBackground {
        match &self.image {
            Some(path) => BannerBackground::LocalImage(path.clone()),
            None => BannerBackground::Color(self.color.to_owned()),
        }
    }
}

pub fn audience_hint(count: usize) -> String {
    match count {
        1 => tr("composer.post.audience_one"),
        count => tr_with(
            "composer.post.audience_many",
            &[("count", &count.to_string())],
        ),
    }
}

pub(crate) fn show_audience_hint(
    is_announcement: bool,
    mentions_broad_target: bool,
    count: usize,
) -> bool {
    is_announcement || (mentions_broad_target && count >= MENTION_AUDIENCE_THRESHOLD)
}

impl Composer {
    /// Shows the channel post layout with `subject` above the body, or the chat layout when `None`.
    pub fn set_post_layout(&mut self, subject: Option<Entity<InputState>>, cx: &mut Context<Self>) {
        let changed = self.post_subject.as_ref().map(Entity::entity_id)
            != subject.as_ref().map(Entity::entity_id);
        self.post_subject = subject;
        if self.post_subject.is_none() {
            self.announcement = None;
        }
        if changed {
            #[cfg(target_os = "macos")]
            {
                self.previous_subject = self
                    .post_subject
                    .as_ref()
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default();
            }
            self.schedule_draft_save(cx);
            cx.notify();
        }
    }

    /// Gives the composer of a Threads channel its subject line. It is not the post card: the line
    /// shows under the format bar, or while it holds text, and there is no announcement.
    pub fn set_chat_subject(
        &mut self,
        subject: Option<Entity<InputState>>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.chat_subject.as_ref().map(Entity::entity_id)
            != subject.as_ref().map(Entity::entity_id);
        self.chat_subject = subject;
        if changed {
            #[cfg(target_os = "macos")]
            {
                // What is there already was not typed just now.
                self.previous_subject = self
                    .subject_input()
                    .map(|subject| subject.read(cx).value().to_string())
                    .unwrap_or_default();
            }
            cx.notify();
        }
    }

    /// The chat subject belongs to a new post and to the edit of a post, not to the edit of a reply.
    fn edits_post_or_nothing(&self) -> bool {
        self.editing.as_ref().is_none_or(|edit| edit.post)
    }

    /// Whether the subject line is the one of the message in the box: of the post card, or of the
    /// chat composer of a Threads channel.
    pub(super) fn subject_applies(&self) -> bool {
        self.post_layout() || (self.chat_subject.is_some() && self.edits_post_or_nothing())
    }

    /// Whether this is the chat composer of a Threads channel, with a subject line to offer.
    pub fn has_chat_subject(&self) -> bool {
        self.chat_subject.is_some()
    }

    /// The input that holds the subject, of the post card or of the chat composer.
    fn subject_input(&self) -> Option<&Entity<InputState>> {
        self.post_subject.as_ref().or(self.chat_subject.as_ref())
    }

    #[cfg(target_os = "macos")]
    pub fn apply_macos_subject_typing_aid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(subject) = self.subject_input().cloned() else {
            return;
        };
        let app = self.app.clone();
        let mut previous = std::mem::take(&mut self.previous_subject);
        super::spelling::apply_macos_input_typing_aid(&subject, &mut previous, &app, window, cx);
        self.previous_subject = previous;
    }

    pub fn has_restored_subject(&self) -> bool {
        self.restored_subject.is_some()
    }

    /// `Some` while a loaded post draft still waits for its card.
    pub fn take_restored_subject(&mut self) -> Option<Option<String>> {
        self.restored_subject.take()
    }

    pub(super) fn post_layout(&self) -> bool {
        self.post_subject.is_some() && self.editing.as_ref().is_none_or(|edit| edit.post)
    }

    pub(super) fn set_post_subject(
        &self,
        subject: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = self.subject_input() {
            input.update(cx, |input, cx| {
                input.set_value(subject.to_owned(), window, cx)
            });
        }
    }

    pub(super) fn begin_post_edit(
        &mut self,
        subject: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_announcement(window, cx);
        self.set_post_subject(subject.unwrap_or_default(), window, cx);
    }

    /// Gives an edit that began in the thread its subject field once the post shows in the feed.
    pub fn edit_as_post(
        &mut self,
        subject: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subject_input().is_none() {
            return;
        }
        let Some(edit) = self.editing.as_mut().filter(|edit| !edit.post) else {
            return;
        };
        edit.post = true;
        let draft_subject = self.post_subject_text(cx);
        if let Some((draft, ..)) = &mut self.draft_before_edit {
            draft.subject = draft.subject.take().or(draft_subject);
        }
        self.begin_post_edit(subject, window, cx);
        cx.notify();
    }

    pub(super) fn post_subject_text(&self, cx: &App) -> Option<String> {
        let subject = if self.post_layout() {
            self.post_subject.as_ref()
        } else {
            // An edit of a reply leaves the title of the post alone, as in a thread.
            self.chat_subject
                .as_ref()
                .filter(|_| self.edits_post_or_nothing())
        }?;
        let text = subject.read(cx).value().trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// The subject line of the chat composer: under the open format bar, and as long as it has text.
    pub(super) fn render_chat_subject(&self, cx: &mut Context<Self>) -> Option<Div> {
        let subject = self.chat_subject.as_ref().filter(|_| !self.post_layout())?;
        // The subject of a post that is being edited is always there to change.
        let editing_post = self.editing.as_ref().is_some_and(|edit| edit.post);
        // Markdown mode hides the format bar and its button, so the bar cannot reveal the line there.
        let bar_shown = self.format_bar_open() && !self.app.read(cx).markdown_mode;
        if !self.edits_post_or_nothing()
            || !(editing_post || bar_shown || !subject.read(cx).value().trim().is_empty())
        {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .child(
                    div()
                        .debug_selector(|| CHAT_SUBJECT_TAG.into())
                        .w_full()
                        .px(px(CHAT_SUBJECT_INSET))
                        .py(px(4.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(
                            Input::new(subject)
                                .appearance(false)
                                .bordered(false)
                                .h(px(CHAT_SUBJECT_SIZE * SUBJECT_LINE))
                                .line_height(px(CHAT_SUBJECT_SIZE * SUBJECT_LINE))
                                .with_size(Size::Size(px(CHAT_SUBJECT_SIZE / INPUT_TEXT_SCALE))),
                        ),
                )
                .child(div().w_full().h(px(1.)).bg(theme::border())),
        )
    }

    /// Saves the draft with its post subject and banner before the post card closes.
    pub fn leave_conversation(
        &mut self,
        next_conversation_id: &str,
        next_thread_root: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_in(next_conversation_id, next_thread_root) {
            self.save_draft_now(cx);
            let carry = self.carry_images_into.as_deref() == Some(next_conversation_id);
            self.leave_place(carry, cx);
            self.conversation_id = None;
        }
    }

    /// The next new chat starts with an empty box, although it has no conversation id either.
    pub fn leave_new_chat(&mut self) {
        self.conversation_id.take_if(|id| id.is_empty());
    }

    pub fn has_announcement(&self) -> bool {
        self.announcement.is_some()
    }

    pub fn has_headline(&self, cx: &App) -> bool {
        self.announcement
            .as_ref()
            .is_some_and(|draft| !draft.headline.read(cx).value().trim().is_empty())
    }

    pub(super) fn announcement_banner(&self, cx: &App) -> Option<AnnouncementBanner> {
        let draft = self.announcement.as_ref().filter(|_| self.post_layout())?;
        let title = draft.headline.read(cx).value().trim().to_owned();
        (!title.is_empty()).then(|| AnnouncementBanner {
            title,
            background: draft.background(),
        })
    }

    pub(super) fn restore_announcement(
        &mut self,
        banner: Option<&AnnouncementBanner>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match banner {
            Some(banner) => {
                let color = match &banner.background {
                    BannerBackground::Color(color) => BANNER_COLORS
                        .into_iter()
                        .find(|known| known == color)
                        .unwrap_or(BANNER_COLORS[0]),
                    BannerBackground::Image(_) | BannerBackground::LocalImage(_) => {
                        BANNER_COLORS[0]
                    }
                };
                self.open_announcement(color, window, cx);
                if let Some(draft) = self.announcement.as_mut() {
                    if let BannerBackground::LocalImage(path) = &banner.background {
                        draft.image = Some(path.clone());
                    }
                    let title = banner.title.clone();
                    #[cfg(target_os = "macos")]
                    {
                        draft.previous_headline = title.clone();
                    }
                    draft
                        .headline
                        .update(cx, |input, cx| input.set_value(title, window, cx));
                }
            }
            None => self.close_announcement(window, cx),
        }
    }

    pub fn begin_announcement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.announcement.is_none() {
            self.toggle_announcement(window, cx);
        }
    }

    pub(super) fn toggle_announcement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.announcement.is_some() {
            self.close_announcement(window, cx);
            self.focus(window, cx);
        } else {
            self.open_announcement(BANNER_COLORS[0], window, cx);
            if let Some(draft) = &self.announcement {
                draft
                    .headline
                    .update(cx, |input, cx| input.focus(window, cx));
            }
        }
    }

    fn open_announcement(
        &mut self,
        color: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let headline = localized_input(|| tr(HEADLINE_PLACEHOLDER), window, cx);
        let changes = cx.subscribe_in(
            &headline,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    #[cfg(target_os = "macos")]
                    if let Some((headline, mut previous, app)) =
                        this.announcement.as_mut().map(|draft| {
                            (
                                draft.headline.clone(),
                                std::mem::take(&mut draft.previous_headline),
                                this.app.clone(),
                            )
                        })
                    {
                        super::spelling::apply_macos_input_typing_aid(
                            &headline,
                            &mut previous,
                            &app,
                            window,
                            cx,
                        );
                        if let Some(draft) = this.announcement.as_mut() {
                            draft.previous_headline = previous;
                        }
                    }
                    this.schedule_draft_save(cx);
                }
            },
        );
        self.announcement = Some(AnnouncementDraft {
            headline,
            #[cfg(target_os = "macos")]
            previous_headline: String::new(),
            color,
            image: None,
            _changes: changes,
        });
        self.set_subject_placeholder(tr(SUBHEADING_PLACEHOLDER), window, cx);
        self.audience_asked = None;
        self.load_audience(cx);
        self.schedule_draft_save(cx);
        cx.notify();
    }

    fn pick_banner_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(source) = paths.into_iter().next() else {
                return;
            };
            let prepared = cx
                .background_executor()
                .spawn(async move { prepare_banner_image(&source) })
                .await;
            this.update(cx, |this, cx| match prepared {
                Ok(path) => {
                    if let Some(draft) = this.announcement.as_mut() {
                        draft.image = Some(path.to_string_lossy().into_owned());
                        this.schedule_draft_save(cx);
                        cx.notify();
                    }
                }
                Err(error) => log::warn!("banner image: {error}"),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn close_announcement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.announcement.take().is_some() {
            self.set_subject_placeholder(tr(SUBJECT_PLACEHOLDER), window, cx);
            self.schedule_draft_save(cx);
            cx.notify();
        }
    }

    pub(super) fn load_audience(&mut self, cx: &mut Context<Self>) {
        let Some(channel_id) = self.conversation_id.clone() else {
            return;
        };
        if self
            .audience
            .as_ref()
            .is_some_and(|(id, _)| *id == channel_id)
        {
            return;
        }
        let state = self.app.read(cx);
        if state.mode.demo {
            self.audience = Some((channel_id, DEMO_AUDIENCE));
            return;
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        if self.audience_asked.as_ref() == Some(&channel_id) {
            return;
        }
        self.audience_asked = Some(channel_id.clone());
        let lookup = channel_id.clone();
        let receiver = runtime::spawn(async move { engine.channel_member_count(&lookup).await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(count)) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| this.audience_arrived(channel_id, count, cx))
                .ok();
        })
        .detach();
    }

    pub(super) fn audience_arrived(
        &mut self,
        channel_id: String,
        count: usize,
        cx: &mut Context<Self>,
    ) {
        if self.audience_asked.as_ref() == Some(&channel_id) {
            self.audience_asked = None;
        }
        if self.conversation_id.as_ref() == Some(&channel_id) {
            self.audience = Some((channel_id, count));
            cx.notify();
        }
    }

    pub(super) fn mentions_team_or_channel(&self, cx: &App) -> bool {
        self.input.read(cx).tokens().iter().any(|span| {
            self.mention_inputs
                .get(span.token().id().as_ref())
                .is_some_and(|mention| {
                    matches!(
                        mention.target,
                        teams_core::MentionTarget::Team { .. }
                            | teams_core::MentionTarget::Channel { .. }
                    )
                })
        })
    }

    /// How many people read what is written here, where Teams says it.
    pub(super) fn announced_audience(&self, cx: &App) -> Option<usize> {
        let here = self.conversation_id.as_ref()?;
        if let Some(count) = self.app.read(cx).warning_channels.get(here) {
            return Some(*count);
        }
        let is_announcement = self.announcement.is_some() && self.post_layout();
        let mentions_broad = self.mentions_team_or_channel(cx);
        let (channel_id, count) = self.audience.as_ref()?;
        (here == channel_id && show_audience_hint(is_announcement, mentions_broad, *count))
            .then_some(*count)
    }

    pub(super) fn render_audience_hint(&self, cx: &App) -> Option<Div> {
        self.announced_audience(cx).map(|count| {
            h_flex()
                .debug_selector(|| POST_AUDIENCE_TAG.into())
                .w_full()
                .h(px(AUDIENCE_HEIGHT))
                .mb(px(8.))
                .px(px(CARD_INSET))
                .items_center()
                .rounded(px(10.))
                .bg(theme::surface_raised())
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(audience_hint(count))
        })
    }

    pub fn subject_placeholder(&self) -> String {
        if self.announcement.is_some() {
            tr(SUBHEADING_PLACEHOLDER)
        } else {
            tr(SUBJECT_PLACEHOLDER)
        }
    }

    pub fn sync_subject_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_subject_placeholder(self.subject_placeholder(), window, cx);
    }

    fn set_subject_placeholder(
        &self,
        placeholder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(subject) = self.subject_input() {
            subject.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    pub(super) fn render_announcement_toggle(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.post_layout() || self.editing.is_some() {
            return None;
        }
        let active = self.announcement.is_some();
        Some(
            div()
                .id("composer-post-announcement")
                .button_named(tr(ANNOUNCEMENT_TOOLTIP))
                .aria_toggled(active.into())
                .debug_selector(|| POST_ANNOUNCEMENT_TOGGLE_TAG.into())
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .when(active, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .tooltip(|window, cx| Tooltip::new(tr(ANNOUNCEMENT_TOOLTIP)).build(window, cx))
                .child(symbol(
                    "campaign",
                    COMPOSER_ICON_SIZE,
                    if active {
                        theme::accent_soft()
                    } else {
                        theme::text_muted()
                    },
                ))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_announcement(window, cx))),
        )
    }

    fn render_announcement(&self, cx: &mut Context<Self>) -> Option<Div> {
        let draft = self.announcement.as_ref()?;
        let directory = &self.app.read(cx).directory;
        let swatches = h_flex()
            .absolute()
            .right(px(SWATCH_INSET))
            .bottom(px(SWATCH_INSET))
            .gap(px(SWATCH_GAP))
            .children(BANNER_COLORS.into_iter().map(|color| {
                let selected = color == draft.color && draft.image.is_none();
                div()
                    .id(ElementId::Name(format!("composer-banner-{color}").into()))
                    .button_named(color_label(color))
                    .aria_toggled(selected.into())
                    .size(px(SWATCH_SIZE))
                    .rounded_full()
                    .border(px(SWATCH_RING))
                    .border_color(if selected {
                        white()
                    } else {
                        white().opacity(0.4)
                    })
                    .bg(banner_fill(color))
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(color_label(color)).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(draft) = this.announcement.as_mut() {
                            draft.color = color;
                            draft.image = None;
                            this.schedule_draft_save(cx);
                            cx.notify();
                        }
                    }))
            }))
            .child({
                let selected = draft.image.is_some();
                div()
                    .id("composer-banner-image")
                    .button_named(tr(BANNER_IMAGE_TOOLTIP))
                    .aria_toggled(selected.into())
                    .size(px(SWATCH_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border(px(SWATCH_RING))
                    .border_color(if selected {
                        white()
                    } else {
                        white().opacity(0.4)
                    })
                    .bg(black().opacity(0.35))
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new(tr(BANNER_IMAGE_TOOLTIP)).build(window, cx))
                    .child(symbol("image", SWATCH_SIZE - 6., white()))
                    .on_click(cx.listener(|this, _, window, cx| this.pick_banner_image(window, cx)))
            });
        Some(
            div()
                .debug_selector(|| POST_ANNOUNCEMENT_TAG.into())
                .w_full()
                .px(px(CARD_INSET))
                .pt(px(CARD_INSET))
                .child(
                    banner_frame(&draft.background(), directory)
                        .h(px(COMPOSER_BANNER_HEIGHT))
                        .child(
                            headline_style(div().w_full()).child(
                                Input::new(&draft.headline)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_center()
                                    .placeholder_color(white().opacity(0.8))
                                    .h(px(HEADLINE_SIZE * HEADLINE_LINE))
                                    .line_height(px(HEADLINE_SIZE * HEADLINE_LINE))
                                    .with_size(Size::Size(px(HEADLINE_SIZE / INPUT_TEXT_SCALE))),
                            ),
                        )
                        .child(swatches),
                ),
        )
    }

    pub(super) fn render_post_header(&self, cx: &mut Context<Self>) -> Option<Div> {
        let subject = self.post_subject.clone().filter(|_| self.post_layout())?;
        let directory = &self.app.read(cx).directory;
        let author = directory.me.as_ref().map(|me| {
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(person_avatar(
                    directory,
                    Some(&me.user_id),
                    &me.display_name,
                    AUTHOR_AVATAR,
                ))
                .child(
                    div()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                        .child(me.display_name.clone()),
                )
        });
        let close = div()
            .id("composer-post-close")
            .button_named(tr("common.close"))
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .tooltip(|window, cx| Tooltip::new(tr("common.close")).build(window, cx))
            .child(symbol("close", 18., theme::text_muted()))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::ClosePost)));
        let announcement = self.render_announcement(cx);
        let has_banner = announcement.is_some();
        Some(
            v_flex()
                .w_full()
                .child(
                    h_flex()
                        .debug_selector(|| POST_CARD_HEADER_TAG.into())
                        .w_full()
                        .pl(px(TEXT_INSET))
                        .pr(px(CARD_INSET))
                        .pt(px(CARD_INSET))
                        .items_center()
                        .children(author)
                        .child(div().flex_1())
                        .child(close),
                )
                .children(announcement)
                .child(
                    div()
                        .debug_selector(|| POST_CARD_SUBJECT_TAG.into())
                        .w_full()
                        .when(has_banner, |subject| subject.mt(px(SUBHEADING_GAP)))
                        .px(px(SUBJECT_INSET))
                        .py(px(6.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(
                            Input::new(&subject)
                                .appearance(false)
                                .bordered(false)
                                .h(px(SUBJECT_SIZE * SUBJECT_LINE))
                                .line_height(px(SUBJECT_SIZE * SUBJECT_LINE))
                                .with_size(Size::Size(px(SUBJECT_SIZE / INPUT_TEXT_SCALE))),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| POST_CARD_DIVIDER_TAG.into())
                        .w_full()
                        .h(px(1.))
                        .bg(theme::border()),
                ),
        )
    }

    pub(super) fn render_post_footer(
        &self,
        actions: impl IntoElement,
        can_send: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .debug_selector(|| POST_CARD_FOOTER_TAG.into())
            .w_full()
            .px(px(CARD_INSET))
            .pb(px(CARD_INSET))
            .items_center()
            .child(actions)
            .child(div().flex_1())
            .child(
                div()
                    .id("composer-post-send")
                    .button_named(tr(POST_LABEL))
                    .aria_disabled(!can_send)
                    .debug_selector(|| POST_CARD_SEND_TAG.into())
                    .h(px(COMPOSER_BUTTON_SIZE))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(theme::accent())
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::on_accent())
                    .child(tr(POST_LABEL))
                    .when(!can_send, |button| button.opacity(0.4))
                    .when(can_send, |button| {
                        button.cursor_pointer().on_click(
                            cx.listener(|this, _, window, cx| this.submit_current(window, cx)),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::show_audience_hint;

    #[test]
    fn audience_hint_threshold_applies_to_mentions_from_twenty() {
        assert!(show_audience_hint(true, false, 1));
        assert!(show_audience_hint(true, false, 19));
        assert!(!show_audience_hint(false, false, 24));
        assert!(!show_audience_hint(false, true, 19));
        assert!(show_audience_hint(false, true, 20));
        assert!(show_audience_hint(false, true, 24));
    }
}

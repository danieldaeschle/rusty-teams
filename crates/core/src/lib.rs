mod actions;
mod activity_sync;
mod adaptive_card;
mod ams_video;
mod announcement;
mod announcement_post;
mod app_bar_sync;
mod app_commands;
mod avatars;
mod bot_notes;
mod bot_partners;
mod call_event;
mod card_actions;
mod card_arrangement;
mod card_chart;
mod card_date;
mod card_expressions;
mod card_inputs;
mod card_layout;
mod card_people;
mod card_table;
mod card_widgets;
mod card_width;
mod channel_invitations;
mod channel_mentions;
mod channel_sync;
mod channel_visibility;
mod chat_paging;
mod chat_send;
mod chat_settings_sync;
mod cloud_files;
mod code_detect;
mod code_languages;
mod compose_drafts;
mod confirmed_reads;
mod copilot;
mod copy_restriction;
mod cross_post;
mod custom_emoji_catalog;
mod default_reactions;
mod download;
mod draft;
mod edited_media;
mod email_details;
mod emoticon_tags;
mod emotion_sync;
mod engine;
mod error;
mod events;
mod external_image;
mod folders;
mod forward_sync;
mod forwarded;
mod gifs;
mod hidden_chats;
mod image_size;
mod images;
mod italic;
mod join_requests;
mod jumbo;
mod legacy_card;
mod library;
mod library_selected_archive;
mod line_fill;
mod link_sync;
mod links;
mod live_share;
mod loop_component;
mod mapping;
mod markdown;
mod markdown_preview;
mod meeting_apps;
mod meeting_join;
mod member_changes;
mod mentions;
mod message_actions;
mod message_link;
mod message_window;
pub mod native;
mod next_available;
mod notes_chat;
mod people;
mod personal_mentions;
mod policy_mark;
mod presence;
mod preview;
mod profile;
mod rc_sync;
mod receipts;
mod recording_rights;
mod remote;
mod reply_limit;
pub mod roster_event;
mod scheduled;
mod search;
mod send_suggestion;
mod server_search;
mod shared_sync;
mod sidebar_sync;
mod skin_tone;
mod spans;
mod stored;
mod suggested_replies;
mod table;
mod team_admin;
mod team_tags;
mod teams_about;
mod teams_quote;
mod thread_read;
mod time_zone;
mod translate_sync;
mod translation;
mod user_writes;
mod video_clips;
mod voice_notes;
mod workflows;
mod youtube;

pub use actions::{OpenedPost, RecoveredChat, SentMessage};
pub use activity_sync::stored_activity_feed;
pub use adaptive_card::is_remote_image_url;
pub use adaptive_card::{
    ActionSplit, AdaptiveCard, CARD_THEME, CardAction, CardActionIcon, CardActionKind, CardColumn,
    CardElement, CardFact, CardIcon, CardImage, CardItem, CardMedia, CardRefresh, CardSpacing,
    CardText, ColumnWidth, ContainerStyle, ExecuteAction, ExecuteTrigger, IconSize, ImageSize,
    InvokePayload, SubmitAction, TextColor, TextSize, ToggleTarget, VerticalAlignment,
    card_content_text, split_overflow, task_value,
};
pub use ams_video::video_thumbnail_url;
pub use announcement::{
    ANNOUNCEMENT_APP_ID, ANNOUNCEMENT_BANNER_TYPE, AnnouncementBanner, BannerBackground,
    TeamsBannerImage, teams_theme,
};
pub use app_bar_sync::{BarApp, META_RAIL_ORDER, merge_rail_order};
pub use app_commands::{CommandOrigin, CommandStep, apps_with_commands};
pub use avatars::{
    Avatar, GROUP_PICTURE_BACKDROP, GroupPicture, MAX_GROUP_PICTURE_BYTES, avatar_cutoff,
    chat_picture_key, prepare_group_picture, prepare_preset_picture, team_avatar_key,
};
pub use bot_notes::{
    BOT_NOTES_TYPE, BotNotes, BotReaction, BotSensitivity, CITATION_LINK_PREFIX, Citation,
    FeedbackForm, SuggestedReply, citation_of_link,
};
pub use call_event::{
    CallEvent, CallPhase, CallType, Recording, call_event, format_duration, parse_duration_seconds,
    sharepoint_thumbnail_url,
};
pub use card_actions::{CardActionOutcome, DialogIdentity, TaskDialog, TaskDialogKind};
pub use card_arrangement::{
    ArrangementKind, CardArrangement, FlowArrangement, GridArea, GridArrangement,
};
pub use card_chart::{
    AxisScale, BarDisplayMode, CardChart, ChartColor, ChartGauge, ChartKind, ChartPoint,
    ChartSeries, GaugeSegment, GaugeValueFormat, format_chart_value, label_stride, nice_scale,
    series_categories, series_maximum, series_value, slice_angles, unit_fraction,
};
pub use card_date::{format_card_dates, format_card_dates_in};
pub use card_expressions::{CardPropertyChange, CommandContext, RunCommandsAction};
pub use card_inputs::{
    CardInput, CardInputKind, ChoiceInput, ChoiceQuery, ChoiceStyle, DATE_PLACEHOLDER,
    InlineAction, InputChoice, InputError, MomentInput, NumberInput, RatingColor, RatingDisplay,
    RatingInput, RatingSize, RatingStyle, SEARCH_INVOKE_NAME, TIME_PLACEHOLDER, TextInput,
    TextStyle, ToggleInput, collect_input_values, format_date, format_time, merge_input_data,
    parse_search_results, search_request_value,
};
pub use card_layout::{ContainerLayout, HorizontalAlignment};
pub use card_people::{CardPeople, CardPerson};
pub use card_table::{CardTable, TableCell, TableColumn, TableRow};
pub use card_widgets::{
    BadgeAppearance, BadgeShape, BadgeSize, BadgeStyle, CardBadge, CardCarousel, CardCarouselPage,
    CardCodeBlock, CardCompoundButton, CardProgressBar, CardProgressRing, IconPosition,
    LabelPosition, RingSize,
};
pub use card_width::{TargetWidth, WidthClass};
pub use channel_invitations::ReceivedInvitation;
pub use chat_send::{image_file_name, with_ams_images};
pub use chat_settings_sync::{store_chat_settings, stored_chat_settings};
pub use chatsvc::cards::TabApp;
pub use chatsvc::live_share::{LiveSharePlace, LiveShareRequest};
pub use meeting_apps::{AppsInMeeting, MeetingApp, OfferedApp};

pub use chatsvc::DeletedChannel;
pub use chatsvc::ams::ClipUpload;
pub use chatsvc::cards::apps_in_answer;
pub use chatsvc::compose_copilot::{Adjustment as ComposeAdjustment, ComposeAction};
pub use chatsvc::cross_posts::MAX_CHANNELS as MAX_CROSS_POST_CHANNELS;
pub use chatsvc::message_extensions::{
    AppCommand, CommandKind, CommandParameter, CommandPlace, ExtensionAnswer, ExtensionCard,
    PAGE_SIZE, parse_answer as dialog_answer,
};
pub use chatsvc::pins::{
    TagChange, TagMember, TagOutcome, TagPolicy, TeamTag, TeamTagSettings, TeamTags,
};
pub use chatsvc::substrate_search;
pub use chatsvc::{
    ActivityAlert, ChatAccountSettings, ChatNotificationMode, ChatSettingChange,
    ChatSettingsDocument, DesktopNotifications, EnterKeyBehavior, MeetingChatNotifications,
    MessageDensity, MissedActivityEmails, NotificationAccountSettings, NotificationPreset,
    UpArrowBehavior,
};
pub use chatsvc::{ActivityHorizons, ActivityItem, ActivitySnapshot};
pub use chatsvc::{ActivityRange, InvitationState, TeamActivity, TeamKind, TeamsActivity};
pub use chatsvc::{
    AppTab, CallDirection, CallLogEntry, CallOutcome, ChatApp, ComposeDraft, DraftList,
    ForcedAvailability, ForcedKind, ForwardResult, Gif, MessageReminder, PinnedMessage,
    PostFollowState, PresenceStatus, ReminderChange, SavedMessage, ScheduledDraft, StatusMention,
    StatusNote, WindowDirection, WorkLocation, WorkLocationKind, WorkLocationSource, note_parts,
};
pub use chatsvc::{
    ChannelArchiving, ChannelEmail, ChannelEmailAnswer, ChannelEmailProblem, ChannelEmailSenders,
    ChannelManageSettings, ChannelModerationChoice, ChannelModerationSettings,
    ChannelPostPermission, ChannelPrivacy, ChannelSettingsSnapshot, ChannelShare, ChatSection,
    ChatSectionSettings, CreateTeamOutcome, JoinRefusal, JoinableTeam, JoinedByCode,
    LeaveTeamOutcome, MessagingPolicy, ModeratorUpdate, RecordingPolicy, SafeLinksPolicy,
    ShareProblem, ShareRefusal, StorylinePolicy, TeamChange, TeamCreation, TeamMemberChange,
    TeamMemberOutcome, TeamPrivacy, link_needs_check,
};
pub use chatsvc::{
    DialogLength, MANAGE_WORKFLOWS_URL, WORKFLOWS_APPS, WorkflowPlace, WorkflowTemplate,
    WorkflowTemplates, workflow_web_link,
};
pub use chatsvc::{
    GeneralChannelPosting, GiphyRating, JoinCodeRequest, TeamAbout, TeamPermission, TeamRole,
    TeamSettingChange, TeamSettings,
};
pub use chatsvc::{
    Language, LanguageSettings, MessageLanguage, Translation, TranslationBehavior,
    TranslationStatus, TranslationTrigger, authoring_patch, behavior_patch, language_code,
    parse_language_settings, target_patch,
};
pub use chatsvc::{NameAnswers, NameDetails, NameRules, PRONOUNS_LENGTH};
pub use chatsvc::{
    NewTab, TabTarget, entity_tab_link, entity_tab_link_with_sub_entity, file_site_url,
    file_tab_viewer,
};
pub use code_detect::detect_code_language;
pub use code_languages::{CODE_LANGUAGES, CodeLanguage, PLAIN_LANGUAGE, code_language};
pub use compose_drafts::{
    ComposeContent, compose_content, compose_content_with_files, compose_draft_record,
    scheduled_draft_record,
};
pub use copy_restriction::{copy_blocked, copy_blocked_conversations};
pub use cross_post::{CROSS_POST_TYPE, CrossPostChange, CrossPostMark};
pub use custom_emoji_catalog::{saved_custom_emoji, store_custom_emoji};
pub use default_reactions::{
    DEFAULT_REACTION_SLOTS, TEAMS_DEFAULT_REACTIONS, default_reactions,
    store_account_default_reactions,
};
pub use download::LibraryFile;
pub use draft::is_explicit_plain_fence;
pub use draft::{
    CODE_HEADER_MARK, CUSTOM_EMOJI_MARK, Draft, DraftLine, Edit, FONT_COLORS, FormatState,
    HIGHLIGHT_COLORS, INDENT_PIXELS, LineKind, MAX_DEPTH, MAX_INDENT, Mark, MarkKind, OBJECT_MARK,
    PastedHtml, RULE_MARK, SizeStep, TypingStyle, changed_span, has_markdown, link_url, map_offset,
    reverse_edits,
};
pub use email_details::{EMAIL_DETAILS_TYPE, EmailDetails};
pub use emoticon_tags::{EmoticonTag, emoticon_tags};
pub use engine::{Delta, Me, SidebarSummary, SyncConfig, SyncEngine, cached_user_id};
pub use error::{Error, Result};
pub use events::CoreEvent;
pub use external_image::external_image_url;
pub use folders::{
    BoxFuture, ChatFolder, ChatsvcFolderSource, FolderChange, FolderKind, FolderSort, FolderSource,
    TeamLayoutAnswer, store_section_settings, stored_section_settings,
};
pub use forwarded::{
    FORWARD_LOADING_TEXT, FORWARD_UNAVAILABLE_TEXT, FORWARDED_CONTENT_TYPE, ForwardHeader,
    ForwardInfo, ForwardState, forwarded_texts, forwards, is_forwarded,
};
pub use graph::{
    CloudFile, DriveEntry, DriveFolder, DriveItemVersion, FileReference, FolderDownloadError,
    FolderDownloadOperation, FolderPublicationGuard, HostedImage, KeptAttachment,
    LibraryFolderManifest, LibraryManifestError, LibraryManifestItem, LibraryManifestKind,
    LinkAccess, MailboxWorkingHours, MentionTarget, MessageExtras, OutgoingCard, PersonCalendar,
    QuickSite, Recipient, ShareLinkScope, ShareLinkType, ShareRole, SharedFile, UploadedFile,
};
pub use images::{IMAGE_CACHE_MAX_BYTES, StoredImage, data_url_image, is_account_image_url};
pub use join_requests::JoinCandidate;
pub use jumbo::{JumboEmoji, MAX_JUMBO_EMOJI, jumbo_emoji};
pub use library::FolderDownloadApiError;
pub use library_selected_archive::{
    LibrarySelectedArchiveContext, PreparedSelectedLibraryArchive, SelectedArchiveGuard,
};
pub use links::{
    LinkPreview, first_draft_link, is_cloud_file_link, is_public_link, link_preview,
    link_preview_with_attachments, public_links, sharepoint_links,
};
pub use loop_component::loop_component_spans;
pub use mapping::{chat_record, message_record};
pub use markdown::{card_markdown_to_html, escape_html, markdown_to_html, plain_text_to_html};
pub use markdown_preview::{PreviewPart, markdown_preview, preview_image_url};
pub use meeting_join::{
    ChatMeeting, MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    meeting_link_in_html, meetup_join_url, opened_meeting_link, parse_meeting_link,
};
pub use mentions::{MentionInput, apply_mentions, plain_mention_spans};
pub use message_actions::forward_comment_html;
pub use message_link::{
    ChannelAddress, ChannelLinkInput, MessageLinkTarget, PlaceLink, channel_link,
    channel_message_link, channel_tab_link, chat_link, chat_message_link, outlook_compose_link,
    parse_message_link, parse_place_link, team_link,
};
pub use message_window::{JumpPlan, WINDOW_PAGE_SIZE, WindowPage, jump_plan, without_islands};
pub use next_available::next_available;
pub use notes_chat::{is_notes_chat, notes_chat_title};
pub use people::{MentionCandidate, PersonCandidate, PersonSource};
pub use personal_mentions::{personal_mentions, stored_mention_candidates};
pub use policy_mark::{
    POLICY_MARK_TYPE, PolicyMark, PolicyRule, hides_content, without_blocked_content,
};
pub use presence::{Activity, Availability, Presence};
pub use preview::{
    AUDIO_PREVIEW, BOT_ADDED_PREVIEW, CARD_PREVIEW, FILE_PREVIEW, FORWARD_PREVIEW, GIF_PREVIEW,
    IMAGE_PREVIEW, LOOP_PREVIEW, MEETING_ENDED_PREVIEW, MEETING_STARTED_PREVIEW, PreviewEmoji,
    RECORDING_READY_PREVIEW, RECORDING_STARTED_PREVIEW, RECORDING_STOPPED_PREVIEW,
    TRANSCRIPT_PREVIEW, TextPreview, USER_ADDED_PREVIEW, USER_JOINED_PREVIEW, VIDEO_PREVIEW,
    is_event_preview, message_preview, preview_text, preview_with_emoji, search_message_preview,
};
pub use profile::{OrgPerson, PersonProfile};
pub use receipts::{ReceiptReader, ReceiptState};
pub use remote::{ChatsPage, DeltaPage, Remote, RemotePage};
pub use reply_limit::{REPLY_LIMIT_TYPE, replies_are_limited};
pub use scheduled::{NOTES_CHAT_ID, ScheduledExtras, keep_scheduled_extras, scheduled_pictures};
pub use send_suggestion::{SendSuggestion, SendSuggestionAnswer};
pub use server_search::needs_email_lookup;
pub use session::{
    AccessLink, AccessLinkScope, AccessLinkType, AccessOrigin, AccessOverviewError,
    AccessPermission, AccessPrincipal, AccessPrincipalKind, AccessRole, GraphContentError,
    LibraryAccessOverview, PermissionChange, PermissionMutationProof, PermissionMutationRefusal,
    PermissionMutationResult, SessionEpochGuard,
};
pub use skin_tone::{skin_tone, store_account_skin_tone};
pub use spans::{
    Align, CODE_BLOCK_ITEMTYPE, CalendarBodyPart, FontSize, Span, calendar_body_parts,
    html_to_spans,
};
pub use store::{ConversationHit, HIGHLIGHT_END, HIGHLIGHT_START, SearchHit};
pub use stored::{
    AttachmentInfo, EditPreserved, FileCard, FileKind, GroupMentionKind, ImageKind, ImageRef,
    MentionInfo, PROFILE_LINK_PREFIX, QuoteInfo, ReactionInfo, ReactionSummary, adaptive_cards,
    adaptive_cards_from_attachments, add_files, attachments, can_delete, can_edit, card_texts,
    copy_text, edit_preserved, editable_mention_inputs, files, files_from_attachments, images,
    linked_message_spans, linked_message_spans_with, mentions, mentions_whole_chat, message_html,
    message_quote, message_spans, preview_language, quote_html, quotes, reaction_summaries,
    reactions, readable_text, remove_files, rename_quoted_senders, set_quote_time_formatter,
    translated_spans,
};
pub use suggested_replies::{SuggestedReplies, Suggestion};
pub use table::{
    Cell, CellPlace, MergedCell, PICKER_COLUMNS, PICKER_ROWS, TABLE_MARK, Table, TableEdit,
};
pub use team_admin::{
    ChannelModerator, MAX_CHANNEL_DESCRIPTION_LENGTH, MAX_CHANNEL_NAME_LENGTH, MAX_TEAM_NAME_LENGTH,
};
pub use teams_about::{TeamsAbout, save_teams_about, teams_about};
pub use teams_quote::chatsvc_kept_html;
pub use time_zone::{local_time, utc_from_zone};
pub use translation::{
    FALLBACK_TARGET, LanguageStamp, confident_language, default_target, language_name, min_chars,
    offered_language,
};
pub use video_clips::{UploadedClip, clip_html};
pub use voice_notes::{
    VOICE_FILE_NAME, VoiceNote, VoicePost, card_id as voice_card_id, voice_notes,
};

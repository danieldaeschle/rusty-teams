pub mod activity_feed;
pub mod activity_mentions;
pub mod ams;
pub mod app_bar;
pub mod app_usage;
mod authz;
pub mod bot_profiles;
pub mod busy_on_busy;
pub mod caldav;
pub mod calendar;
pub mod calllog;
pub mod cards;
pub mod channel_notifications;
pub mod channel_visibility;
pub mod chat_listing;
pub mod chat_notifications;
pub mod chat_requests;
pub mod chat_settings;
pub mod compose_copilot;
pub mod contact_book;
pub mod conversations;
pub mod copilot;
mod copy_restriction;
pub mod cross_posts;
pub mod custom_emojis;
pub mod drafts;
pub mod emotions;
pub mod endpoints;
mod error;
pub mod followed_people;
pub mod forward;
pub mod gifs;
pub mod google_calendar;
pub mod graph_events;
pub mod ical;
pub mod immersive_reader;
pub mod join_requests;
mod json_id;
pub use authz::forget_skype_tokens;
pub use channel_invitations::{ChannelInvitation, InvitationState};
pub use join_requests::{JoinRefusal, JoinRequest};
pub use json_id::id_text;
pub use team_activity::{ActivityRange, TeamActivity, TeamKind, TeamsActivity};
pub mod channel_email;
pub mod channel_invitations;
pub mod channel_sharing;
pub mod deleted_channels;
pub mod language_settings;
pub mod links;
pub mod live_share;
mod mask;
pub mod members;
pub mod message_extensions;
pub mod message_reminders;
pub mod message_report;
pub mod messages;
pub mod messaging_policy;
pub mod name_details;
pub mod outlook_cloud_settings;
pub mod outlook_people_calendars;
pub mod personal;
pub mod pins;
pub mod policy_case;
pub mod post_follow;
pub mod presence;
pub mod priority_contacts;
pub mod rc_list;
pub mod reactions;
pub mod read_horizon;
pub mod realtime;
pub mod recap;
pub mod receipts;
pub mod recording_policy;
pub mod safe_links;
pub mod saved;
pub mod sensitivity_labels;
pub mod settings;
pub mod sound_settings;
pub mod sounds;
pub mod substrate_search;
pub mod team_activity;
pub mod team_admin;
pub mod team_settings;
pub mod teams_cdn;
pub mod tenants;
pub mod thread_activity;
pub mod thread_read;
pub mod transcript_settings;
pub mod transcripts;
pub mod translate;
pub mod user_profiles;
pub mod window;
mod workflow_ids;
pub mod workflows;
pub mod workplace;

const CLIENT_VERSION: &str = "1415/26091712213";

pub use activity_feed::{
    ACTIVITY_FEED_ID, ActivityFeed, ActivityHorizons, ActivityItem, ActivitySnapshot,
    PendingActivityMarks,
};
pub use activity_mentions::{MentionActivity, MentionKind, mentions_of};
pub use app_bar::{AppBarClient, PersonalApp, PinnedApp};
pub use bot_profiles::{BotProfile, BotProfiles, parse_bot_profiles};
pub use caldav::{
    CalDavClient, CalDavEvent, ListedCalendar, discover as discover_caldav, href_from_object_id,
    new_event_uid, object_id_for, occurrence_from_object_id, partstat_for_reply,
    series_from_object_id,
};
pub use calendar::{
    Attendee, AttendeeResponseCounts, BusyTime, Calendar, CalendarEvent, CalendarSource,
    CreatedEvent, DialIn, EventAttendee, EventChange, EventOptions, EventReminder, HomeCalendar,
    MonthDay, NewEvent, OtherCalendar, PersonSchedule, ProposedTime, Reminder, Repeat, Reply,
    ResponseType, ScheduleItem, ShowAs, all_day_date, apply_event_details, apply_event_schedule,
    event_update_body, format_meeting_id, graph_zone, join_info_text, join_info_text_with_details,
    meet_now_join_url, merge_calendar_events, missing_permission, new_event_body,
    new_event_body_with_join, normalize_join_url, parse_calendar_events, parse_created_event,
    parse_graph_events, reusable_event_text, same_meeting, series_move_body, split_event_body,
    strip_html, truncate_preview, week_of_month,
};
pub use calllog::{CallDirection, CallLogEntry, CallOutcome};
pub use cards::{
    AppTab, CardActions, ChatApp, DialogLength, InvokeRequest, InvokeResponse, TaskContent,
    TaskContinue, TaskResponse, bot_guid, bot_mri,
};
pub use channel_email::{
    ChannelEmail, ChannelEmailAnswer, ChannelEmailProblem, ChannelEmailSenders,
};
pub use channel_notifications::{ChannelNotificationLevel, ChannelNotifications, ChannelSettings};
pub use channel_sharing::{ChannelShare, ShareProblem, ShareRefusal, SharedChannel};
pub use channel_visibility::{ChannelKind, ChannelMembership, ChannelTarget, ChannelVisibility};
pub use chat_listing::{ChatListing, ConversationPage, MessagePage, aggregator_chat};
pub use chat_notifications::{ChatNotificationMode, ChatNotificationWrite, DesktopNotifications};
pub use chat_requests::{ChatRequests, is_chat_request};
pub use chat_settings::{
    ActivityAlert, ChatAccountSettings, ChatSettingChange, ChatSettingsClient,
    ChatSettingsDocument, EnterKeyBehavior, MeetingChatNotifications, MessageDensity,
    MissedActivityEmails, NotificationAccountSettings, NotificationPreset, SignLanguageSettings,
    UpArrowBehavior,
};
pub use conversations::{
    ConversationState, Conversations, send_suggestion_quiet_until, suggested_replies_of,
};
pub use copy_restriction::copy_blocked;
pub use deleted_channels::DeletedChannel;
pub use drafts::{
    ComposeDraft, DraftList, ScheduledDraft, ScheduledDrafts, conversation_of, pending_drafts,
    thread_root_of,
};
pub use emotions::{EmotionReaction, MessageEmotions, parse_message_emotions, user_id_from_mri};
pub use error::{Error, Result};
pub use forward::{ForwardResult, MAX_FORWARD_MESSAGES};
pub use gifs::{Gif, Gifs};
pub use google_calendar::{
    AuthPending, GoogleCalendar, GoogleEventDraft, GoogleOAuth, TokenBundle, allocate_redirect_uri,
    client_from_stored, client_id_from_env, exchange_code, google_event_body, google_rsvp_query,
    google_rsvp_status, parse_calendar_list, parse_google_events, refresh_access_token,
    wait_for_code,
};
pub use ical::{
    AnswerFor, CalDavEventDraft, ExpansionBudget, build_vevent, exclude_occurrence_from_ics,
    expand_events, parse_calendar, teams_join_url,
};
pub use language_settings::{
    LanguageSettings, LanguageSettingsClient, TranslationBehavior, authoring_patch, behavior_patch,
    parse_language_settings, target_patch,
};
pub use links::{
    LinkImage, LinkInfo, MessageLinks, ams_full_size_url, card_image_proxy_url,
    hosted_content_image_url, image_proxy_url, is_ams_image_url, is_ams_object_url,
    is_inline_image_preview, is_link_image_url, org_emoji_arrival_url,
};
pub use mask::mask_conversation_id;
pub use members::{
    HistoryShare, INVALID_TOPIC_CHARACTER, MAX_HISTORY_DAYS, MAX_TOPIC_LENGTH, ModeratorUpdate,
    ThreadMembers, TopicProblem, channel_moderator_request, topic_problem,
};
pub use message_reminders::{MessageReminder, ReminderChange};
pub use messages::{
    ConversationRef, EditChanges, EditedMessage, Messages, client_message_id, links_in,
    new_client_message_id,
};
pub use messaging_policy::{MessagingPolicy, StorylinePolicy};
pub use name_details::{NameAnswers, NameDetails, NameRules, PRONOUNS_LENGTH};
pub use pins::{
    ChannelAccess, ChannelFeed, ChannelLayout, ChannelLock, ChannelManageSettings,
    ChannelModerationChoice, ChannelModerationSettings, ChannelPostPermission,
    ChannelSettingsSnapshot, ChannelTab, ChatPinbar, FeedFollow, Folder, FolderKind, Folders,
    ListedChannel, ListedTeam, NewTab, PinnedChannels, PinnedChats, PinnedMessage, Pins, TabTarget,
    TeamAbout, TeamLayout, TeamRights, TeamRole, ThreadState, entity_tab_link,
    entity_tab_link_with_sub_entity, file_site_url, file_tab_viewer,
};
pub use post_follow::PostFollowState;
pub use presence::{
    ActivityReporting, EndpointPresence, ForcedAvailability, ForcedKind, PresenceLookup,
    PresenceService, PresenceStatus, StatusMention, StatusNote, UserPresence, WorkLocation,
    WorkLocationKind, WorkLocationSource, error_status, is_endpoint_missing, note_parts,
};
pub use priority_contacts::list_priority_contacts;
pub use rc_list::RcList;
pub use reactions::{
    CustomEmoji, custom_emoji, emotion_glyph, emotion_key, emotion_keys, insert_skin_tone,
    is_diverse_emoji, reaction_glyph_for_key, reaction_key, reaction_keys, reaction_keys_to_send,
};
pub use read_horizon::ReadHorizon;
pub use realtime::{
    CallbackReplier, Confirmed, EventKind, InstanceNames, Liveness, MessageEvent, PresenceUpdate,
    Realtime, RealtimeConfig, RealtimeEvent, StatusEvent, StatusKind, SuggestedRepliesEvent,
    TrouterCallback, TrouterEndpoint, TypingEvent,
};
pub use recap::{
    Attendance, AttendanceRecord, AttendanceReport, AttendanceVisit, Occurrence, Recap,
    RecordingDetails, TranscriptFormat, days_until_expiry,
};
pub use receipts::{MemberHorizon, Receipts};
pub use recording_policy::{RecordingPolicy, parse_recording_policy};
pub use safe_links::{SafeLinksClient, SafeLinksPolicy, needs_check as link_needs_check};
pub use saved::SavedMessage;
pub use settings::{
    AppConsumptionHorizon, ChatSection, ChatSectionSettings, UserSettings,
    parse_app_consumption_horizon,
};
pub use substrate_search::{
    QueryRequest, QueryResults, QueryScope, SearchIdentity, SearchSession, SubstrateSearch,
    Suggestions,
};
pub use team_admin::{
    ChannelArchiving, ChannelEdit, ChannelPrivacy, CreateTeamOutcome, ExistingChannel,
    JoinableTeam, JoinedByCode, LeaveTeamOutcome, LinkedFolder, Mailbox, NewChannel, NewTeam,
    TeamAdmin, TeamChange, TeamCreation, TeamMemberChange, TeamMemberOutcome, TeamPrivacy,
};
pub use team_settings::{
    GeneralChannelPosting, GiphyRating, JoinCodeRequest, TeamPermission, TeamSettingChange,
    TeamSettings,
};
pub use tenants::{Tenant, home_is_ambiguous, list_tenants, settle_home};
pub use thread_activity::{ThreadActivity, ThreadActivityKind};
pub use thread_read::ThreadReadMark;
pub use transcript_settings::{
    TranscriptMeetingSettings, TranscriptSettingsClient, parse_transcript_meeting_settings,
};
pub use transcripts::{MeetingTranscript, Recording, TranscriptError, TranscriptTurn, Transcripts};
pub use translate::{
    Language, MAX_TRANSLATE_BATCH, MessageLanguage, TranslateRequest, Translation,
    TranslationStatus, TranslationTrigger, Translator, language_code,
};
pub use user_profiles::{UserProfile, UserProfiles};
pub use window::{MessageWindow, WindowDirection};
pub use workflows::{
    MANAGE_WORKFLOWS_URL, WORKFLOWS_APPS, WorkflowPlace, WorkflowTemplate, WorkflowTemplates,
    Workflows, workflow_web_link,
};

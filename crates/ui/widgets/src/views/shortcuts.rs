use std::borrow::Cow;
use std::cell::{Cell, RefCell};

use gpui_kit::component::input::Enter;
use gpui_kit::*;

use crate::i18n::tr;

use crate::keyboard_layout::{self, LayoutBinding};

use super::custom_keys::custom_keys;

use super::actions::{
    AttachFile, COMPOSER_KEY_CONTEXT as COMPOSER_CONTEXT, EditLastMessage, EditLink,
    InsertTableLine, NewChat, OpenSearch, OpenSwitcher, PastePlainText, RemoveTableLine,
    ReplyToHovered, ScheduleSend, SetHeading1, SetHeading2, SetHeading3, SetParagraph, ToggleBold,
    ToggleBulletedList, ToggleCallMute, ToggleCode, ToggleCodeBlock, ToggleFormatBar,
    ToggleImportant, ToggleItalic, ToggleNumberedList, ToggleQuote, ToggleStrike, ToggleSubscript,
    ToggleSuperscript, ToggleUnderline,
};

const TEXT_FIELD_CONTEXT: &str = "Input";
const COMPOSER_TEXT_FIELD_CONTEXT: &str = "Composer > Input";
const OUTSIDE_COMPOSER_CONTEXT: &str = "!Composer";
const OUTSIDE_TEXT_FIELD_CONTEXT: &str = "!Input && !Composer";
const CALENDAR_CONTEXT: &str = "Calendar && !Input";
pub const MEETING_FORM_CONTEXT: &str = "MeetingForm";
pub const EVENT_DIALOG_CONTEXT: &str = "EventDialog";
/// Keys a text field keeps for itself on macOS: Alt+Left and Alt+Right move by word,
/// Cmd+[ and Cmd+] outdent and indent.
pub const MAC_TEXT_FIELD_KEYS: &[&str] = &[
    "alt-left",
    "alt-right",
    "cmd-[",
    "cmd-]",
    "ctrl-h",
    "ctrl-m",
];
const ALTERNATE_KEYS: &[(&str, &str)] = &[
    ("Previous chat or channel", "ctrl-shift-tab"),
    ("Next chat or channel", "ctrl-tab"),
    ("Zoom in on shared content", "alt-shift-+"),
    ("Insert column or row", "ctrl-alt-+"),
    ("Zoom in", "ctrl-+"),
    ("Zoom in", "ctrl-shift-="),
    ("Zoom in", "ctrl-shift-+"),
    ("Zoom out", "ctrl-_"),
    ("Zoom out", "ctrl-shift--"),
];

/// Linux folds Shift into the symbol (Alt+Shift+= arrives as Alt++), so these are bound there only.
const LINUX_SHIFTED_KEYS: &[(&str, &str)] = &[
    ("Zoom in on shared content", "alt-+"),
    ("Zoom out on shared content", "alt-_"),
    ("Reset zoom on shared content", "alt-)"),
    ("Open Day view", "alt-!"),
    ("Open Work week view", "alt-@"),
    ("Open Week view", "alt-#"),
    ("Open Month view", "alt-$"),
];

actions!(
    teams,
    [
        OpenActivity,
        OpenChatsTab,
        OpenChannelsTab,
        OpenSaved,
        OpenCalendar,
        OpenCallsTab,
        OpenAgents,
        OpenChatFilter,
        PopOutSelectedChat,
        PopOutNewChat,
        FindInChat,
        FilterUnreadChats,
        FilterNonMeetingChats,
        FilterMeetingChats,
        FilterMutedChats,
        FilterChannels,
        ClearChatFilters,
        MarkAllRead,
        CollapseAllSections,
        PreviousConversation,
        NextConversation,
        GoBack,
        OpenHistoryMenu,
        GoForward,
        JumpToLastReadOrNewest,
        ScrollMessagesPageUp,
        ScrollMessagesPageDown,
        ScrollMessagesToTop,
        ScrollMessagesToBottom,
        GoToComposeBox,
        ReplyToLastMessage,
        ReactToLastMessage,
        FocusMessages,
        FocusChatList,
        NextListSection,
        PreviousListSection,
        SaveMeeting,
        JoinEvent,
        PreviousUnreadConversation,
        NextUnreadConversation,
        SetPresenceAvailable,
        SetPresenceBusy,
        SetPresenceDoNotDisturb,
        SetPresenceBeRightBack,
        SetPresenceAway,
        AcceptAudioCall,
        ToggleBackgroundBlur,
        ToggleLiveCaptions,
        AcceptCall,
        DeclineCall,
        JoinMeetingFromToast,
        OpenChatFromReminder,
        HangUpCall,
        ToggleCallCamera,
        ToggleCallShare,
        GoToShareBar,
        ToggleCallHand,
        ToggleCallSpeaker,
        OpenLobbyList,
        StartAudioCall,
        StartVideoCall,
        ToggleCallFullscreen,
        PushToTalk,
        ZoomShareIn,
        ZoomShareOut,
        ZoomShareReset,
        PanShareUp,
        PanShareDown,
        PanShareLeft,
        PanShareRight,
        ShowShortcuts,
        ShowCommands,
        OpenHelp,
        ToggleDetails,
        OpenSettings,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        CalendarToToday,
        CalendarPreviousPeriod,
        CalendarNextPeriod,
        CalendarPreviousWeek,
        CalendarNextWeek,
        CalendarPreviousMonth,
        CalendarNextMonth,
        CalendarDayView,
        CalendarWorkWeekView,
        CalendarWeekView,
        CalendarMonthView,
        CalendarNewEvent
    ]
);

/// A tab beside the name of the open chat or channel, counted from 0.
#[derive(Action, Clone, PartialEq, Eq)]
#[action(namespace = teams, no_json)]
pub struct OpenHeaderTab(pub usize);

/// The app at a place of the app bar, counted from 0.
#[derive(Action, Clone, PartialEq, Eq)]
#[action(namespace = teams, no_json)]
pub struct OpenAppAt(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    General,
    Navigation,
    Calendar,
    Composer,
    Calls,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::General,
        Group::Navigation,
        Group::Calendar,
        Group::Composer,
        Group::Calls,
    ];

    pub fn title(self) -> String {
        match self {
            Group::General => tr("shortcuts.group.general"),
            Group::Navigation => tr("shortcuts.group.navigation"),
            Group::Calendar => tr("shortcuts.group.calendar"),
            Group::Composer => tr("shortcuts.group.composer"),
            Group::Calls => tr("shortcuts.group.calls"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    OutsideComposer,
    GlobalOverTextFields,
    OutsideTextFields,
    /// On a Mac, Option with a letter types a character, so text fields keep it there.
    OutsideMacTextFields,
    Calendar,
    Composer,
    MeetingForm,
    EventDialog,
}

pub struct Shortcut {
    pub group: Group,
    pub label: &'static str,
    pub keys: &'static str,
    pub mac_keys: Option<&'static str>,
    pub scope: Scope,
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! shortcut {
    ($group:ident, $scope:ident, $label:expr, $keys:expr, $mac_keys:expr, $action:expr) => {
        Shortcut {
            group: Group::$group,
            label: $label,
            keys: $keys,
            mac_keys: $mac_keys,
            scope: Scope::$scope,
            action: || Box::new($action),
        }
    };
}

#[rustfmt::skip]
pub const SHORTCUTS: &[Shortcut] = &[
    shortcut!(General, OutsideComposer, "Search and switch chats", "ctrl-k", Some("cmd-k"), OpenSwitcher),
    shortcut!(General, GlobalOverTextFields, "Go to search", "ctrl-e", Some("cmd-e"), OpenSearch),
    shortcut!(General, Global, "New chat", "ctrl-n", Some("cmd-n"), NewChat),
    shortcut!(General, OutsideTextFields, "Pop out selected chat", "ctrl-enter", Some("cmd-enter"), PopOutSelectedChat),
    shortcut!(General, GlobalOverTextFields, "Open conversation in new window", "ctrl-o", Some("cmd-o"), PopOutSelectedChat),
    shortcut!(General, GlobalOverTextFields, "Start a chat in a new window", "ctrl-shift-n", Some("cmd-shift-n"), PopOutNewChat),
    shortcut!(General, GlobalOverTextFields, "Show commands", "ctrl-/", Some("cmd-/"), ShowCommands),
    shortcut!(General, GlobalOverTextFields, "Keyboard shortcuts", "ctrl-.", Some("cmd-."), ShowShortcuts),
    shortcut!(General, GlobalOverTextFields, "Open Help", "f1", None, OpenHelp),
    shortcut!(General, GlobalOverTextFields, "Settings", "ctrl-,", Some("cmd-,"), OpenSettings),
    shortcut!(General, OutsideComposer, "Zoom in", "ctrl-=", Some("cmd-="), ZoomIn),
    shortcut!(General, GlobalOverTextFields, "Zoom out", "ctrl--", Some("cmd--"), ZoomOut),
    shortcut!(General, GlobalOverTextFields, "Reset zoom level", "ctrl-0", Some("cmd-0"), ZoomReset),
    shortcut!(General, Global, "Set presence status to Available", "alt-shift-q", None, SetPresenceAvailable),
    shortcut!(General, Global, "Set presence status to Busy", "alt-shift-y", None, SetPresenceBusy),
    shortcut!(General, Global, "Set presence status to Do Not Disturb", "alt-shift-u", None, SetPresenceDoNotDisturb),
    shortcut!(General, Global, "Set presence status to Be Right Back", "alt-shift-k", Some("alt-shift-i"), SetPresenceBeRightBack),
    shortcut!(General, Global, "Set presence status to Away", "alt-shift-w", None, SetPresenceAway),
    shortcut!(Navigation, GlobalOverTextFields, "Open Activity", "ctrl-1", Some("cmd-1"), OpenActivity),
    shortcut!(Navigation, GlobalOverTextFields, "Show Chats", "ctrl-2", Some("cmd-2"), OpenChatsTab),
    shortcut!(Navigation, GlobalOverTextFields, "Show Channels", "ctrl-3", Some("cmd-3"), OpenChannelsTab),
    shortcut!(Navigation, GlobalOverTextFields, "Open Calendar", "ctrl-4", Some("cmd-4"), OpenCalendar),
    shortcut!(Navigation, GlobalOverTextFields, "Open Saved", "ctrl-shift-4", Some("cmd-shift-4"), OpenSaved),
    shortcut!(Navigation, GlobalOverTextFields, "Show Calls", "ctrl-5", Some("cmd-5"), OpenCallsTab),
    shortcut!(Navigation, GlobalOverTextFields, "Open Agents", "ctrl-6", Some("cmd-6"), OpenAgents),
    shortcut!(Navigation, GlobalOverTextFields, "Go back", "alt-left", Some("cmd-["), GoBack),
    shortcut!(Navigation, GlobalOverTextFields, "Go forward", "alt-right", Some("cmd-]"), GoForward),
    shortcut!(Navigation, GlobalOverTextFields, "Open history menu", "ctrl-h", Some("cmd-y"), OpenHistoryMenu),
    shortcut!(Navigation, GlobalOverTextFields, "Previous chat or channel", "alt-up", None, PreviousConversation),
    shortcut!(Navigation, GlobalOverTextFields, "Next chat or channel", "alt-down", None, NextConversation),
    shortcut!(Navigation, GlobalOverTextFields, "Go to previous unread conversation", "ctrl-alt-up", None, PreviousUnreadConversation),
    shortcut!(Navigation, GlobalOverTextFields, "Go to next unread conversation", "ctrl-alt-down", None, NextUnreadConversation),
    shortcut!(Navigation, GlobalOverTextFields, "Go to a specific chat or channel", "ctrl-g", Some("cmd-g"), OpenSwitcher),
    shortcut!(Navigation, Global, "Go to compose box", "ctrl-r", Some("cmd-r"), GoToComposeBox),
    shortcut!(Navigation, GlobalOverTextFields, "Move focus to message pane", "ctrl-m", Some("cmd-p"), FocusMessages),
    shortcut!(Navigation, GlobalOverTextFields, "Move focus to chat list", "ctrl-l", Some("cmd-l"), FocusChatList),
    shortcut!(Navigation, GlobalOverTextFields, "Go to previous section", "alt-pageup", None, PreviousListSection),
    shortcut!(Navigation, GlobalOverTextFields, "Go to next section", "alt-pagedown", None, NextListSection),
    shortcut!(Navigation, OutsideMacTextFields, "Toggle details pane", "alt-p", None, ToggleDetails),
    shortcut!(Navigation, OutsideMacTextFields, "Open 1st tab on chat header", "alt-1", None, OpenHeaderTab(0)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 2nd tab on chat header", "alt-2", None, OpenHeaderTab(1)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 3rd tab on chat header", "alt-3", None, OpenHeaderTab(2)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 4th tab on chat header", "alt-4", None, OpenHeaderTab(3)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 5th tab on chat header", "alt-5", None, OpenHeaderTab(4)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 6th tab on chat header", "alt-6", None, OpenHeaderTab(5)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 7th tab on chat header", "alt-7", None, OpenHeaderTab(6)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 8th tab on chat header", "alt-8", None, OpenHeaderTab(7)),
    shortcut!(Navigation, OutsideMacTextFields, "Open 9th tab on chat header", "alt-9", None, OpenHeaderTab(8)),
    shortcut!(Navigation, GlobalOverTextFields, "Open filter", "ctrl-shift-f", Some("cmd-shift-f"), OpenChatFilter),
    shortcut!(Navigation, OutsideTextFields, "Scroll messages up one page", "pageup", None, ScrollMessagesPageUp),
    shortcut!(Navigation, OutsideTextFields, "Scroll messages down one page", "pagedown", None, ScrollMessagesPageDown),
    shortcut!(Navigation, OutsideTextFields, "Scroll messages to the top", "home", None, ScrollMessagesToTop),
    shortcut!(Navigation, OutsideTextFields, "Scroll messages to the bottom", "end", None, ScrollMessagesToBottom),
    shortcut!(Navigation, OutsideTextFields, "Filter chat list by unread chats only", "ctrl-alt-u", None, FilterUnreadChats),
    shortcut!(Navigation, OutsideTextFields, "Filter chat list by chats only", "ctrl-alt-c", None, FilterNonMeetingChats),
    shortcut!(Navigation, OutsideTextFields, "Filter chat list by meeting chats only", "ctrl-alt-b", None, FilterMeetingChats),
    shortcut!(Navigation, OutsideTextFields, "Filter chat list by muted chats only", "ctrl-alt-q", None, FilterMutedChats),
    shortcut!(Navigation, OutsideTextFields, "Show channels only", "ctrl-alt-a", None, FilterChannels),
    shortcut!(Navigation, OutsideTextFields, "Remove all filters in the chat list", "ctrl-alt-z", None, ClearChatFilters),
    shortcut!(Navigation, Global, MARK_ALL_READ_LABEL, "shift-escape", None, MarkAllRead),
    shortcut!(Navigation, OutsideMacTextFields, COLLAPSE_ALL_LABEL, "alt-q", None, CollapseAllSections),
    shortcut!(Calendar, Calendar, "Go to today", "alt-shift-y", None, CalendarToToday),
    shortcut!(Calendar, Calendar, "Go to previous time period", "ctrl-alt-left", None, CalendarPreviousPeriod),
    shortcut!(Calendar, Calendar, "Go to next time period", "ctrl-alt-right", None, CalendarNextPeriod),
    shortcut!(Calendar, Calendar, "Go to the previous week", "alt-up", None, CalendarPreviousWeek),
    shortcut!(Calendar, Calendar, "Go to the next week", "alt-down", None, CalendarNextWeek),
    shortcut!(Calendar, Calendar, "Go to the previous month", "alt-pageup", None, CalendarPreviousMonth),
    shortcut!(Calendar, Calendar, "Go to the next month", "alt-pagedown", None, CalendarNextMonth),
    shortcut!(Calendar, Calendar, "Open Day view", "alt-shift-1", None, CalendarDayView),
    shortcut!(Calendar, Calendar, "Open Work week view", "alt-shift-2", None, CalendarWorkWeekView),
    shortcut!(Calendar, Calendar, "Open Week view", "alt-shift-3", None, CalendarWeekView),
    shortcut!(Calendar, Calendar, "Open Month view", "alt-shift-4", None, CalendarMonthView),
    shortcut!(Calendar, Calendar, "Create a new event", "alt-n", None, CalendarNewEvent),
    shortcut!(Calendar, MeetingForm, "Save/send meeting request", "ctrl-s", Some("cmd-s"), SaveMeeting),
    shortcut!(Calendar, EventDialog, "Join an event", "ctrl-j", Some("cmd-j"), JoinEvent),
    shortcut!(Composer, GlobalOverTextFields, "Find in chat", "ctrl-f", Some("cmd-f"), FindInChat),
    shortcut!(Composer, Global, "Reply to the message under the pointer", "alt-r", Some("cmd-shift-r"), ReplyToHovered),
    shortcut!(Composer, Global, "Reply to the last message", "alt-shift-r", None, ReplyToLastMessage),
    shortcut!(Composer, GlobalOverTextFields, "React to the last message", "ctrl-alt-r", Some("cmd-alt-r"), ReactToLastMessage),
    shortcut!(Composer, Composer, "Edit last message", "ctrl-up", Some("cmd-up"), EditLastMessage),
    shortcut!(Composer, Global, "Jump to last read or newest message", "ctrl-j", Some("cmd-j"), JumpToLastReadOrNewest),
    shortcut!(Composer, Composer, "Bold", "ctrl-b", Some("cmd-b"), ToggleBold),
    shortcut!(Composer, Composer, "Italic", "ctrl-i", Some("cmd-i"), ToggleItalic),
    shortcut!(Composer, Composer, "Underline", "ctrl-u", Some("cmd-u"), ToggleUnderline),
    shortcut!(Composer, Composer, "Expand compose box", "ctrl-shift-x", Some("cmd-shift-x"), ToggleFormatBar),
    shortcut!(Composer, Composer, "Send (expanded compose box)", "ctrl-enter", Some("cmd-enter"), Enter { secondary: true, shift: false }),
    shortcut!(Composer, Composer, "Strikethrough", "ctrl-alt-x", None, ToggleStrike),
    shortcut!(Composer, Composer, "Superscript", "ctrl-shift-=", None, ToggleSuperscript),
    shortcut!(Composer, Composer, "Subscript", "ctrl-=", None, ToggleSubscript),
    shortcut!(Composer, Composer, "Code", "ctrl-shift-c", None, ToggleCode),
    shortcut!(Composer, Composer, "Insert link", "ctrl-k", Some("cmd-k"), EditLink),
    shortcut!(Composer, Composer, "Paste as plain text", "ctrl-shift-v", Some("cmd-shift-v"), PastePlainText),
    shortcut!(Composer, Composer, "Schedule send", "ctrl-shift-enter", None, ScheduleSend),
    shortcut!(Composer, Composer, "Mark as important", "ctrl-shift-i", Some("cmd-shift-i"), ToggleImportant),
    shortcut!(Composer, Composer, "Attach file", "alt-shift-o", Some("cmd-alt-o"), AttachFile),
    shortcut!(Composer, Composer, "Insert column or row", "ctrl-alt-=", None, InsertTableLine),
    shortcut!(Composer, Composer, "Delete column, row, or table", "ctrl-alt--", None, RemoveTableLine),
    shortcut!(Composer, Composer, "Code block", "ctrl-shift-b", None, ToggleCodeBlock),
    shortcut!(Composer, Composer, "Quote", "ctrl-alt-4", None, ToggleQuote),
    shortcut!(Composer, Composer, "Numbered list", "ctrl-shift-7", Some("cmd-shift-7"), ToggleNumberedList),
    shortcut!(Composer, Composer, "Bulleted list", "ctrl-shift-8", Some("cmd-shift-8"), ToggleBulletedList),
    shortcut!(Composer, Composer, "Heading 1", "ctrl-alt-1", None, SetHeading1),
    shortcut!(Composer, Composer, "Heading 2", "ctrl-alt-2", None, SetHeading2),
    shortcut!(Composer, Composer, "Heading 3", "ctrl-alt-3", None, SetHeading3),
    shortcut!(Composer, Composer, "Paragraph", "ctrl-alt-p", None, SetParagraph),
    // Before the keys that accept a call: on a Mac they share some, and the later one goes first.
    shortcut!(Calls, GlobalOverTextFields, "Toggle live captions", "alt-shift-c", Some("cmd-shift-a"), ToggleLiveCaptions),
    shortcut!(Calls, GlobalOverTextFields, "Start an audio call in this chat", "alt-shift-a", Some("cmd-alt-s"), StartAudioCall),
    shortcut!(Calls, GlobalOverTextFields, "Start a video call in this chat", "alt-shift-v", Some("cmd-shift-s"), StartVideoCall),
    shortcut!(Calls, GlobalOverTextFields, "Accept video call", "ctrl-shift-a", Some("cmd-shift-a"), AcceptCall),
    shortcut!(Calls, GlobalOverTextFields, "Accept audio call", "ctrl-shift-s", Some("cmd-shift-s"), AcceptAudioCall),
    shortcut!(Calls, GlobalOverTextFields, "Decline call", "ctrl-shift-d", Some("cmd-shift-d"), DeclineCall),
    shortcut!(Calls, GlobalOverTextFields, "Join the meeting from its reminder", "ctrl-shift-j", Some("cmd-shift-j"), JoinMeetingFromToast),
    shortcut!(Calls, GlobalOverTextFields, "Open the meeting chat from its reminder", "ctrl-shift-r", Some("ctrl-cmd-c"), OpenChatFromReminder),
    shortcut!(Calls, GlobalOverTextFields, "Hang up or leave", "ctrl-shift-h", Some("cmd-shift-h"), HangUpCall),
    shortcut!(Calls, GlobalOverTextFields, "Mute or unmute", "ctrl-shift-m", Some("cmd-shift-m"), ToggleCallMute),
    shortcut!(Calls, GlobalOverTextFields, "Toggle speaker", "ctrl-shift-u", Some("cmd-shift-u"), ToggleCallSpeaker),
    shortcut!(Calls, GlobalOverTextFields, "Turn camera on or off", "ctrl-shift-o", Some("cmd-shift-o"), ToggleCallCamera),
    shortcut!(Calls, GlobalOverTextFields, "Open the share menu or stop sharing", "ctrl-shift-e", Some("cmd-shift-e"), ToggleCallShare),
    shortcut!(Calls, GlobalOverTextFields, "Go to the sharing toolbar", "ctrl-shift-space", Some("cmd-shift-space"), GoToShareBar),
    shortcut!(Calls, GlobalOverTextFields, "Raise or lower hand", "ctrl-shift-k", Some("cmd-shift-k"), ToggleCallHand),
    shortcut!(Calls, GlobalOverTextFields, "Toggle background blur", "ctrl-shift-p", Some("cmd-shift-p"), ToggleBackgroundBlur),
    shortcut!(Calls, GlobalOverTextFields, "Open the lobby list", "ctrl-shift-y", Some("cmd-shift-y"), OpenLobbyList),
    shortcut!(Calls, GlobalOverTextFields, "Full screen", "f11", None, ToggleCallFullscreen),
    shortcut!(Calls, GlobalOverTextFields, "Zoom in on shared content", "alt-shift-=", Some("cmd-alt-="), ZoomShareIn),
    shortcut!(Calls, GlobalOverTextFields, "Zoom out on shared content", "alt-shift--", Some("cmd-alt--"), ZoomShareOut),
    shortcut!(Calls, GlobalOverTextFields, "Reset zoom on shared content", "alt-shift-0", Some("cmd-alt-0"), ZoomShareReset),
    shortcut!(Calls, OutsideTextFields, "Pan shared content up", "alt-shift-up", Some("cmd-alt-up"), PanShareUp),
    shortcut!(Calls, OutsideTextFields, "Pan shared content down", "alt-shift-down", Some("cmd-alt-down"), PanShareDown),
    shortcut!(Calls, OutsideTextFields, "Pan shared content left", "alt-shift-left", Some("cmd-alt-left"), PanShareLeft),
    shortcut!(Calls, OutsideTextFields, "Pan shared content right", "alt-shift-right", Some("cmd-alt-right"), PanShareRight),
    shortcut!(Calls, OutsideTextFields, PUSH_TO_TALK_LABEL, "ctrl-space", Some("alt-space"), PushToTalk),
];

/// Push to talk lasts while Ctrl, or Option on a Mac, is held with Space, or with the user's own
/// keys while all of their modifiers are held.
pub fn push_to_talk_modifier_held(modifiers: &Modifiers) -> bool {
    match custom_keys(PUSH_TO_TALK_LABEL).and_then(|keys| Keystroke::parse(&keys).ok()) {
        Some(own) => own.modifiers.is_subset_of(modifiers),
        None => modifiers.control || (cfg!(target_os = "macos") && modifiers.alt),
    }
}

/// Whether letting go of `key` ends push to talk.
pub fn ends_push_to_talk(key: &str) -> bool {
    match custom_keys(PUSH_TO_TALK_LABEL).and_then(|keys| Keystroke::parse(&keys).ok()) {
        Some(own) => own.key == key,
        None => key == "space",
    }
}

/// The tabs of the bar in their usual order. Ctrl+1 opens the first one of the bar, as in Teams.
const TAB_LABELS: [&str; 6] = [
    "Open Activity",
    "Show Chats",
    "Show Channels",
    "Open Calendar",
    "Show Calls",
    "Open Agents",
];
const TAB_KEYS: [(&str, &str); 9] = [
    ("ctrl-1", "cmd-1"),
    ("ctrl-2", "cmd-2"),
    ("ctrl-3", "cmd-3"),
    ("ctrl-4", "cmd-4"),
    ("ctrl-5", "cmd-5"),
    ("ctrl-6", "cmd-6"),
    ("ctrl-7", "cmd-7"),
    ("ctrl-8", "cmd-8"),
    ("ctrl-9", "cmd-9"),
];
const OPEN_APP: [fn() -> Box<dyn Action>; 9] = [
    || Box::new(OpenAppAt(0)),
    || Box::new(OpenAppAt(1)),
    || Box::new(OpenAppAt(2)),
    || Box::new(OpenAppAt(3)),
    || Box::new(OpenAppAt(4)),
    || Box::new(OpenAppAt(5)),
    || Box::new(OpenAppAt(6)),
    || Box::new(OpenAppAt(7)),
    || Box::new(OpenAppAt(8)),
];

/// The symbols a US keyboard types with Shift, in the order of the plain keys. Other English ones
/// differ in a few, such as £ on a British 3: those keys do not work there.
const PLAIN_KEYS: &str = "1234567890=";
const SHIFTED_KEYS: &str = "!@#$%^&*()+";

/// Whether the keyboard has the symbols of `SHIFTED_KEYS` with Shift. On others they are elsewhere: a
/// French one types & without Shift, so Ctrl+1 would arrive as Ctrl+&. Linux names the layout
/// "English (US)", macOS "com.apple.keylayout.US".
fn is_english(layout: &str) -> bool {
    match layout.strip_prefix("com.apple.keylayout.") {
        Some("ABC-AZERTY" | "ABC-QWERTZ") => false,
        Some(name) => ["ABC", "US", "British", "Australian", "Irish"]
            .iter()
            .any(|english| name.starts_with(english)),
        // The programmer Dvorak types the symbols without Shift.
        None => layout.starts_with("English") && !layout.contains("programmer"),
    }
}

/// Reads the keyboard layout again. True when that changes the keys of the shortcuts.
fn read_layout(cx: &App) -> bool {
    let english = is_english(cx.keyboard_layout().id());
    ENGLISH_KEYBOARD.replace(english) != english
}

/// Binds the shortcuts again when the user switches to a keyboard with other symbols.
pub fn follow_layout_changes(cx: &mut App) {
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        cx.on_keyboard_layout_change(|cx| {
            if read_layout(cx) {
                bind_again(cx);
            }
        })
        .detach();
    }
}

/// How Linux and macOS send `keys` when it is Shift with a digit or =: they fold Shift into the
/// symbol, so Ctrl+Shift+7 arrives as Ctrl+&.
fn as_sent(keys: &str) -> Option<String> {
    let pressed = Keystroke::parse(keys).ok()?;
    let mut plain = PLAIN_KEYS.chars().map(String::from);
    let place = plain.position(|key| key == pressed.key)?;
    let symbol = SHIFTED_KEYS.chars().nth(place)?;
    let modifiers = keys.strip_suffix(&pressed.key)?.replace("shift-", "");
    pressed
        .modifiers
        .shift
        .then(|| format!("{modifiers}{symbol}"))
}

thread_local! {
    static ENGLISH_KEYBOARD: Cell<bool> = const { Cell::new(false) };
    static TAB_PLACES: RefCell<Vec<Option<&'static str>>> = RefCell::new(tab_places(&[]));
}

/// `shown` first, where an app is `None`, then the tabs the bar does not show.
fn tab_places(shown: &[Option<&'static str>]) -> Vec<Option<&'static str>> {
    let hidden = TAB_LABELS.into_iter().map(Some);
    let hidden = hidden.filter(|label| !shown.contains(label));
    shown.iter().copied().chain(hidden).collect()
}

/// The number keys of a tab. `None` for other shortcuts.
fn tab_keys(label: &str) -> Option<(&'static str, &'static str)> {
    let place =
        TAB_PLACES.with_borrow(|places| places.iter().position(|one| *one == Some(label)))?;
    Some(TAB_KEYS.get(place).copied().unwrap_or_default())
}

/// Gives the tabs of the bar the number keys of their places.
pub fn number_tabs(shown: &[Option<&'static str>], cx: &mut App) {
    let places = tab_places(shown);
    if TAB_PLACES.with_borrow(|known| *known != places) {
        TAB_PLACES.set(places);
        cx.defer(bind_again);
    }
}

impl Shortcut {
    pub fn default_keys(&self) -> &'static str {
        tab_keys(self.label).map_or(self.keys, |(keys, _)| keys)
    }

    fn default_mac_keys(&self) -> Option<&'static str> {
        tab_keys(self.label).map_or(self.mac_keys, |(_, mac_keys)| Some(mac_keys))
    }

    pub fn keys_for_platform(&self) -> &'static str {
        match self.default_mac_keys() {
            Some(mac_keys) if cfg!(target_os = "macos") => mac_keys,
            _ => self.default_keys(),
        }
    }

    /// The user's keys or the default ones. `None` when the user gave its keys to another shortcut.
    pub fn current_keys(&self) -> Option<Cow<'static, str>> {
        match custom_keys(self.label) {
            Some(keys) => (!keys.is_empty()).then_some(Cow::Owned(keys)),
            None => Some(self.keys_for_platform())
                .filter(|keys| !keys.is_empty() && !super::custom_keys::taken(self, keys))
                .map(Cow::Borrowed),
        }
    }

    /// All keys that trigger this shortcut now.
    pub(super) fn bound_keys(&self) -> Vec<Cow<'static, str>> {
        if custom_keys(self.label).is_some() {
            return self.current_keys().into_iter().collect();
        }
        let linux_keys = LINUX_SHIFTED_KEYS
            .iter()
            .filter(|_| cfg!(target_os = "linux"));
        let alternates = ALTERNATE_KEYS
            .iter()
            .chain(linux_keys)
            .filter(|(label, _)| *label == self.label)
            .map(|(_, alternate)| *alternate);
        let mac_keys = self
            .default_mac_keys()
            .filter(|_| cfg!(target_os = "macos"));
        let as_sent = [Some(self.default_keys()), mac_keys]
            .into_iter()
            .flatten()
            .filter(|_| ENGLISH_KEYBOARD.get() && self.binds_symbols())
            .filter_map(as_sent);
        [self.default_keys()]
            .into_iter()
            .chain(alternates)
            .chain(mac_keys)
            .map(Cow::Borrowed)
            .chain(as_sent.map(Cow::Owned))
            .collect()
    }

    /// The zoom of shared content has its own symbols on Linux and Cmd+Option on a Mac, where
    /// Option with a symbol types a character.
    fn binds_symbols(&self) -> bool {
        self.group != Group::Calls
    }

    /// Whether typing goes before `keys` on a Mac: they type a character, and Teams has other keys
    /// for this shortcut there. The user's own keys and those of Teams go before typing, as in
    /// Teams.
    pub fn yields_to_typing(&self, keys: &str) -> bool {
        custom_keys(self.label).is_none()
            && (self.default_mac_keys()).is_some_and(|mac_keys| mac_keys != keys)
            && types_a_character(keys)
    }

    /// Every key and context this shortcut is bound to, in binding order.
    fn sources(&self) -> Vec<LayoutBinding> {
        let as_pressed = custom_keys(self.label).is_some();
        let contexts: &[Option<&'static str>] = match self.scope {
            Scope::Global => &[None],
            Scope::OutsideComposer => &[Some(OUTSIDE_COMPOSER_CONTEXT)],
            Scope::GlobalOverTextFields => &[None, Some(TEXT_FIELD_CONTEXT)],
            Scope::OutsideTextFields => &[Some(OUTSIDE_TEXT_FIELD_CONTEXT)],
            Scope::OutsideMacTextFields if cfg!(target_os = "macos") => {
                &[Some(OUTSIDE_TEXT_FIELD_CONTEXT)]
            }
            Scope::OutsideMacTextFields => &[None],
            Scope::Calendar => &[Some(CALENDAR_CONTEXT)],
            Scope::Composer => &[Some(COMPOSER_CONTEXT)],
            Scope::MeetingForm => &[Some(MEETING_FORM_CONTEXT)],
            Scope::EventDialog => &[Some(EVENT_DIALOG_CONTEXT)],
        };
        // Keys the user gave to another shortcut stay there, also when a new version has them here.
        self.bound_keys()
            .into_iter()
            .filter(|keys| !keys.is_empty())
            .filter(|keys| as_pressed || !super::custom_keys::taken(self, keys))
            .flat_map(|keys| {
                let mac = cfg!(target_os = "macos");
                let contexts = if mac && self.yields_to_typing(&keys) {
                    vec![Some(if self.scope == Scope::Composer {
                        "Composer && !Input"
                    } else {
                        OUTSIDE_TEXT_FIELD_CONTEXT
                    })]
                } else {
                    contexts_for(&keys, contexts, mac)
                };
                contexts.into_iter().map(move |context| LayoutBinding {
                    keys: keys.clone(),
                    context,
                    action: self.action,
                    as_pressed,
                })
            })
            .collect()
    }
}

/// Pairs that Teams puts on the same keys on a Mac: the first one acts while a call rings, the
/// second one otherwise.
const SHARED_KEYS: &[(&str, &str)] = &[
    ("Accept audio call", "Start a video call in this chat"),
    ("Accept video call", "Toggle live captions"),
    ("Jump to last read or newest message", "Join an event"),
];

pub fn may_share_keys(first: &Shortcut, second: &Shortcut) -> bool {
    SHARED_KEYS.contains(&(first.label, second.label))
        || SHARED_KEYS.contains(&(second.label, first.label))
}

/// Whether `keys` are Option with a character, which types another one on a Mac: Option+Shift+A
/// is Å.
fn types_a_character(keys: &str) -> bool {
    Keystroke::parse(keys).is_ok_and(|pressed| {
        let held = pressed.modifiers;
        held.alt && !held.control && !held.platform && pressed.key.chars().count() == 1
    })
}

/// On macOS a text field keeps `MAC_TEXT_FIELD_KEYS`: those bind only outside text fields. An
/// unscoped copy would win over the field's own binding, as the later registration at equal depth.
fn contexts_for<'a>(keys: &str, contexts: &[Option<&'a str>], mac: bool) -> Vec<Option<&'a str>> {
    if mac && MAC_TEXT_FIELD_KEYS.contains(&keys) && contexts.contains(&None) {
        vec![Some(OUTSIDE_TEXT_FIELD_CONTEXT)]
    } else {
        contexts.to_vec()
    }
}

/// Display text for a shortcut label. The English label stays the lookup identifier.
pub fn label_text(label: &str) -> String {
    let slug = label
        .to_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    tr(&format!("shortcuts.label.{slug}"))
}

pub const MARK_ALL_READ_LABEL: &str = "Mark all as read";
pub const COLLAPSE_ALL_LABEL: &str = "Collapse all sections";
pub const PUSH_TO_TALK_LABEL: &str = "Hold to talk while muted";

pub fn keys_for_label(label: &str) -> Option<String> {
    SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.label == label)
        .and_then(Shortcut::current_keys)
        .map(|keys| display_keys(&keys))
}

/// A text that names the default keys of a shortcut, with the user's own keys instead.
pub fn with_current_keys(text: String, label: &str) -> String {
    let Some(shortcut) = SHORTCUTS.iter().find(|shortcut| shortcut.label == label) else {
        return text;
    };
    if custom_keys(label).is_none() {
        return text;
    }
    let default = display_keys(shortcut.keys_for_platform());
    match shortcut.current_keys() {
        Some(keys) => text.replace(&default, &display_keys(&keys)),
        None => text.replace(&format!(" ({default})"), ""),
    }
}

pub fn display_keys(keys: &str) -> String {
    format_keys(keys, true)
}

/// Keep English key names searchable when a different UI language is selected.
pub fn english_display_keys(keys: &str) -> String {
    format_keys(keys, false)
}

fn format_keys(keys: &str, localized: bool) -> String {
    let (modifiers, key) = match keys.strip_suffix("--") {
        Some(modifiers) => (modifiers, "-"),
        None => keys.rsplit_once('-').unwrap_or(("", keys)),
    };
    modifiers
        .split('-')
        .filter(|part| !part.is_empty())
        .chain([key])
        .map(|part| {
            let (catalog_key, english) = match part {
                "ctrl" => ("shortcuts.key.ctrl", "Ctrl"),
                "cmd" => return "Cmd".to_owned(),
                "alt" => return "Alt".to_owned(),
                "shift" => ("shortcuts.key.shift", "Shift"),
                "up" => ("shortcuts.key.up", "Up"),
                "down" => ("shortcuts.key.down", "Down"),
                "left" => ("shortcuts.key.left", "Left"),
                "right" => ("shortcuts.key.right", "Right"),
                "enter" => ("shortcuts.key.enter", "Enter"),
                "space" => ("shortcuts.key.space", "Space"),
                "pageup" => ("shortcuts.key.page_up", "Page Up"),
                "pagedown" => ("shortcuts.key.page_down", "Page Down"),
                "home" => ("shortcuts.key.home", "Home"),
                "end" => ("shortcuts.key.end", "End"),
                "=" => ("shortcuts.key.plus", "Plus"),
                "-" => ("shortcuts.key.minus", "Minus"),
                "escape" => ("shortcuts.key.escape", "Esc"),
                other => return other.to_uppercase(),
            };
            if localized {
                tr(catalog_key)
            } else {
                english.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// The scopes of every [`bind_scopes`] call, to bind them again.
#[derive(Default)]
struct BoundScopes(Vec<Vec<Scope>>);

impl Global for BoundScopes {}

fn sources_in(scopes: &[Scope]) -> Vec<LayoutBinding> {
    SHORTCUTS
        .iter()
        .filter(|shortcut| scopes.contains(&shortcut.scope))
        .flat_map(Shortcut::sources)
        .chain(app_sources(scopes))
        .collect()
}

fn app_sources(scopes: &[Scope]) -> Vec<LayoutBinding> {
    if !scopes.contains(&Scope::GlobalOverTextFields) {
        return Vec::new();
    }
    let places = TAB_PLACES.with_borrow(Vec::clone);
    let apps = (places.iter().zip(TAB_KEYS).zip(OPEN_APP)).filter(|((tab, _), _)| tab.is_none());
    apps.flat_map(|((_, (keys, mac_keys)), action)| {
        let mac = cfg!(target_os = "macos").then_some(mac_keys);
        [Some(keys), mac]
            .into_iter()
            .flatten()
            .map(move |keys| (keys, action))
    })
    .filter(|(keys, _)| !super::custom_keys::given(keys))
    .flat_map(|(keys, action)| {
        [None, Some(TEXT_FIELD_CONTEXT)].map(|context| LayoutBinding {
            keys: keys.into(),
            context,
            action,
            as_pressed: false,
        })
    })
    .collect()
}

pub fn bind_scopes(cx: &mut App, scopes: &[Scope]) {
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        read_layout(cx);
    }
    cx.default_global::<BoundScopes>().0.push(scopes.to_vec());
    keyboard_layout::bind(cx, sources_in(scopes));
}

/// Brings the bindings in line with the user's own keys.
pub(super) fn bind_again(cx: &mut App) {
    let scopes = &cx.default_global::<BoundScopes>().0;
    let batches = scopes.iter().map(|scopes| sources_in(scopes)).collect();
    keyboard_layout::rebind(cx, batches);
}

/// Only these keys, not every key bound to the same caret movements (Cmd+Left on
/// macOS is also Home), so the composer can hand them to the message list.
pub fn bind_composer_paging_keys(cx: &mut App) {
    let context = Some(COMPOSER_TEXT_FIELD_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("pageup", ScrollMessagesPageUp, context),
        KeyBinding::new("pagedown", ScrollMessagesPageDown, context),
        KeyBinding::new("home", ScrollMessagesToTop, context),
        KeyBinding::new("end", ScrollMessagesToBottom, context),
    ]);
}

pub fn shortcuts_in(group: Group) -> impl Iterator<Item = &'static Shortcut> {
    SHORTCUTS
        .iter()
        .filter(move |shortcut| shortcut.group == group)
}

/// For tests, which have no real keyboard layout.
#[cfg(any(test, feature = "test-support"))]
pub fn set_english_keyboard(english: bool, cx: &mut App) {
    ENGLISH_KEYBOARD.set(english);
    bind_again(cx);
}

#[cfg(test)]
mod tests {
    use super::{
        OUTSIDE_TEXT_FIELD_CONTEXT, TEXT_FIELD_CONTEXT, as_sent, contexts_for, is_english,
    };

    #[test]
    fn shifted_digits_become_the_symbols_of_an_english_keyboard() {
        assert_eq!(as_sent("ctrl-shift-7").as_deref(), Some("ctrl-&"));
        assert_eq!(as_sent("alt-shift-1").as_deref(), Some("alt-!"));
        assert_eq!(as_sent("ctrl-shift-=").as_deref(), Some("ctrl-+"));
        for unchanged in ["ctrl-1", "ctrl-shift-a", "ctrl-shift-tab", "f11"] {
            assert_eq!(as_sent(unchanged), None, "{unchanged}");
        }
        for layout in [
            "English (US)",
            "com.apple.keylayout.US",
            "com.apple.keylayout.ABC",
        ] {
            assert!(is_english(layout), "{layout}");
        }
        for layout in [
            "French",
            "English (programmer Dvorak)",
            "German",
            "com.apple.keylayout.French",
            "com.apple.keylayout.ABC-AZERTY",
        ] {
            assert!(!is_english(layout), "{layout}");
        }
    }

    #[test]
    fn mac_text_field_keys_bind_only_outside_text_fields_on_macos() {
        let global = [None, Some(TEXT_FIELD_CONTEXT)];
        assert_eq!(
            contexts_for("alt-left", &global, true),
            [Some(OUTSIDE_TEXT_FIELD_CONTEXT)]
        );
        assert_eq!(
            contexts_for("cmd-[", &global, true),
            [Some(OUTSIDE_TEXT_FIELD_CONTEXT)]
        );
        assert_eq!(
            contexts_for("ctrl-h", &global, true),
            [Some(OUTSIDE_TEXT_FIELD_CONTEXT)]
        );
        assert_eq!(contexts_for("alt-left", &global, false), global);
        assert_eq!(contexts_for("cmd-1", &global, true), global);
    }
}

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

const WIDGETS_FILE: &str = "widgets.rs";
const SCAN_ALLOWLIST: &[(&str, &str)] = &[
    ("views/toolbar_placement.rs", ".top(px(-SLOT_HEIGHT))"),
    ("views/conversation.rs", ".bottom(px(-1.))"),
    // The line under a tab lies over the border that is its ring.
    ("channel_tabs.rs", ".bottom(px(-RING_WIDTH))"),
];

fn source_roots() -> Vec<PathBuf> {
    let crates_directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut roots: Vec<PathBuf> = fs::read_dir(crates_directory.join("ui"))
        .expect("read ui directory")
        .map(|entry| entry.expect("directory entry").path())
        .chain([crates_directory.join("app")])
        .map(|path| path.join("src"))
        .filter(|path| path.is_dir())
        .collect();
    roots.sort();
    roots
}

fn source_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read source directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            source_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn negative_offsets(
    pattern: &Regex,
    source: &str,
    relative: &str,
) -> Vec<(usize, Option<usize>, String)> {
    pattern
        .find_iter(source)
        .map(|found| {
            let line_number = source[..found.start()].matches('\n').count() + 1;
            let from_match = &source[found.start()..];
            let allowed = SCAN_ALLOWLIST.iter().position(|(allowed_file, snippet)| {
                *allowed_file == relative && from_match.starts_with(snippet)
            });
            let line_end = from_match.find('\n').unwrap_or(from_match.len());
            (
                line_number,
                allowed,
                from_match[..line_end].trim().to_owned(),
            )
        })
        .collect()
}

fn offset_pattern() -> Regex {
    Regex::new(r"\.(top|right|bottom|left|inset)\(\s*(px\(\s*)?-").expect("pattern")
}

#[test]
fn matcher_catches_wrapped_offsets() {
    let source = "let a = 1;\nlet b = div()\n    .top(\n        px(-4.))\n    .left(px(2.));\n";
    let found = negative_offsets(&offset_pattern(), source, "views/other.rs");
    assert_eq!(found, [(3, None, ".top(".to_owned())]);
}

#[test]
fn matcher_matches_allowlist_from_match_start() {
    let source = "x\n    .bottom(px(-1.))\n";
    let found = negative_offsets(&offset_pattern(), source, "views/conversation.rs");
    assert_eq!(found, [(2, Some(1), ".bottom(px(-1.))".to_owned())]);
}

#[test]
fn negative_offsets_go_through_corner_badge() {
    let pattern = offset_pattern();
    let mut matched_allowlist = HashSet::new();
    let mut violations = Vec::new();
    for root in source_roots() {
        let mut files = Vec::new();
        source_files(&root, &mut files);
        for file in files {
            let relative = file
                .strip_prefix(&root)
                .expect("inside src")
                .to_string_lossy()
                .replace('\\', "/");
            if relative == WIDGETS_FILE || relative == "layout_guard.rs" {
                continue;
            }
            let source = fs::read_to_string(&file).expect("read source file");
            for (line_number, position, text) in negative_offsets(&pattern, &source, &relative) {
                match position {
                    Some(position) => {
                        matched_allowlist.insert(position);
                    }
                    None => violations.push(format!(
                        "{relative}:{line_number}: negative absolute offset, use widgets::corner_badge: {text}"
                    )),
                }
            }
        }
    }
    let stale: Vec<String> = SCAN_ALLOWLIST
        .iter()
        .enumerate()
        .filter(|(position, _)| !matched_allowlist.contains(position))
        .map(|(_, (file, snippet))| format!("stale allowlist entry, remove it: {file} {snippet}"))
        .collect();
    assert!(
        violations.is_empty() && stale.is_empty(),
        "{}",
        violations
            .into_iter()
            .chain(stale)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn hover_styles_never_toggle_display() {
    let toggle =
        Regex::new(r"hover\([^|]*\|\w+\|\s*\w+\s*\.\s*(hidden|flex|block|grid)\(\)").unwrap();
    let mut files = Vec::new();
    for root in source_roots() {
        source_files(&root, &mut files);
    }
    let offenders: Vec<String> = files
        .iter()
        .flat_map(|path| {
            let source = fs::read_to_string(path).unwrap();
            source
                .lines()
                .enumerate()
                .filter(|(_, line)| toggle.is_match(line))
                .map(|(index, _)| format!("{}:{}", path.display(), index + 1))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "hover styles must toggle visible()/invisible(), not display (gpui panics \"must call prepaint before paint\"): {offenders:?}"
    );
}

pub(crate) mod frames {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use app_ui_kit::layout::{COMFY_RUNWAY_WIDTH, ISLAND_GAP, RAIL_WIDTH, ROW_PADDING};
    use gpui_kit::test::{ElementSnapshot, TestWindowExt as _};
    use gpui_kit::{
        App, AppContext as _, Bounds, FocusHandle, Pixels, Point, Role, ScrollDelta,
        ScrollWheelEvent, TestAppContext, VisualTestContext, WindowOptions, point, px, size,
    };
    use store::Store;

    use std::time::Instant;

    use calling::{
        CallCommand, CallState, CallUpdate, CaptionEntry, CaptionState, RosterEntry, VideoKey,
        VideoPicture, call_channel,
    };
    use gpui_kit::Entity;

    use crate::app_state::{AppHandle, AppState, Mode, QuickView, Selection};
    use crate::call::side_panel::{SIDE_PANEL_WIDTH, SIDE_PANELS_MAX_SHARE};
    use crate::call::{ActiveCall, CallModel, ConsultCall, ZoomStep};
    use crate::channel_files::DownloadSource;
    use crate::demo;
    use crate::render::{
        CODE_BLOCK_TAG, CODE_BODY_TAG, CODE_LINE_TAG, CODE_LINES_TAG, TABLE_SCROLL_TAG, TABLE_TAG,
    };
    use crate::reopen_view::{self, LastView};
    use crate::settings::{item_selector, label, label_selector, metrics};
    use crate::settings_section::SettingsSection;
    use crate::user_activity::UserInput;
    use crate::views::activity_panel::ACTIVITY_PROPOSALS_TAG;
    use crate::views::call_banner::SPEAKER_BANNER_TAG;
    use crate::views::call_mic_meter::MIC_LEVEL_TAG;
    use crate::views::call_share_prompt::{PRESENT_CANCEL_TAG, PRESENT_INSTEAD_TAG};
    use crate::views::call_speaker::{SPEAKER_PERCENT_TAG, SPEAKER_VOLUME_TAG};
    use crate::views::call_transcript::TranscriptPanel;
    use crate::views::call_view::{CHAT_PANEL_TAG, SIDE_PANEL_HANDLE_TAG};
    use crate::views::call_window::CALL_WINDOW_TAG;
    use crate::views::calls_page::{
        CALLS_DIAL_TAG, CALLS_DIAL_TO_TAG, CALLS_HISTORY_FILTERS_TAG, CALLS_HISTORY_SEARCH_TAG,
        CALLS_HISTORY_TAG, CALLS_HISTORY_TITLE_TAG, PAGE_PADDING, history_filter_selector,
    };
    use crate::views::composer::delivery::{
        COMPOSER_IMPORTANCE_LABEL_TAG, COMPOSER_URGENT_BANNER_TAG, DELIVERY_MENU_TAG,
    };
    use crate::views::composer::plus_menu::{COMPOSER_PLUS_TAG, PlusAction};
    use crate::views::composer::{
        CHAT_SUBJECT_TAG, COMPOSER_ACTIONS_TAG, COMPOSER_BOX_TAG, COMPOSER_FORMAT_BAR_TAG,
        COMPOSER_FORMAT_DIVIDER_TAG, COMPOSER_FORMAT_TAG, COMPOSER_INPUT_TAG, COMPOSER_SEND_TAG,
        COMPOSER_STACKED_ACTIONS_TAG, POST_ANNOUNCEMENT_TAG, POST_ANNOUNCEMENT_TOGGLE_TAG,
        POST_AUDIENCE_TAG, POST_CARD_DIVIDER_TAG, POST_CARD_FOOTER_TAG, POST_CARD_HEADER_TAG,
        POST_CARD_SEND_TAG, POST_CARD_SUBJECT_TAG,
    };
    use crate::views::conversation::{
        CHANNEL_DETAILS_BUTTON, CHANNEL_DETAILS_PEOPLE_TAG, CHANNEL_DETAILS_PINNED_TAG,
        CHANNEL_DETAILS_SHARED_TAG, CHANNEL_DETAILS_TAG,
    };
    use crate::views::conversation::{
        FEED_EDGE_TAG, FORWARD_FOOTER_BAR_TAG, FORWARD_FOOTER_COUNT_TAG, FORWARD_FOOTER_NEXT_TAG,
        FORWARD_FOOTER_TAG, HEADER_DIVIDER, MEMBERS_BUTTON, THREAD_PANE_FOLLOW_TAG,
        THREAD_PANE_HANDLE_TAG, THREAD_PANE_SEND_TO_TAG, THREAD_PANE_TAG, TIMELINE_TAG, TYPING_TAG,
    };
    use crate::views::downloads_dialog::{
        DOWNLOADS_DIALOG_TAG, DOWNLOADS_EMPTY_TAG, row_selector as downloads_row_selector,
    };
    use crate::views::find_panel::{
        FIND_DIVIDER_TAG, FIND_INPUT_TAG, FIND_PANEL_TAG, FIND_RESULTS_TAG,
    };
    use crate::views::forward_dialog::{FORWARD_CARD_TAG, FORWARD_PREVIEW_TAG};
    use crate::views::group_name::{GROUP_NAME_BUTTON, GROUP_NAME_FORM};
    use crate::views::group_picture::{
        GROUP_PICTURE_BUTTON, GROUP_PICTURE_DIALOG, GROUP_PICTURE_PREVIEW, GROUP_PICTURE_SAVE,
        GROUP_PICTURE_UPLOAD,
    };
    use crate::views::jump_highlight::JUMP_TINT_TAG;
    use crate::views::message_actions::{
        MESSAGE_TOOLBAR_TAG, TOOLBAR_EDIT_TAG, TOOLBAR_REPLY_TAG, TOOLBAR_THREAD_TAG,
    };
    use crate::views::message_row::{
        BUBBLE_META_TAGS, BUBBLE_TAGS, IMPORTANCE_LABEL_TAG, MENTION_MARK_TAG, SUBJECT_TAG,
        TOOLBAR_RIGHT_INSET, bubble_padding_y, select_box_selector,
    };
    use crate::views::pin_banner::{BANNER_INSET, PIN_BANNER_TAG};
    use crate::views::post_card::{
        POST_AVATAR_TAG, POST_BODY_TAG, POST_CARD_TAG, POST_FOOTER_AVATAR_TAG,
    };
    use crate::views::proposal_card::{PROPOSAL_BUTTON_AREA, PROPOSAL_CARD, PROPOSAL_VIEW};
    use crate::views::quick_view_pane::QUICK_VIEW_EMPTY;
    use crate::views::reaction_proposal_pill::REACTION_PILL;
    use crate::views::recap_tab::RECAP_REGION;
    use crate::views::settings_rows::select_selector;
    use crate::views::share_camera::{
        SHARE_CAMERA_CONFIRM_TAG, SHARE_CAMERA_PICTURE_TAG, SHARE_CAMERA_TAG,
    };
    use crate::views::share_panel::{
        SHARE_CONFIRM_TAG, SHARE_LIST_VIEW_TAG, SHARE_PANEL_TAG, SHARE_PREVIEW_TAG,
    };
    use crate::views::shell::chat_list_resize::CHAT_LIST_HANDLE_TAG;
    use crate::views::shell::{AppShell, LastViewWaits, Startup, bind_keys, install_globals};
    use crate::views::shortcuts::{
        ClearChatFilters, FilterMutedChats, FindInChat, GoBack, GoForward, OpenActivity,
        OpenAgents, OpenCalendar, OpenCallsTab, OpenChannelsTab, OpenChatFilter, OpenChatsTab,
        OpenSaved,
    };
    use crate::views::sidebar::SIDEBAR_SCROLL_DIVIDER;
    use crate::views::sidebar::chat_filter_bar::{
        FILTER_EMPTY_TAG, FILTER_INPUT_TAG, FILTER_PILLS_TAG, FILTER_TAG,
    };
    use crate::views::sidebar::list_cursor::LIST_CURSOR_TAG;
    use crate::views::sidebar::{channel_row_selector, chat_row_selector, section_header_selector};
    use crate::views::status_menu::{OWN_AVATAR_DISC, TITLE_AVATAR_SIZE};
    use crate::views::text_viewer::{
        TEXT_VIEWER_BODY_TAG, TEXT_VIEWER_CLOSE_TAG, TEXT_VIEWER_DOWNLOAD_TAG,
        TEXT_VIEWER_HEADER_TAG, TEXT_VIEWER_NAME_TAG, TEXT_VIEWER_OPEN_TAG, open_text_viewer,
        open_with_text_for_test,
    };
    use crate::views::thread_post::{THREAD_FOOTER_TAG, THREAD_REPLIED_IN_TAG};
    use crate::views::widgets::{
        COUNT_BADGE, RAIL_BADGE, badge_ink_centre, badge_pill, badge_selector, badge_text_origin,
        badge_text_selector, count_badge,
    };
    use gpui_kit::component::fluent::{
        BUTTON_ICON_GAP_SMALL, DROPDOWN_OFFSET, MENU_ICON_LABEL_GAP, MENU_LIST_PADDING,
        OPTION_CHECK_GAP, OPTION_CHECK_INSET,
    };
    use gpui_kit::component::menu::selectors::{
        ITEMS_SELECTOR, icon_selector, item_selector as menu_item_selector,
        label_selector as menu_label_selector,
    };
    use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent};
    use std::rc::Rc;
    use teams_core::{ChatSection, FileCard, FileKind};

    fn runway_margin(width: f32) -> f32 {
        ((width - COMFY_RUNWAY_WIDTH) / 2.).max(0.)
    }

    const GUARDED: &[&str] = &[
        "shell",
        "shell/title-bar",
        "shell/title-bar/search",
        "shell/title-bar/own-status",
        "shell/title-bar/own-status/avatar",
        OWN_AVATAR_DISC,
        "shell/islands",
        RAIL_TAG,
        "shell/islands/sidebar",
        "shell/islands/main",
    ];
    const CALL_GUARDED: &[&str] = &[
        "shell/islands/main/call-header",
        "shell/islands/main/call-stage",
        "shell/islands/main/call-header/controls",
        "shell/islands/main/call-header/controls/mic",
        "shell/islands/main/call-header/leave",
    ];
    const AGENTS_LIST: &str = "shell/islands/sidebar/agents";
    const CALENDAR: &str = "shell/islands/calendar";
    use crate::views::calendar_picker::{
        CALENDAR_PANE_TAG, MINI_MONTH_TAG, ORG_TEAM_GROUP_TAG, OTHER_PEOPLE_GROUP_TAG,
        OWN_GROUP_MENU_TAG, PEOPLE_FAILED_TAG, PEOPLE_GROUP_TAG, PERSON_LOADING_TAG,
    };
    use crate::views::calendar_view::{
        CALENDAR_DAY_HEADERS_TAG, CALENDAR_FILTER_TAG, CALENDAR_HEADER_TAG,
        CALENDAR_NEW_MEETING_TAG, CALENDAR_PANELS_TAG, CALENDAR_SPAN_BUTTON_TAG,
        PEOPLE_LOADING_TAG, PEOPLE_NOTICE_TAG,
    };
    const CHAT_FILTER_TAGS: &[&str] = &[FILTER_TAG, FILTER_PILLS_TAG];
    const CHAT_FILTER_OPEN_TAGS: &[&str] = &[FILTER_INPUT_TAG, FILTER_EMPTY_TAG];
    const FIND_TAGS: &[&str] = &[
        FIND_PANEL_TAG,
        FIND_DIVIDER_TAG,
        FIND_INPUT_TAG,
        FIND_RESULTS_TAG,
    ];
    const CALLS_TAGS: &[&str] = &[
        "shell/islands/main/calls-dial",
        "shell/islands/main/calls-history",
        CALLS_SPEED_DIAL,
    ];
    const CALLS_SPEED_DIAL: &str = "shell/islands/main/calls-speed-dial";
    const PREJOIN_TAGS: &[&str] = &[
        "shell/islands/main/prejoin",
        "shell/islands/main/prejoin/body",
        "shell/islands/main/prejoin/body/preview",
        "shell/islands/main/prejoin/body/controls",
        "shell/islands/main/prejoin/actions",
    ];
    const PREJOIN_LINK: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_guard%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d";
    const CONSULT_GUARDED: &[&str] = &[
        "shell/islands/main/call-banners",
        "shell/islands/main/call-banners/call-consult",
        "shell/islands/main/call-banners/call-consult/transfer",
        "shell/islands/main/call-banners/call-consult/resume",
    ];
    const CALL_TRANSCRIPT: &str = "shell/islands/main/call-transcript";
    const PEOPLE_PANEL: &str = "shell/islands/main/call-people";
    const MEETING_INFO_PANEL: &str = "shell/islands/main/call-meeting-info";
    const SHARE_GUARDED: &[&str] = &[
        "shell/islands/main/call-stage/share-content",
        "shell/islands/main/call-stage/share-content/zoom-chip",
        "shell/islands/main/call-stage/share-strip",
    ];
    const OVERLAY_PANELS: &[&str] = &[CALL_TRANSCRIPT, PEOPLE_PANEL, MEETING_INFO_PANEL];
    /// A side panel too wide for the row floats over the stage and its
    /// banners, never over the toolbar above them.
    const OVERLAY_CHROME: &[&str] = &[
        "shell/islands/main/call-banners",
        "shell/islands/main/call-stage",
    ];
    const MENU: &str = "popup-menu";
    const OWN_STATUS: &str = "shell/title-bar/own-status";
    const RECAP_TAB: &str = "shell/islands/main/recap-tab";
    const RECAP_MEETING_CHAT: &str = "demo-chat-meeting-standup";
    const PROPOSAL_CHAT: &str = "demo-chat-release";
    const REACTION_CHAT: &str = "demo-chat-mara";
    const IMPORTANCE_CHATS: [&str; 2] = ["demo-chat-priya", "demo-chat-atlas"];
    const IMPORTANCE_LABEL_INSET_X: f32 = 12.;
    const AGENT_TAGS: [&str; 4] = [
        PROPOSAL_CARD,
        PROPOSAL_VIEW,
        PROPOSAL_BUTTON_AREA,
        REACTION_PILL,
    ];
    const SETTINGS_TAGS: &[&str] = &[
        "settings",
        "settings/nav",
        "settings/nav/help",
        "settings/nav/about",
        "settings/main",
        "settings/main/header",
        "settings/main/header/close",
        "settings/main/body",
    ];
    const SETTINGS_BODY: &str = "settings/main/body";
    const SETTINGS_NAV: &str = "settings/nav";
    const SETTINGS_NAV_HELP: &str = "settings/nav/help";
    const SETTINGS_NAV_ABOUT: &str = "settings/nav/about";
    const NAV_LABEL_SIZE: f32 = 14.;
    const NAV_LINE_HEIGHT: f32 = 20.;
    const SETTINGS_CONTENT: &str = "settings/main/body/content";
    const MEMBERS_TAGS: &[&str] = &["chat-members-popup", "chat-members-popup/divider"];
    const MEMBERS_CHAT: &str = "demo-chat-release";
    const SIDEBAR: &str = "shell/islands/sidebar";
    const MAIN: &str = "shell/islands/main";
    const EDGE_DIVIDERS: &[&str] = &[SIDEBAR_SCROLL_DIVIDER, HEADER_DIVIDER];
    const DIVIDER_SEGMENT: &str = "divider";
    const DIVIDER_THICKNESS: f32 = 1.;
    const INSET_TOLERANCE: f32 = 1.;
    const INSET_RULES: &[InsetRule] = &[
        InsetRule {
            panel: "settings/nav",
            content: "settings/nav/about",
            edges: &[Edge::Left, Edge::Right, Edge::Bottom],
        },
        InsetRule {
            panel: "settings/nav",
            content: "settings/nav/help",
            edges: &[Edge::Left, Edge::Right],
        },
        InsetRule {
            panel: "settings/main",
            content: "settings/main/header/close",
            edges: &[Edge::Top, Edge::Right],
        },
    ];
    const SCROLLED_INSET_RULE: InsetRule = InsetRule {
        panel: SETTINGS_BODY,
        content: SETTINGS_CONTENT,
        edges: &[Edge::Left, Edge::Bottom],
    };
    const SCROLLED_INSET_ALLOWLIST: &[(SettingsSection, &str)] = &[(
        SettingsSection::Agents,
        "Agents pages carry their own PAGE_PADDING side inset, the body narrows its side padding to keep the text edge",
    )];
    const SETTINGS_SECTIONS: [SettingsSection; 15] = [
        SettingsSection::General,
        SettingsSection::Accounts,
        SettingsSection::Privacy,
        SettingsSection::Notifications,
        SettingsSection::Appearance,
        SettingsSection::Files,
        SettingsSection::Chats,
        SettingsSection::Calls,
        SettingsSection::Calendar,
        SettingsSection::CalendarAccounts,
        SettingsSection::Devices,
        SettingsSection::Agents,
        SettingsSection::Mcp,
        SettingsSection::Help,
        SettingsSection::About,
    ];
    const SIZES: [(f32, f32); 3] = [(640., 480.), (1280., 800.), (1920., 1080.)];
    const TOLERANCE: f32 = 0.5;
    const KNOWN_VIOLATIONS: &[&str] = &[];
    const ZOOM_STEP: f32 = 1.25;

    pub(crate) type Tag = (&'static str, Bounds<Pixels>);

    #[derive(Clone, Copy, Debug)]
    enum Edge {
        Top,
        Right,
        Bottom,
        Left,
    }

    struct InsetRule {
        panel: &'static str,
        content: &'static str,
        edges: &'static [Edge],
    }

    fn inset(panel: Bounds<Pixels>, content: Bounds<Pixels>, edge: Edge) -> f32 {
        f32::from(match edge {
            Edge::Top => content.top() - panel.top(),
            Edge::Right => panel.right() - content.right(),
            Edge::Bottom => panel.bottom() - content.bottom(),
            Edge::Left => content.left() - panel.left(),
        })
    }

    fn inset_violation(
        rule: &InsetRule,
        panel: Bounds<Pixels>,
        content: Bounds<Pixels>,
    ) -> Option<(String, String)> {
        let insets: Vec<(Edge, f32)> = rule
            .edges
            .iter()
            .map(|edge| (*edge, inset(panel, content, *edge)))
            .collect();
        let values = insets.iter().map(|(_, value)| *value);
        let spread = values.clone().fold(f32::MIN, f32::max) - values.fold(f32::MAX, f32::min);
        (spread > INSET_TOLERANCE).then(|| {
            (
                format!("{}:uneven-inset", rule.panel),
                format!(
                    "{} insets {} by {insets:?}, they must match",
                    rule.panel, rule.content
                ),
            )
        })
    }

    fn inset_violations(tags: &[Tag], rules: &[InsetRule]) -> Vec<(String, String)> {
        let bounds_of = |path: &str| {
            tags.iter()
                .find(|(tag, _)| *tag == path)
                .map(|(_, bounds)| *bounds)
        };
        rules
            .iter()
            .filter_map(
                |rule| match (bounds_of(rule.panel), bounds_of(rule.content)) {
                    (Some(panel), Some(content)) => inset_violation(rule, panel, content),
                    _ => None,
                },
            )
            .collect()
    }

    fn divider_violations(tags: &[Tag]) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for (path, bounds) in tags {
            let Some((parent, segment)) = path.rsplit_once('/') else {
                continue;
            };
            if !segment.starts_with(DIVIDER_SEGMENT) {
                continue;
            }
            let Some((_, panel)) = tags.iter().find(|(tag, _)| *tag == parent) else {
                found.push((
                    format!("{path}:no-panel"),
                    format!("{path} needs its panel {parent} tagged"),
                ));
                continue;
            };
            let thin = |length: Pixels| f32::from(length) <= DIVIDER_THICKNESS + TOLERANCE;
            let near = |first: Pixels, second: Pixels| f32::from(first - second).abs() <= TOLERANCE;
            let spans = if thin(bounds.size.height) {
                near(bounds.left(), panel.left()) && near(bounds.right(), panel.right())
            } else if thin(bounds.size.width) {
                near(bounds.top(), panel.top()) && near(bounds.bottom(), panel.bottom())
            } else {
                false
            };
            if !spans {
                found.push((
                    format!("{path}:short-divider"),
                    format!(
                        "{path} {} must be a {DIVIDER_THICKNESS} px line from edge to edge of {parent} {}",
                        describe(*bounds),
                        describe(*panel)
                    ),
                ));
            }
        }
        found
    }

    enum Screen {
        Tab(&'static str, Option<fn(&mut VisualTestContext)>),
        StatusMenu,
        Call,
        Prejoin,
        CallTranscript,
        CallPeople,
        CallMeetingInfo,
        CallShare,
        CallConsult,
    }

    fn parent_of(path: &str) -> Option<&str> {
        path.rsplit_once('/').map(|(parent, _)| parent)
    }

    fn contains(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
        let tolerance = px(TOLERANCE);
        inner.left() >= outer.left() - tolerance
            && inner.top() >= outer.top() - tolerance
            && inner.right() <= outer.right() + tolerance
            && inner.bottom() <= outer.bottom() + tolerance
    }

    fn overlaps(first: Bounds<Pixels>, second: Bounds<Pixels>) -> bool {
        let tolerance = px(TOLERANCE);
        first.left() < second.right() - tolerance
            && second.left() < first.right() - tolerance
            && first.top() < second.bottom() - tolerance
            && second.top() < first.bottom() - tolerance
    }

    fn describe(bounds: Bounds<Pixels>) -> String {
        format!(
            "[{:.1},{:.1} {:.1}x{:.1}]",
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height)
        )
    }

    const RAIL_TAG: &str = "shell/islands/rail";

    fn violations(
        tags: &[Tag],
        window: Bounds<Pixels>,
        expected: &[&str],
    ) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let bounds_of = |path: &str| {
            tags.iter()
                .find(|(tag, _)| *tag == path)
                .map(|(_, bounds)| *bounds)
        };
        // A narrow window folds the rail into the title bar's menu button.
        let folded = app_ui_kit::layout::rail_collapsed(f32::from(window.size.width));
        // The menu button's flyout lays the rail over the islands on purpose.
        use crate::views::shell::rail_flyout::RAIL_FLYOUT_TAG;
        let rail_floats = bounds_of(RAIL_FLYOUT_TAG).is_some();
        for &path in expected {
            let path = match path {
                RAIL_TAG if folded => crate::views::shell::rail_flyout::SHOW_APPS_TAG,
                path => path,
            };
            if bounds_of(path).is_none() {
                found.push((
                    format!("{path}:missing"),
                    format!("{path} was not rendered"),
                ));
            }
        }
        for (path, bounds) in tags {
            if !contains(window, *bounds) {
                found.push((
                    format!("{path}:outside-window"),
                    format!(
                        "{path} {} leaves the window {}",
                        describe(*bounds),
                        describe(window)
                    ),
                ));
            }
            if let Some(parent) =
                parent_of(path).and_then(|parent| bounds_of(parent).map(|bounds| (parent, bounds)))
            {
                if !contains(parent.1, *bounds) {
                    found.push((
                        format!("{path}:outside-parent"),
                        format!(
                            "{path} {} leaves {} {}",
                            describe(*bounds),
                            parent.0,
                            describe(parent.1)
                        ),
                    ));
                }
            }
            for (other, other_bounds) in tags {
                let overlays = |first: &str, second: &str| {
                    OVERLAY_PANELS.contains(&first) && OVERLAY_CHROME.contains(&second)
                };
                let siblings = path < other
                    && parent_of(path).is_some()
                    && parent_of(path) == parent_of(other)
                    && !overlays(path, other)
                    && !overlays(other, path)
                    && !(rail_floats
                        && [*path, *other]
                            .iter()
                            .any(|p| [RAIL_TAG, RAIL_FLYOUT_TAG].contains(p)));
                if siblings && overlaps(*bounds, *other_bounds) {
                    found.push((
                        format!("{path}:overlaps:{other}"),
                        format!(
                            "{path} {} overlaps {other} {}",
                            describe(*bounds),
                            describe(*other_bounds)
                        ),
                    ));
                }
            }
        }
        found.extend(divider_violations(tags));
        found
    }

    const SETTLE_FRAMES: usize = 2;
    const SETTLE_LIMIT: usize = 60;
    const SETTLE_STEP: Duration = Duration::from_millis(50);

    pub(crate) fn collect(
        visual: &mut VisualTestContext,
        awaited: Option<&'static str>,
    ) -> Vec<Tag> {
        let mut frames = 0;
        // The shell paints its controls underneath the startup splash. Their bounds
        // exist before the splash has finished fading and stopped intercepting input.
        while frames < SETTLE_FRAMES
            || visual.debug_bounds("shell/splash").is_some()
            || awaited.is_some_and(|path| visual.debug_bounds(path).is_none())
        {
            assert!(
                frames < SETTLE_LIMIT,
                "layout did not settle for {awaited:?} (startup splash present: {})",
                visual.debug_bounds("shell/splash").is_some()
            );
            visual.executor().advance_clock(SETTLE_STEP);
            std::thread::sleep(SETTLE_STEP);
            visual.run_until_parked();
            visual.update(|window, cx| window.render_frame(cx));
            frames += 1;
        }
        GUARDED
            .iter()
            .chain(CALL_GUARDED)
            .chain(CALLS_TAGS)
            .chain(CHAT_FILTER_TAGS)
            .chain(CHAT_FILTER_OPEN_TAGS)
            .chain(FIND_TAGS)
            .chain(PREJOIN_TAGS)
            .chain(SHARE_GUARDED)
            .chain(CONSULT_GUARDED)
            .chain([
                &ACTIVITY_PROPOSALS_TAG,
                &AGENTS_LIST,
                &CALENDAR,
                &CALENDAR_HEADER_TAG,
                &CALENDAR_FILTER_TAG,
                &CALENDAR_DAY_HEADERS_TAG,
                &CALENDAR_NEW_MEETING_TAG,
                &CALENDAR_PANE_TAG,
                &MINI_MONTH_TAG,
                &CALL_TRANSCRIPT,
                &MENU,
                &RECAP_TAB,
                &RECAP_REGION,
                &PEOPLE_PANEL,
                &MEETING_INFO_PANEL,
                &crate::views::shell::rail_flyout::SHOW_APPS_TAG,
                &crate::views::shell::rail_flyout::RAIL_FLYOUT_TAG,
            ])
            .chain(&AGENT_TAGS)
            .chain(SETTINGS_TAGS)
            .chain(MEMBERS_TAGS)
            .chain(EDGE_DIVIDERS)
            .filter_map(|path| visual.debug_bounds(path).map(|bounds| (*path, bounds)))
            .collect()
    }

    pub(crate) fn sharing_call() -> ActiveCall {
        let mut call = gallery_call();
        call.model
            .apply(CallUpdate::ScreenShare(Some("8:orgid:guard-1".to_owned())));
        call
    }

    pub(crate) fn gallery_call() -> ActiveCall {
        let (handle, _control) = call_channel();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Roster(
            (0..11)
                .map(|index| RosterEntry {
                    mri: format!("8:orgid:guard-{index}"),
                    display_name: format!("Guest {index}"),
                    muted: false,
                    in_lobby: false,
                    has_video: false,
                    sharing: false,
                    hand: None,
                    spotlight: None,
                    organizer: false,
                    ..Default::default()
                })
                .collect(),
        ));
        ActiveCall::new(1, model, handle.commands, None, handle.video)
    }

    pub(crate) fn consult_calls() -> (ActiveCall, ActiveCall) {
        let connected = |id: u64, name: &str, mri: &str| {
            let (handle, _control) = call_channel();
            let mut model = CallModel::people(name, &[(mri.to_owned(), name.to_owned())]);
            model.apply(CallUpdate::State(CallState::Connected {
                since: Instant::now(),
            }));
            ActiveCall::new(id, model, handle.commands, None, handle.video)
        };
        let held = connected(1, "Christopher Montgomery-Lindqvist", "8:orgid:guard-held");
        let mut consult = connected(2, "Jonas Ortega", "8:orgid:guard-consult");
        consult.consult = Some(ConsultCall::new(
            (
                "8:orgid:guard-consult".to_owned(),
                "Jonas Ortega".to_owned(),
            ),
            held.model.peer_name.clone(),
        ));
        (consult, held)
    }

    /// The meeting window the call controller opens once a call is set.
    pub(crate) fn call_window_context(visual: &mut VisualTestContext) -> VisualTestContext {
        for _ in 0..SETTLE_LIMIT {
            let main = visual.update(|window, _| window.window_handle());
            let candidates = visual.update(|_, cx| cx.windows());
            for handle in candidates.into_iter().filter(|handle| *handle != main) {
                let alive = visual.update(|_, cx| handle.update(cx, |_, _, _| ()).is_ok());
                if !alive {
                    continue;
                }
                let mut candidate = VisualTestContext::from_window(handle, visual);
                candidate.update(|window, cx| window.render_frame(cx));
                if candidate.debug_bounds(CALL_WINDOW_TAG).is_some() {
                    return candidate;
                }
            }
            visual.executor().advance_clock(SETTLE_STEP);
            std::thread::sleep(SETTLE_STEP);
            visual.run_until_parked();
        }
        panic!("the call window never opened");
    }

    pub(crate) fn mount(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<AppState>) {
        mount_with(cx, false)
    }

    pub(crate) fn mount_with(
        cx: &mut TestAppContext,
        agent_api: bool,
    ) -> (gpui_kit::AnyWindowHandle, Entity<AppState>) {
        mount_prepared(cx, agent_api, |_, _| {})
    }

    fn mount_prepared(
        cx: &mut TestAppContext,
        agent_api: bool,
        prepare: impl FnOnce(&Entity<AppState>, &mut App),
    ) -> (gpui_kit::AnyWindowHandle, Entity<AppState>) {
        cx.update(gpui_kit::init);
        if agent_api {
            // The demo's agent server answers from the network thread.
            cx.executor().allow_parking();
        }
        cx.update(|cx| {
            crate::theme::apply(cx);
            bind_keys(cx);
            let store = Store::open_in_memory().expect("in-memory store");
            demo::seed(&store);
            let store = Arc::new(store);
            let mode = Mode {
                demo: true,
                read_only: false,
                demo_sync: None,
                ..Default::default()
            };
            let state = cx.new(|_| AppState::new(store, mode));
            if agent_api {
                crate::agent_api::install(&state, cx);
            }
            install_globals(&state, UserInput::new(), cx);
            crate::agents::install(state.clone(), cx);
            demo::start_session(&state, cx);
            prepare(&state, cx);
            let shared_state = state.clone();
            let startup = Startup {
                switcher_query: None,
                composer_text: None,
                reply_to_last: false,
                launched_by_autostart: false,
            };
            let window = gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| AppShell::new(state, None, startup, window, cx))
            })
            .expect("open test window")
            .0;
            (window, shared_state)
        })
    }

    /// Starts with `saved` as the view of the last run and closes the window again. Returns the
    /// conversation the start opened and the view the close saved.
    fn reopen(cx: &mut TestAppContext, saved: &LastView) -> (Option<Selection>, Option<LastView>) {
        let (window, state) = mount_prepared(cx, false, |state, cx| {
            state.update(cx, |state, _| {
                // The demo session opens a chat on its own; a real start opens none.
                state.selection = None;
                reopen_view::save(&state.store, saved);
            })
        });
        cx.run_until_parked();
        let (selection, store) = state.read_with(cx, |state, _| {
            (state.selection.clone(), state.store.clone())
        });
        store.set_meta("ui.last_view", "").expect("clear the view");
        window
            .update(cx, |_, window, _| window.remove_window())
            .expect("close the window");
        cx.run_until_parked();
        (selection, reopen_view::load(&store))
    }

    /// A start hidden in the tray closes its window before the user saw it. The demo never starts
    /// hidden, so the wait is set by hand.
    #[gpui_kit::test]
    fn a_window_nobody_saw_leaves_the_last_view_to_the_next_one(cx: &mut TestAppContext) {
        let channel = "demo-channel-1-1";
        let saved = last_view("channels", channel, None);
        let (first, state) = mount(cx);
        cx.run_until_parked();
        let store = state.read_with(cx, |state, _| state.store.clone());
        reopen_view::save(&store, &saved);
        cx.update(|cx| cx.set_global(LastViewWaits));
        first
            .update(cx, |_, window, _| window.remove_window())
            .expect("close the window");
        cx.run_until_parked();
        assert_eq!(reopen_view::load(&store), Some(saved));

        state.update(cx, |state, _| state.selection = None);
        let shown = state.clone();
        cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| AppShell::new(shown, None, Startup::default(), window, cx))
            })
            .expect("open the window from the tray");
        });
        cx.run_until_parked();
        let selection = state.read_with(cx, |state, _| state.selection.clone());
        assert_eq!(selection, Some(Selection::Channel(channel.to_owned())));
    }

    fn last_view(tab: &str, conversation: &str, thread: Option<&str>) -> LastView {
        LastView {
            tab: tab.to_owned(),
            conversation_id: Some(conversation.to_owned()),
            thread_root_id: thread.map(str::to_owned),
        }
    }

    #[gpui_kit::test]
    fn the_start_reopens_the_last_channel_thread(cx: &mut TestAppContext) {
        let channel = "demo-channel-1-1";
        let root = {
            let store = Store::open_in_memory().expect("in-memory store");
            demo::seed(&store);
            let posts = store.messages(channel, None, 50).expect("demo posts");
            let root = posts.iter().find(|post| post.reply_to_id.is_none());
            root.expect("a demo post").message_id.clone()
        };
        let saved = last_view("channels", channel, Some(&root));
        let (selection, kept) = reopen(cx, &saved);
        assert_eq!(selection, Some(Selection::Channel(channel.to_owned())));
        assert_eq!(kept, Some(saved));
    }

    #[gpui_kit::test]
    fn a_restored_calendar_keeps_the_chat_behind_it_closed(cx: &mut TestAppContext) {
        let chat = {
            let store = Store::open_in_memory().expect("in-memory store");
            demo::seed(&store);
            store.sidebar().expect("demo sidebar").chats[0].id.clone()
        };
        let saved = last_view("calendar", &chat, None);
        let (selection, kept) = reopen(cx, &saved);
        assert_eq!(selection, None);
        assert_eq!(kept, Some(saved));
    }

    #[gpui_kit::test]
    fn a_change_of_view_is_saved_while_the_window_stays_open(cx: &mut TestAppContext) {
        let (_window, state) = mount(cx);
        cx.run_until_parked();
        let store = state.read_with(cx, |state, _| state.store.clone());
        let open = |cx: &mut TestAppContext, selection: Selection| {
            state.update(cx, |state, cx| state.select(selection, cx));
            cx.run_until_parked();
        };
        let saved = || reopen_view::load(&store).and_then(|view| view.conversation_id);
        open(cx, Selection::Chat("demo-chat-priya".to_owned()));
        open(cx, Selection::Channel("demo-channel-1-1".to_owned()));
        assert_ne!(saved().as_deref(), Some("demo-channel-1-1"));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(saved().as_deref(), Some("demo-channel-1-1"));
    }

    /// Activity shows the conversation, so a chat only kept behind the calendar must not open there.
    #[gpui_kit::test]
    fn leaving_a_restored_calendar_forgets_the_chat_nobody_opened(cx: &mut TestAppContext) {
        let saved = last_view("calendar", "demo-chat-priya", None);
        let (window, state) = mount_prepared(cx, false, |state, cx| {
            state.update(cx, |state, _| {
                state.selection = None;
                reopen_view::save(&state.store, &saved);
            })
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("ctrl-1");
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        let (selection, store) = state.read_with(&visual, |state, _| {
            (state.selection.clone(), state.store.clone())
        });
        assert_eq!(selection, None);
        let kept = reopen_view::load(&store).expect("saved view");
        assert_eq!(
            (kept.tab.as_str(), kept.conversation_id),
            ("activity", None)
        );
    }

    #[gpui_kit::test]
    fn back_and_forward_walk_the_visited_places(cx: &mut TestAppContext) {
        let (window, state) = mount(cx);
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let open = |visual: &mut VisualTestContext, selection: Selection| {
            state.update(visual, |state, cx| state.select(selection, cx));
            visual.run_until_parked();
        };
        let shown = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
            let store = state.read_with(visual, |state, _| state.store.clone());
            let view = reopen_view::load(&store).expect("saved view");
            (view.tab, view.conversation_id)
        };
        let chat = "demo-chat-priya";
        let channel = "demo-channel-1-1";
        open(&mut visual, Selection::Chat(chat.to_owned()));
        let at_chat = shown(&mut visual);
        open(&mut visual, Selection::Channel(channel.to_owned()));
        let at_channel = shown(&mut visual);
        assert_eq!(at_channel.1.as_deref(), Some(channel));
        visual.simulate_keystrokes("ctrl-4");
        assert_eq!(shown(&mut visual).0, "calendar");

        visual.dispatch_action(GoBack);
        assert_eq!(shown(&mut visual), at_channel);
        visual.dispatch_action(GoBack);
        assert_eq!(shown(&mut visual), at_chat);
        visual.dispatch_action(GoForward);
        assert_eq!(shown(&mut visual), at_channel);
        visual.dispatch_action(GoForward);
        assert_eq!(shown(&mut visual).0, "calendar");
        // A new place after going back drops the places ahead.
        visual.dispatch_action(GoBack);
        visual.run_until_parked();
        open(&mut visual, Selection::Chat(chat.to_owned()));
        visual.dispatch_action(GoForward);
        assert_eq!(shown(&mut visual).1.as_deref(), Some(chat));
        // Saved is not a place: Back closes it and stays on the chat.
        visual.simulate_keystrokes("ctrl-shift-4");
        visual.run_until_parked();
        assert!(state.read_with(&visual, |state, _| state.quick_view.is_some()));
        visual.dispatch_action(GoBack);
        visual.run_until_parked();
        assert!(state.read_with(&visual, |state, _| state.quick_view.is_none()));
        assert_eq!(shown(&mut visual).1.as_deref(), Some(chat));
        // Activity without an item opened is no place, as in the Teams web client: Calendar,
        // Activity, Calendar again, then Back returns to the chat, not to Activity.
        visual.simulate_keystrokes("ctrl-4");
        assert_eq!(shown(&mut visual).0, "calendar");
        visual.simulate_keystrokes("ctrl-1");
        assert_eq!(shown(&mut visual).0, "activity");
        visual.simulate_keystrokes("ctrl-4");
        assert_eq!(shown(&mut visual).0, "calendar");
        visual.dispatch_action(GoBack);
        let back = shown(&mut visual);
        assert_ne!(back.0, "activity");
        assert_eq!(back.1.as_deref(), Some(chat));
        // An item for another chat makes Activity a place, also when a later item opens the chat
        // Activity was entered with: Back returns to the other chat.
        let other = "demo-chat-jonas";
        visual.simulate_keystrokes("ctrl-1");
        assert_eq!(shown(&mut visual).0, "activity");
        open(&mut visual, Selection::Chat(other.to_owned()));
        let at_other = shown(&mut visual);
        assert_eq!(
            (at_other.0.as_str(), at_other.1.as_deref()),
            ("activity", Some(other))
        );
        open(&mut visual, Selection::Chat(chat.to_owned()));
        assert_eq!(shown(&mut visual).1.as_deref(), Some(chat));
        visual.dispatch_action(GoBack);
        assert_eq!(shown(&mut visual), at_other);
    }

    /// Teams does this on a Mac with Cmd+Shift+S.
    #[gpui_kit::test]
    fn one_key_accepts_a_ringing_call_and_starts_one_otherwise(cx: &mut TestAppContext) {
        use crate::views::{custom_keys, shortcuts::SHORTCUTS};

        // The demo call answers from its own thread.
        cx.executor().allow_parking();
        let (window, state) = mount(cx);
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let shortcut = |label| SHORTCUTS.iter().find(|entry| entry.label == label).unwrap();
        let accept = shortcut("Accept audio call");
        let start = shortcut("Start a video call in this chat");
        visual.update(|_, cx| custom_keys::assign(accept, Some("ctrl-alt-f9"), None, cx));
        visual.update(|_, cx| custom_keys::assign(start, Some("ctrl-alt-f9"), None, cx));
        assert_eq!(accept.current_keys().as_deref(), Some("ctrl-alt-f9"));

        state.update(&mut visual, |state, cx| {
            state.select(Selection::Chat("demo-chat-priya".to_owned()), cx)
        });
        visual.run_until_parked();
        let mut press = |ringing: bool, answering: bool| {
            state.update(&mut visual, |state, cx| {
                state.call = None;
                state.answering = answering;
                if ringing {
                    state.demo_incoming_ring(cx);
                }
            });
            visual.simulate_keystrokes("ctrl-alt-f9");
            state.read_with(&visual, |state, _| {
                state.call.as_ref().map(|call| call.model.title.clone())
            })
        };
        let nothing_rings = press(false, false);
        let while_answering = press(false, true);
        let accepted_and_pressed_again = [press(true, false), press(false, false)];
        // The caller gives up just before the key is pressed.
        state.update(&mut visual, |state, cx| {
            state.call = None;
            state.ring_ended = None;
            state.demo_incoming_ring(cx);
            state.decline_ringing_call(cx);
        });
        visual.simulate_keystrokes("ctrl-alt-f9");
        let after_the_ring = state.read_with(&visual, |state, _| state.call.is_some());
        visual.update(|_, cx| custom_keys::reset_all(None, cx));
        let caller = crate::call::demo::demo_ring().caller.display_name;
        assert_eq!(nothing_rings.as_deref(), Some("Priya Nair"));
        assert_eq!(
            while_answering, None,
            "it would end the call being answered"
        );
        assert_eq!(accepted_and_pressed_again, [Some(caller), None]);
        assert!(!after_the_ring);
    }

    #[gpui_kit::test]
    fn the_history_menu_goes_back_over_several_places(cx: &mut TestAppContext) {
        let (window, state) = mount(cx);
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let chats = ["demo-chat-priya", "demo-chat-jonas", "demo-chat-mara"];
        for chat in chats {
            state.update(&mut visual, |state, cx| {
                state.select(Selection::Chat(chat.to_owned()), cx)
            });
            visual.run_until_parked();
        }
        let shown = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            state.read_with(visual, |state, _| state.selection.clone())
        };
        let menu = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.debug_bounds("shell/title-bar/history-menu")
        };
        // On a Mac, Ctrl+H deletes a character while the message box has the focus.
        let keys = if cfg!(target_os = "macos") {
            "cmd-y"
        } else {
            "ctrl-h"
        };
        visual.simulate_keystrokes(keys);
        assert!(menu(&mut visual).is_some());
        visual.simulate_keystrokes(keys);
        assert!(menu(&mut visual).is_none(), "the same key closes it");
        visual.simulate_keystrokes(keys);
        assert!(menu(&mut visual).is_some());
        visual.simulate_keystrokes("down down enter");
        assert!(menu(&mut visual).is_none());
        assert_eq!(
            shown(&mut visual),
            Some(Selection::Chat(chats[0].to_owned()))
        );
        visual.dispatch_action(GoForward);
        assert_eq!(
            shown(&mut visual),
            Some(Selection::Chat(chats[1].to_owned()))
        );
        // Too narrow for the arrows: the list shows all the same.
        let hidden = (10..32).rev().any(|step| {
            visual.simulate_resize(size(px(step as f32 * 20.), px(700.)));
            visual.run_until_parked();
            visual.debug_bounds("shell/title-bar/back").is_none()
        });
        assert!(hidden);
        visual.simulate_keystrokes(keys);
        assert!(menu(&mut visual).is_some());
    }

    fn leaked(tag: String) -> &'static str {
        Box::leak(tag.into_boxed_str())
    }

    /// Walks down the whole list and up again. The ring has to lie on a row at every step.
    fn walk_the_list(visual: &mut VisualTestContext, state: &Entity<AppState>, steps: usize) {
        use crate::views::sidebar::{CHANNEL_ROW_TAG, TEAM_ROW_TAG, TEAMS_SECTION_ID};

        let mut tags: Vec<&'static str> = state.read_with(visual, |state, _| {
            let folders = (state.directory.folders.iter()).map(|folder| folder.id.clone());
            let teams = state.sidebar.teams.iter();
            let channels = teams.flat_map(|team| &team.channels);
            (state
                .sidebar
                .chats
                .iter()
                .map(|chat| chat_row_selector(&chat.id)))
            .chain(channels.map(|channel| channel_row_selector(&channel.id)))
            .chain(folders.map(|id| section_header_selector(&id)))
            .map(leaked)
            .collect()
        });
        tags.push(leaked(section_header_selector(TEAMS_SECTION_ID)));
        tags.extend([TEAM_ROW_TAG, CHANNEL_ROW_TAG]);
        let mut met = HashSet::new();
        for key in ["down", "up"] {
            for step in 0..steps {
                visual.simulate_keystrokes(key);
                visual.run_until_parked();
                let sidebar = visual.debug_bounds("shell/islands/sidebar").expect("list");
                let ring = visual.debug_bounds(LIST_CURSOR_TAG);
                let ring = ring.unwrap_or_else(|| panic!("no ring, {key} {step}"));
                assert!(contains(sidebar, ring), "{key} {step}: {ring:?}");
                for tag in tags.iter().copied() {
                    let Some(row) = visual.debug_bounds(tag) else {
                        continue;
                    };
                    let apart =
                        row.bottom() <= ring.top() + px(1.) || row.top() >= ring.bottom() - px(1.);
                    if !apart {
                        assert!(
                            (row.top() - ring.top()).abs() < px(1.)
                                && (row.bottom() - ring.bottom()).abs() < px(1.),
                            "{key} {step} {tag}: {row:?} {ring:?}"
                        );
                        met.insert(tag);
                    }
                }
            }
        }
        assert!(met.len() > 2, "{met:?}");
    }

    #[gpui_kit::test]
    fn keys_walk_the_chat_list_and_open_a_chat(cx: &mut TestAppContext) {
        let (window, state) = mount(cx);
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        // The start screen fades by the real clock and keeps the keys until then.
        collect(&mut visual, None);
        let mara = "demo-chat-mara";
        state.update(&mut visual, |state, cx| {
            state.select(Selection::Chat(mara.to_owned()), cx)
        });
        visual.run_until_parked();
        let ring = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.debug_bounds(LIST_CURSOR_TAG)
        };
        assert!(ring(&mut visual).is_none());
        visual.simulate_keystrokes("ctrl-l");
        let first = ring(&mut visual).expect("the open chat has the ring");
        let row = visual.debug_bounds(leaked(chat_row_selector(mara)));
        assert_eq!(row.map(|row| row.top()), Some(first.top()));

        visual.simulate_keystrokes("down");
        assert_ne!(ring(&mut visual), Some(first));
        let open = |visual: &VisualTestContext| {
            state.read_with(visual, |state, _| state.selection.clone())
        };
        assert_eq!(open(&visual), Some(Selection::Chat(mara.to_owned())));
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert_ne!(open(&visual), Some(Selection::Chat(mara.to_owned())));

        let closed =
            |visual: &VisualTestContext| state.read_with(visual, |state, _| state.collapsed.len());
        visual.simulate_keystrokes("alt-pagedown");
        let header = ring(&mut visual).expect("the next section has the ring");
        let before = closed(&visual);
        visual.simulate_keystrokes("enter");
        assert_eq!(ring(&mut visual), Some(header));
        assert_ne!(closed(&visual), before);
        visual.simulate_keystrokes("enter");
        assert_eq!(closed(&visual), before);
        visual.simulate_keystrokes("alt-pageup");
        assert_ne!(ring(&mut visual), Some(header));

        walk_the_list(&mut visual, &state, 60);
        visual.simulate_keystrokes("escape");
        assert!(ring(&mut visual).is_none());

        // The calls page has no list: its keys still work, and the list's do nothing.
        visual.simulate_keystrokes("ctrl-l ctrl-5");
        assert!(ring(&mut visual).is_none());
        let before = visual.update(|window, cx| window.focused(cx));
        visual.simulate_keystrokes("ctrl-l");
        visual.run_until_parked();
        assert!(visual.update(|window, cx| window.focused(cx)) == before);
        visual.simulate_keystrokes("ctrl-2 ctrl-l");
        assert!(ring(&mut visual).is_some());
        visual.simulate_keystrokes("enter");
        assert!(ring(&mut visual).is_none(), "the open chat takes the focus");
    }

    #[gpui_kit::test]
    fn keys_walk_the_teams(cx: &mut TestAppContext) {
        walk_the_teams(cx, false);
    }

    #[gpui_kit::test]
    fn keys_walk_chats_and_teams_in_one_list(cx: &mut TestAppContext) {
        walk_the_teams(cx, true);
    }

    fn walk_the_teams(cx: &mut TestAppContext, combined: bool) {
        let (window, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        state.update(&mut visual, |state, cx| {
            state.set_chat_section(ChatSection::CombinedView, combined, cx)
        });
        collect(&mut visual, None);
        visual.simulate_keystrokes(if combined { "ctrl-2" } else { "ctrl-3" });
        visual.run_until_parked();
        visual.simulate_keystrokes("ctrl-l");
        visual.run_until_parked();
        walk_the_list(&mut visual, &state, if combined { 45 } else { 18 });
    }

    #[gpui_kit::test]
    fn message_keys_do_nothing_behind_the_calendar(cx: &mut TestAppContext) {
        let (window, _) = mount(cx);
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("ctrl-4");
        visual.run_until_parked();
        for keys in ["ctrl-alt-r", "ctrl-m"] {
            let before = visual.update(|window, cx| window.focused(cx));
            visual.simulate_keystrokes(keys);
            visual.run_until_parked();
            let after = visual.update(|window, cx| window.focused(cx));
            assert!(before == after, "{keys}");
        }
    }

    /// Back that only closes a view on top: the arrow is on with nothing behind, and the channel
    /// thread below stays open with Forward kept.
    #[gpui_kit::test]
    fn back_closes_a_view_on_top_and_keeps_the_thread_below(cx: &mut TestAppContext) {
        let channel = "demo-channel-1-1";
        let root = {
            let store = Store::open_in_memory().expect("in-memory store");
            demo::seed(&store);
            let posts = store.messages(channel, None, 50).expect("demo posts");
            let root = posts.iter().find(|post| post.reply_to_id.is_none());
            root.expect("a demo post").message_id.clone()
        };
        let saved = last_view("channels", channel, Some(&root));
        let (window, state) = mount_prepared(cx, false, |state, cx| {
            state.update(cx, |state, _| {
                state.selection = None;
                reopen_view::save(&state.store, &saved);
            })
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(window, cx);
        let shown = |visual: &mut VisualTestContext| {
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
            let store = state.read_with(visual, |state, _| state.store.clone());
            reopen_view::load(&store).expect("saved view")
        };
        // The start reopened the thread; the saved view is written on the next change.
        assert_eq!(
            state.read_with(&visual, |state, _| state.selection.clone()),
            Some(Selection::Channel(channel.to_owned()))
        );

        // Nothing behind the thread: the Back arrow still closes Saved.
        visual.simulate_keystrokes("ctrl-4");
        visual.run_until_parked();
        let back = visual
            .debug_bounds("shell/title-bar/back")
            .expect("back arrow rendered");
        visual.simulate_click(back.center(), Default::default());
        visual.run_until_parked();
        assert!(state.read_with(&visual, |state, _| state.quick_view.is_none()));

        let chat = "demo-chat-priya";
        state.update(&mut visual, |state, cx| {
            state.select(Selection::Chat(chat.to_owned()), cx)
        });
        assert_eq!(shown(&mut visual).conversation_id.as_deref(), Some(chat));
        visual.dispatch_action(GoBack);
        visual.run_until_parked();
        assert_eq!(shown(&mut visual), saved);
        // Back closes a new chat and keeps the thread, with Forward still to the chat.
        state.update(&mut visual, |state, cx| state.start_new_chat(cx));
        visual.run_until_parked();
        visual.dispatch_action(GoBack);
        assert!(state.read_with(&visual, |state, _| !state.new_chat));
        assert_eq!(shown(&mut visual), saved);
        visual.dispatch_action(GoForward);
        assert_eq!(shown(&mut visual).conversation_id.as_deref(), Some(chat));
        // A new chat opened over Calendar: Back closes it and Calendar stays.
        visual.dispatch_action(OpenCalendar);
        assert_eq!(shown(&mut visual).tab, "calendar");
        state.update(&mut visual, |state, cx| state.start_new_chat(cx));
        visual.run_until_parked();
        visual.dispatch_action(GoBack);
        assert!(state.read_with(&visual, |state, _| !state.new_chat));
        assert_eq!(shown(&mut visual).tab, "calendar");
        // Forward with nowhere to go leaves the new chat open.
        state.update(&mut visual, |state, cx| state.start_new_chat(cx));
        visual.run_until_parked();
        visual.dispatch_action(GoForward);
        visual.run_until_parked();
        assert!(state.read_with(&visual, |state, _| state.new_chat));
        visual.dispatch_action(GoBack);
        assert_eq!(shown(&mut visual).tab, "calendar");
        // Forward over a new chat closes it and lands on the next place, Calendar.
        visual.dispatch_action(GoBack);
        assert_eq!(shown(&mut visual).conversation_id.as_deref(), Some(chat));
        state.update(&mut visual, |state, cx| state.start_new_chat(cx));
        visual.run_until_parked();
        visual.dispatch_action(GoForward);
        assert!(state.read_with(&visual, |state, _| !state.new_chat));
        assert_eq!(shown(&mut visual).tab, "calendar");
    }

    #[gpui_kit::test]
    fn a_chat_that_is_gone_leaves_the_default_start(cx: &mut TestAppContext) {
        let (selection, kept) = reopen(cx, &last_view("chats", "19:gone", None));
        assert_eq!(selection, None);
        let kept = kept.expect("saved view");
        assert_eq!((kept.tab.as_str(), kept.conversation_id), ("chats", None));
    }

    fn rectangle(left: f32, top: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        }
    }

    #[test]
    fn rules_flag_overlap_and_overflow() {
        let window = rectangle(0., 0., 100., 100.);
        let tags: Vec<Tag> = vec![
            ("shell", rectangle(0., 0., 100., 100.)),
            ("shell/islands", rectangle(0., 0., 100., 50.)),
            ("shell/islands/rail", rectangle(0., 0., 60., 50.)),
            ("shell/islands/sidebar", rectangle(50., 0., 60., 50.)),
        ];
        let keys: Vec<String> = violations(&tags, window, &["shell/status-bar"])
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let line_tags: Vec<Tag> = vec![
            ("panel", rectangle(0., 0., 100., 100.)),
            ("panel/divider", rectangle(0., 50., 100., 1.)),
            ("panel/divider-inset", rectangle(12., 60., 76., 1.)),
            ("panel/divider-side", rectangle(40., 0., 1., 100.)),
            ("panel/about", rectangle(12., 76., 76., 12.)),
            ("panel/footer", rectangle(12., 64., 76., 12.)),
        ];
        let line_keys: Vec<String> = divider_violations(&line_tags)
            .into_iter()
            .chain(inset_violations(
                &line_tags,
                &[
                    InsetRule {
                        panel: "panel",
                        content: "panel/about",
                        edges: &[Edge::Left, Edge::Right, Edge::Bottom],
                    },
                    InsetRule {
                        panel: "panel",
                        content: "panel/footer",
                        edges: &[Edge::Left, Edge::Bottom],
                    },
                ],
            ))
            .map(|(key, _)| key)
            .collect();
        assert_eq!(
            line_keys,
            ["panel/divider-inset:short-divider", "panel:uneven-inset"]
        );
        assert_eq!(
            keys,
            [
                "shell/status-bar:missing",
                "shell/islands/rail:overlaps:shell/islands/sidebar",
                "shell/islands/sidebar:outside-window",
                "shell/islands/sidebar:outside-parent",
            ]
        );
    }

    #[gpui_kit::test]
    fn no_element_overlaps_or_leaves_its_container(cx: &mut TestAppContext) {
        check_layout(cx, &SIZES, 1., KNOWN_VIOLATIONS);
    }

    #[gpui_kit::test]
    fn layout_holds_at_a_zoomed_step(cx: &mut TestAppContext) {
        let (width, height) = SIZES[1];
        let zoomed = [(width / ZOOM_STEP, height / ZOOM_STEP)];
        check_layout(cx, &zoomed, ZOOM_STEP, &[]);
    }

    fn check_layout(
        cx: &mut TestAppContext,
        sizes: &[(f32, f32)],
        zoom: f32,
        known_violations: &[&str],
    ) {
        let (handle, app) = mount(cx);
        let platform_scale = cx
            .update_window(handle, |_, window, _| window.scale_factor())
            .expect("test window");
        cx.simulate_window_scale_factor_change(handle, platform_scale * zoom);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut seen_known = HashSet::new();
        let mut unexpected = Vec::new();
        for &(width, height) in sizes {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            let screens = [
                Screen::Tab("chats", Some(|visual| visual.dispatch_action(OpenChatsTab))),
                Screen::Tab(
                    "chat-filter",
                    Some(|visual| {
                        visual.dispatch_action(OpenChatsTab);
                        visual.dispatch_action(OpenChatFilter);
                        visual.dispatch_action(FilterMutedChats);
                        visual.run_until_parked();
                        visual.simulate_input("zzz");
                    }),
                ),
                Screen::Tab(
                    "find",
                    Some(|visual| {
                        visual.dispatch_action(OpenChatsTab);
                        visual.dispatch_action(FindInChat);
                        visual.run_until_parked();
                        visual.simulate_input("access");
                    }),
                ),
                Screen::Tab(
                    "activity",
                    Some(|visual| visual.dispatch_action(OpenActivity)),
                ),
                Screen::Tab(
                    "channels",
                    Some(|visual| visual.dispatch_action(OpenChannelsTab)),
                ),
                Screen::Tab("saved", Some(|visual| visual.dispatch_action(OpenSaved))),
                Screen::Tab(
                    "calendar",
                    Some(|visual| visual.dispatch_action(OpenCalendar)),
                ),
                Screen::Tab("calls", Some(|visual| visual.dispatch_action(OpenCallsTab))),
                Screen::Tab("agents", Some(|visual| visual.dispatch_action(OpenAgents))),
                Screen::Prejoin,
                Screen::StatusMenu,
                Screen::Call,
                Screen::CallTranscript,
                Screen::CallPeople,
                Screen::CallMeetingInfo,
                Screen::CallShare,
                Screen::CallConsult,
            ];
            for screen in screens {
                let (screen_name, status_menu) = match screen {
                    Screen::Tab(name, open) => {
                        if let Some(open) = open {
                            open(&mut visual);
                        }
                        (name, false)
                    }
                    Screen::Call | Screen::CallPeople | Screen::CallMeetingInfo => {
                        let people_open = matches!(screen, Screen::CallPeople);
                        let meeting_info_open = matches!(screen, Screen::CallMeetingInfo);
                        visual.update(|_, cx| {
                            app.update(cx, |state, cx| {
                                let mut call = gallery_call();
                                call.people_open = people_open;
                                if meeting_info_open {
                                    call.meeting_info_open = true;
                                    call.meeting_info =
                                        crate::call::MeetingInfo::demo(chrono::Utc::now());
                                }
                                state.call = Some(call);
                                cx.notify();
                            })
                        });
                        (
                            if people_open {
                                "call-people"
                            } else if meeting_info_open {
                                "call-meeting-info"
                            } else {
                                "call"
                            },
                            false,
                        )
                    }
                    Screen::Prejoin => {
                        let state = visual.update(|_, cx| cx.global::<AppHandle>().0.clone());
                        visual.update(|_, cx| {
                            state.update(cx, |state, cx| state.join_meeting_link(PREJOIN_LINK, cx))
                        });
                        ("prejoin", false)
                    }
                    Screen::CallTranscript => {
                        visual.update(|window, cx| {
                            app.update(cx, |state, cx| {
                                let mut call = gallery_call();
                                call.model.apply(CallUpdate::Captions(CaptionState::On));
                                for index in 0..40 {
                                    call.model.note_caption(
                                        CaptionEntry {
                                            id: format!("guard-{index}"),
                                            id_source: calling::captions::CaptionIdSource::Utterance,
                                            user_id: "8:orgid:guard-0".into(),
                                            display_name: "Guest 0".into(),
                                            text: "A long guarded sentence that has to wrap inside the panel".into(),
                                            raw_text: None,
                                            is_final: Some(true),
                                        },
                                        Instant::now(),
                                    );
                                }
                                call.transcript_open = true;
                                state.call = Some(call);
                                let app_entity = cx.entity();
                                state.transcript_panel = Some(cx.new(|cx| TranscriptPanel::new(app_entity, window, cx)).into());
                                cx.notify();
                            })
                        });
                        ("call-transcript", false)
                    }
                    Screen::CallShare => {
                        visual.update(|_, cx| {
                            app.update(cx, |state, cx| {
                                state.call = Some(sharing_call());
                                cx.notify();
                            })
                        });
                        ("call-share", false)
                    }
                    Screen::CallConsult => {
                        visual.update(|_, cx| {
                            app.update(cx, |state, cx| {
                                let (consult, held) = consult_calls();
                                state.call = Some(consult);
                                state.held_call = Some(held);
                                cx.notify();
                            })
                        });
                        ("call-consult", false)
                    }
                    Screen::StatusMenu => {
                        let tags = collect(&mut visual, None);
                        let button = tags
                            .iter()
                            .find(|(path, _)| *path == OWN_STATUS)
                            .map(|(_, bounds)| *bounds)
                            .expect("own status button rendered");
                        visual.simulate_click(button.center(), Default::default());
                        ("status-menu", true)
                    }
                };
                let is_call = matches!(
                    screen_name,
                    "call"
                        | "call-people"
                        | "call-meeting-info"
                        | "call-transcript"
                        | "call-share"
                        | "call-consult"
                );
                let in_call_window = is_call || screen_name == "prejoin";
                let tags = if in_call_window {
                    let mut call_visual = call_window_context(&mut visual);
                    call_visual.simulate_resize(size(px(width), px(height)));
                    let mut tags = collect(&mut call_visual, None);
                    if screen_name == "call-share" {
                        call_visual.update(|_, cx| {
                            app.update(cx, |state, cx| state.zoom_share(ZoomStep::In, cx))
                        });
                        const ZOOM_CHIP: &str =
                            "shell/islands/main/call-stage/share-content/zoom-chip";
                        collect(&mut call_visual, Some(ZOOM_CHIP));
                        assert!(
                            call_visual.debug_bounds(ZOOM_CHIP).is_some(),
                            "manual zoom after stage sizing should show the zoom chip at {width}x{height}"
                        );
                        tags = collect(&mut call_visual, None);
                    }
                    tags
                } else {
                    collect(&mut visual, status_menu.then_some(MENU))
                };
                let mut expected = GUARDED.to_vec();
                if in_call_window {
                    expected = vec!["shell/islands/main"];
                }
                if is_call {
                    expected.extend(CALL_GUARDED);
                }
                if screen_name == "call-transcript" {
                    expected.push(CALL_TRANSCRIPT);
                }
                if screen_name == "call-people" {
                    expected.push(PEOPLE_PANEL);
                }
                if screen_name == "call-meeting-info" {
                    expected.push(MEETING_INFO_PANEL);
                }
                if screen_name == "call-share" {
                    expected.extend(SHARE_GUARDED);
                }
                if screen_name == "call-consult" {
                    expected.extend(CONSULT_GUARDED);
                }
                if status_menu {
                    expected.push(MENU);
                }
                match screen_name {
                    "chats" => expected.extend(CHAT_FILTER_TAGS),
                    "chat-filter" => {
                        expected.extend(CHAT_FILTER_TAGS);
                        expected.extend(CHAT_FILTER_OPEN_TAGS);
                    }
                    "find" => expected.extend(FIND_TAGS),
                    "calls" => {
                        expected.retain(|path| *path != "shell/islands/sidebar");
                        expected.extend(CALLS_TAGS);
                        if !crate::views::calls_page::shows_speed_dial(width) {
                            expected.retain(|path| *path != CALLS_SPEED_DIAL);
                        }
                    }
                    "agents" => expected.push(AGENTS_LIST),
                    "calendar" => {
                        expected.retain(|path| {
                            !matches!(*path, "shell/islands/sidebar" | "shell/islands/main")
                        });
                        expected.push(CALENDAR);
                        expected.extend([CALENDAR_HEADER_TAG, CALENDAR_DAY_HEADERS_TAG]);
                        expected.push(CALENDAR_FILTER_TAG);
                        // The calendar list pane hides on narrow windows.
                        if width >= crate::views::calendar_view::COMPACT_HEADER_WIDTH {
                            expected.extend([CALENDAR_PANE_TAG, MINI_MONTH_TAG]);
                        }
                    }
                    "prejoin" => expected.extend(PREJOIN_TAGS),
                    _ => {}
                }
                let mut found = violations(&tags, window, &expected);
                let bounds_of = |wanted: &str| {
                    tags.iter()
                        .find(|(path, _)| *path == wanted)
                        .map(|(_, bounds)| *bounds)
                };
                let first_island =
                    bounds_of("shell/islands/sidebar").or_else(|| bounds_of(CALENDAR));
                if let (Some(rail), Some(island)) = (bounds_of(RAIL_TAG), first_island) {
                    let gap =
                        f32::from(island.origin.x) - f32::from(rail.origin.x + rail.size.width);
                    if gap.abs() > 0.5 {
                        found.push((
                            "shell/islands/rail:gap".to_owned(),
                            format!("first island starts {gap} px after the rail, expected 0"),
                        ));
                    }
                }
                if screen_name == "calendar"
                    && let (Some(header), Some(button)) = (
                        bounds_of(CALENDAR_HEADER_TAG),
                        bounds_of(CALENDAR_NEW_MEETING_TAG),
                    )
                {
                    let overflow = f32::from(button.origin.x + button.size.width)
                        - f32::from(header.origin.x + header.size.width);
                    if overflow > TOLERANCE {
                        found.push((
                            CALENDAR_HEADER_TAG.to_owned(),
                            format!("header controls overflow by {overflow} px"),
                        ));
                    }
                }
                if status_menu {
                    let menu = tags
                        .iter()
                        .find(|(path, _)| *path == MENU)
                        .map(|(_, bounds)| *bounds);
                    let button = tags
                        .iter()
                        .find(|(path, _)| *path == OWN_STATUS)
                        .map(|(_, bounds)| *bounds);
                    if let (Some(menu), Some(button)) = (menu, button) {
                        if overlaps(menu, button) {
                            found.push((
                                format!("{MENU}:covers:{OWN_STATUS}"),
                                format!(
                                    "{MENU} {} covers {OWN_STATUS} {}",
                                    describe(menu),
                                    describe(button)
                                ),
                            ));
                        }
                    }
                    visual.simulate_keystrokes("escape");
                    visual.run_until_parked();
                }
                if is_call {
                    visual.update(|_, cx| {
                        app.update(cx, |state, cx| {
                            state.call = None;
                            state.held_call = None;
                            cx.notify();
                        })
                    });
                }
                if screen_name == "find" {
                    visual.dispatch_action(gpui_kit::component::input::Escape);
                    visual.run_until_parked();
                }
                if screen_name == "chat-filter" {
                    visual.dispatch_action(ClearChatFilters);
                    visual.dispatch_action(OpenChatFilter);
                    visual.run_until_parked();
                }
                if screen_name == "prejoin" {
                    let state = visual.update(|_, cx| cx.global::<AppHandle>().0.clone());
                    visual.update(|_, cx| {
                        state.update(cx, |state, cx| {
                            if let Some(pending) = &state.prejoin {
                                state.cancel_prejoin(pending.id, cx);
                            }
                        })
                    });
                }
                for (key, message) in found {
                    let full_key = format!("{screen_name}@{width}x{height}:{key}");
                    if known_violations.contains(&full_key.as_str()) {
                        seen_known.insert(full_key);
                    } else {
                        unexpected.push(format!("{full_key}: {message}"));
                    }
                }
            }
        }
        let stale: Vec<String> = known_violations
            .iter()
            .filter(|key| !seen_known.contains(**key))
            .map(|key| format!("stale known violation, remove it: {key}"))
            .collect();
        assert!(
            unexpected.is_empty() && stale.is_empty(),
            "{}",
            unexpected
                .into_iter()
                .chain(stale)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    #[gpui_kit::test]
    fn a_profile_contact_copies_on_click_and_selects_on_drag(cx: &mut TestAppContext) {
        const PERSON: &str = "profile-test";
        const PHONE: &str = "+49 30 5550100";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat("demo-chat-priya".to_owned()), cx)
            })
        });
        collect(&mut visual, None);
        let drag = |visual: &mut VisualTestContext,
                    from: gpui_kit::Point<Pixels>,
                    to: gpui_kit::Point<Pixels>| {
            visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Default::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
            collect(visual, None);
            visual.update(gpui_kit::base::TextSelection::selected_text)
        };
        let clipboard = |visual: &mut VisualTestContext| {
            visual.read_from_clipboard().and_then(|item| item.text())
        };
        let (from, to) = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .map(|bubble| {
                (
                    point(bubble.left() + px(14.), bubble.top() + px(18.)),
                    point(bubble.right() - px(4.), bubble.top() + px(18.)),
                )
            })
            .collect::<Vec<_>>()
            .into_iter()
            .find(|(from, to)| !drag(&mut visual, *from, *to).is_empty())
            .expect("a message selects");

        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                // `fetching` keeps the demo loader, which runs on its own thread, out of the test.
                let entry = state.profiles.entry(PERSON.to_owned()).or_default();
                entry.fetching = true;
                let mut profile = crate::demo_profiles::profile("demo-mara").unwrap();
                profile.email = None;
                profile.work_phones = vec![format!(" {PHONE} ")];
                entry.profile = Some(Arc::new(profile));
                state.open_profile_card(PERSON, point(px(600.), px(200.)), cx);
            })
        });
        visual.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        collect(&mut visual, None);
        let row = visual
            .debug_bounds("profile-contact-0")
            .expect("contact row rendered");

        // Right of the glyph, where the number starts.
        let start = point(row.left() + px(27.), row.center().y);
        let selected = drag(&mut visual, start, point(row.right() - px(5.), start.y));
        assert_eq!(selected, PHONE);
        assert_eq!(clipboard(&mut visual).as_deref(), Some("before"));

        visual.simulate_click(row.center(), Default::default());
        assert_eq!(clipboard(&mut visual).as_deref(), Some(PHONE));

        assert!(visual.debug_bounds("profile-contact-0").is_some());
        visual.simulate_keystrokes("escape");
        collect(&mut visual, None);
        assert!(visual.debug_bounds("profile-contact-0").is_none());
        assert!(!drag(&mut visual, from, to).is_empty(), "scope restored");
    }

    /// French writes "Conversation" where English writes "Chat".
    #[gpui_kit::test]
    fn the_buttons_of_a_person_card_stay_inside_it_in_every_language(cx: &mut TestAppContext) {
        const PERSON: &str = "demo-mara";
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    let entry = state.profiles.entry(PERSON.to_owned()).or_default();
                    entry.fetching = true;
                    let mut profile = crate::demo_profiles::profile(PERSON).unwrap();
                    profile.display_name = Some("Mara Lindqvist-Oyelaran de la Fuente".to_owned());
                    entry.profile = Some(Arc::new(profile));
                    state.open_profile_card(PERSON, point(px(600.), px(200.)), cx);
                })
            });
            collect(&mut visual, Some("profile-copy-email"));
            let card = row(&mut visual, "profile-card");
            for button in [
                "profile-follow-presence",
                "profile-email",
                "profile-copy-email",
                "profile-say-name",
                "profile-pronouns",
            ] {
                let button = row(&mut visual, button);
                assert!(
                    button.right() < card.right() && button.bottom() < card.bottom(),
                    "{locale}: {button:?} in {card:?}"
                );
            }
            visual.simulate_keystrokes("escape");
        }
    }

    /// The own card has one more button beside the name, and both dialogs hold long texts.
    #[gpui_kit::test]
    fn changing_the_own_name_details_fits_in_every_language(cx: &mut TestAppContext) {
        const ME: &str = crate::demo::DEMO_USER_ID;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            for (button, form, last) in [
                ("profile-pronouns", "pronouns-form", "pronouns-save"),
                (
                    "profile-record-name",
                    "recorded-name-form",
                    "recorded-name-save",
                ),
            ] {
                visual.update(|_, cx| {
                    app.update(cx, |state, cx| {
                        let entry = state.profiles.entry(ME.to_owned()).or_default();
                        entry.fetching = true;
                        entry.profile = crate::demo_profiles::profile(ME).map(Arc::new);
                        state.open_profile_card(ME, point(px(600.), px(200.)), cx);
                    })
                });
                collect(&mut visual, Some(button));
                let card = row(&mut visual, "profile-card");
                let place = row(&mut visual, button);
                assert!(
                    place.right() < card.right() && place.bottom() < card.bottom(),
                    "{locale}: {button} {place:?} in {card:?}"
                );
                visual.simulate_click(place.center(), Default::default());
                collect(&mut visual, Some(last));
                let form = row(&mut visual, form);
                let save = row(&mut visual, last);
                assert!(
                    form.bottom() <= save.top() && save.bottom() < px(800.),
                    "{locale}: {form:?} above {save:?}"
                );
                visual.simulate_keystrokes("escape");
                collect(&mut visual, None);
                assert!(visual.debug_bounds(last).is_none(), "{locale}: {last}");
            }
        }
    }

    #[gpui_kit::test]
    fn own_avatar_matches_the_teams_me_control(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(OWN_AVATAR_DISC));
        let disc = visual
            .debug_bounds(OWN_AVATAR_DISC)
            .expect("own avatar rendered");
        let bar = visual
            .debug_bounds("shell/title-bar")
            .expect("title bar rendered");
        assert_eq!(
            f32::from(disc.size.width),
            TITLE_AVATAR_SIZE,
            "{}",
            describe(disc)
        );
        assert_eq!(
            f32::from(disc.size.height),
            TITLE_AVATAR_SIZE,
            "{}",
            describe(disc)
        );
        let top = f32::from(disc.top() - bar.top());
        let bottom = f32::from(bar.bottom() - disc.bottom());
        assert!(
            (top - bottom).abs() <= 1.,
            "own avatar {} is not centered in the title bar {}",
            describe(disc),
            describe(bar)
        );
    }

    /// A running meeting has a wide Join button, and other languages have longer tabs.
    #[gpui_kit::test]
    fn the_tabs_of_a_channel_leave_its_title_whole(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::CHAT_HEADER_TITLE_TAG;
        let _lock = crate::i18n::locale_test_lock();
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for locale in ["en", "de", "fr"] {
            app_base::ui_locale::apply_locale(locale);
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.select(Selection::Channel("demo-channel-1-0".to_owned()), cx)
                })
            });
            let mut title_at = |width: f32| {
                visual.simulate_resize(size(px(width), px(800.)));
                collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
                let title = visual.debug_bounds(CHAT_HEADER_TITLE_TAG).unwrap();
                f32::from(title.size.width)
            };
            let whole = title_at(1920.);
            for width in [1120., 1240., 1300., 1400., 1600., 1240.] {
                let title = title_at(width);
                assert!(
                    title >= whole - TOLERANCE,
                    "{locale} at {width} px: the title has {title} of {whole} px"
                );
            }
        }
        app_base::ui_locale::apply_locale("en");
    }

    #[gpui_kit::test]
    fn a_chat_header_keeps_its_title_and_buttons_at_every_width(cx: &mut TestAppContext) {
        use crate::views::conversation::HEADER_TITLE_MIN_WIDTH;
        use crate::views::conversation::chat_header_actions::{
            CHAT_HEADER_FIND_TAG, CHAT_HEADER_MORE_TAG, CHAT_HEADER_TITLE_TAG,
        };
        // From where the chat list still shows to wide enough for every button.
        const WIDTHS: [f32; 14] = [
            900., 950., 1000., 1050., 1100., 1150., 1200., 1250., 1300., 1350., 1400., 1600.,
            1920., 1000.,
        ];
        const FULL_FROM: f32 = 1600.;
        const HEADER_PADDING: f32 = 20.;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for chat in [MEMBERS_CHAT, REACTION_CHAT] {
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.select(Selection::Chat(chat.to_owned()), cx)
                })
            });
            for width in WIDTHS {
                visual.simulate_resize(size(px(width), px(800.)));
                collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
                let at = format!("{chat} at {width} px");
                let main = visual
                    .debug_bounds("shell/islands/main")
                    .expect("main island");
                let title = visual
                    .debug_bounds(CHAT_HEADER_TITLE_TAG)
                    .expect("chat header title");
                let more = visual
                    .debug_bounds(CHAT_HEADER_MORE_TAG)
                    .expect("chat header More button");
                assert!(
                    f32::from(title.size.width) >= HEADER_TITLE_MIN_WIDTH,
                    "{at}: the title is squeezed to {}",
                    describe(title)
                );
                assert!(
                    (f32::from(main.right() - more.right()) - HEADER_PADDING).abs() < TOLERANCE,
                    "{at}: More {} is not {HEADER_PADDING} px inside the conversation {}",
                    describe(more),
                    describe(main)
                );
                if let Some(rename) = visual.debug_bounds(GROUP_NAME_BUTTON) {
                    assert!(
                        contains(title, rename),
                        "{at}: the rename button {} is cut by the title {}",
                        describe(rename),
                        describe(title)
                    );
                }
                if width >= FULL_FROM {
                    assert!(
                        visual.debug_bounds(CHAT_HEADER_FIND_TAG).is_some(),
                        "{at}: the header folded although every button fits"
                    );
                }
            }
        }
    }

    /// At 640 px, or 800 px where the "Write with Copilot" button shows, in every language.
    #[gpui_kit::test]
    fn rows_of_a_narrow_chat_end_inside_it(cx: &mut TestAppContext) {
        use crate::agents::{
            DONE_RUN_DISMISS_TAG, FAILED_RUN_DISMISS_TAG, FAILED_RUN_TAG, RUN_CHIP_TAG,
        };
        use crate::views::composer::rewrite::{
            ADJUST_CHIP_TAG, ADJUST_MENU_TAG, REWRITE_BUTTON_TAG, REWRITE_CLOSE_TAG,
        };
        const NARROW: f32 = 640.;
        const COPILOT: f32 = 800.;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let chat = Selection::Chat(PROPOSAL_CHAT.to_owned());
        visual.update(|_, cx| app.update(cx, |state, cx| state.select(chat.clone(), cx)));
        // The button "Open session" shows by default on Windows only.
        let set_open_session = |visual: &mut VisualTestContext, command: &str| {
            visual.update(|_, cx| {
                let runs = cx.global::<crate::agents::AgentRunsHandle>().0.clone();
                runs.update(cx, |runs, cx| {
                    runs.update_settings(
                        |settings| settings.agents[0].open_session_command = command.into(),
                        cx,
                    )
                });
            });
        };
        set_open_session(&mut visual, "");
        collect(&mut visual, None);
        let failed = visual.debug_bounds(FAILED_RUN_TAG).expect("the failed run");
        let dismiss = visual.debug_bounds(FAILED_RUN_DISMISS_TAG).expect("its x");
        assert_eq!(failed.center().y, dismiss.center().y, "one line");
        set_open_session(&mut visual, "open {session_id}");
        let show = |visual: &mut VisualTestContext, selection: Selection, width: f32| {
            visual.simulate_resize(size(px(width), px(800.)));
            visual.update(|_, cx| app.update(cx, |state, cx| state.select(selection, cx)));
        };
        let ends_inside = |visual: &mut VisualTestContext, tag: &'static str, locale: &str| {
            collect(visual, Some(tag));
            let main = visual.debug_bounds("shell/islands/main").expect("main");
            let row = visual.debug_bounds(tag).expect("the row");
            assert!(
                row.right() <= main.right(),
                "{locale}: {tag} {} ends outside {}",
                describe(row),
                describe(main)
            );
            row
        };
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            show(
                &mut visual,
                Selection::Channel("demo-channel-1-2".to_owned()),
                NARROW,
            );
            ends_inside(&mut visual, THREAD_FOOTER_TAG, locale);
            show(
                &mut visual,
                Selection::Chat("demo-chat-atlas".to_owned()),
                NARROW,
            );
            // The chat opens at its first unread message, below the message with the thread.
            visual.simulate_resize(size(px(NARROW), px(1600.)));
            ends_inside(&mut visual, THREAD_FOOTER_TAG, locale);
            show(&mut visual, chat.clone(), NARROW);
            for tag in [DONE_RUN_DISMISS_TAG, FAILED_RUN_DISMISS_TAG, RUN_CHIP_TAG] {
                ends_inside(&mut visual, tag, locale);
            }
            let failed = ends_inside(&mut visual, FAILED_RUN_TAG, locale);
            let dismiss = ends_inside(&mut visual, FAILED_RUN_DISMISS_TAG, locale);
            let below = failed.bottom() - dismiss.bottom();
            assert!(below < px(8.), "{locale}: {below:?} left empty below");

            show(&mut visual, chat.clone(), COPILOT);
            let button = ends_inside(&mut visual, REWRITE_BUTTON_TAG, locale);
            visual.simulate_click(button.center(), Default::default());
            let adjust = ends_inside(&mut visual, ADJUST_CHIP_TAG, locale);
            let close = ends_inside(&mut visual, REWRITE_CLOSE_TAG, locale);
            assert!(!adjust.intersects(&close), "{locale}");
            visual.simulate_click(adjust.center(), Default::default());
            let menu = ends_inside(&mut visual, ADJUST_MENU_TAG, locale);
            assert!(menu.bottom() <= adjust.top(), "{locale}");
            for open in [true, false] {
                visual.simulate_keystrokes("escape");
                collect(&mut visual, None);
                assert!(visual.debug_bounds(ADJUST_MENU_TAG).is_none(), "{locale}");
                let row = visual.debug_bounds(REWRITE_CLOSE_TAG);
                assert_eq!(row.is_some(), open, "{locale}");
            }
        }
    }

    /// Opens a channel, or the conversation of `(post, reply)` in it.
    fn show_channel(
        app: &Entity<AppState>,
        channel: &str,
        conversation: Option<(&str, &str)>,
        visual: &mut VisualTestContext,
    ) {
        let selection = Selection::Channel(channel.to_owned());
        visual.update(|_, cx| {
            app.update(cx, |state, cx| match conversation {
                None => state.select(selection, cx),
                Some((root, reply)) => state.jump_to(
                    crate::app_state::MessageJump {
                        selection,
                        message_id: reply.to_owned(),
                        root_message_id: Some(root.to_owned()),
                    },
                    cx,
                ),
            })
        });
        visual.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_narrow_channel_header_gives_up_only_what_does_not_fit(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHANNEL_HEADER_MORE_TAG, CHAT_HEADER_TITLE_TAG,
        };
        use gpui_kit::test::TestWindowExt as _;
        const MENU_ROWS_SCANNED: usize = 12;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        app_base::ui_locale::apply_locale("de");
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(640.), px(800.)));
        let mut title_left = |channel, conversation| {
            show_channel(&app, channel, conversation, &mut visual);
            collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
            let main = visual.debug_bounds("shell/islands/main").expect("main");
            let title = visual.debug_bounds(CHAT_HEADER_TITLE_TAG).expect("title");
            f32::from(title.left() - main.left())
        };
        // Beside the picture, and at the padding when the buttons of a meeting take its room.
        assert_eq!(title_left("demo-channel-1-2", None), 68.);
        assert_eq!(title_left("demo-channel-1-1", None), 20.);

        // The conversation of a post fills the view in a Posts channel. A Threads channel shows it
        // in the pane, with its own header, and leaves the channel header as it was.
        title_left("demo-channel-1-1", Some(("t1", "t1r1")));
        assert!(visual.debug_bounds(CHANNEL_DETAILS_BUTTON).is_none());
        visual.update(|window, cx| window.click(CHANNEL_HEADER_MORE_TAG, cx));
        visual.run_until_parked();
        let details = crate::i18n::tr("conversation.details.open_channel");
        visual.update(|window, cx| {
            window.render_frame(cx);
            let menu = window.within("popup-menu");
            let mut rows = (0..MENU_ROWS_SCANNED).filter_map(|index| menu.try_find(index));
            assert!(rows.any(|row| row.label() == Some(details.as_str())));
        });
    }

    fn header_name_width(name: String, window: &gpui_kit::Window) -> f32 {
        use app_ui_kit::channel_tabs::TITLE_TEXT_SIZE;
        let mut style = window.text_style();
        style.font_weight = gpui_kit::FontWeight::SEMIBOLD;
        let run = style.to_run(name.len());
        let line = window
            .text_system()
            .shape_line(name.into(), px(TITLE_TEXT_SIZE), &[run], None);
        f32::from(line.width)
    }

    #[gpui_kit::test]
    fn a_channel_header_keeps_its_name_beside_the_tabs(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHANNEL_HEADER_MORE_TAG, CHAT_HEADER_TITLE_TAG,
        };
        use crate::views::conversation::{BACK_TO_CHANNEL_TAG, HEADER_TITLE_MIN_WIDTH};
        const HEADER_PADDING: f32 = 20.;
        // "General" with a meeting, "Incidents" with many tabs, and a conversation in both.
        let places = [
            ("demo-channel-1-1", "General", None),
            ("demo-channel-1-1", "General", Some(("t1", "t1r1"))),
            ("demo-channel-1-2", "Incidents", None),
            ("demo-channel-1-2", "Incidents", Some(("i1", "i1r1"))),
            // Shared with another organization, so it carries both marks.
            ("demo-channel-shared", "Partner projects", None),
        ];
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            for (channel, name, conversation) in places {
                show_channel(&app, channel, conversation, &mut visual);
                let shown_name = app.read_with(&visual, |state, _| state.channel_name(channel));
                let whole = visual
                    .update(|window, _| {
                        header_name_width(shown_name.unwrap_or_else(|| name.to_owned()), window)
                    })
                    .min(HEADER_TITLE_MIN_WIDTH);
                let mut title_width = |width: f32| {
                    visual.simulate_resize(size(px(width), px(800.)));
                    collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
                    let main = visual.debug_bounds("shell/islands/main").expect("main");
                    let more = visual.debug_bounds(CHANNEL_HEADER_MORE_TAG).expect("More");
                    let after_more = if gpui_kit::mirrored() {
                        more.left() - main.left()
                    } else {
                        main.right() - more.right()
                    };
                    assert!(
                        (f32::from(after_more) - HEADER_PADDING).abs() < TOLERANCE,
                        "{locale} {channel} {conversation:?} at {width} px: More {} in {}",
                        describe(more),
                        describe(main)
                    );
                    let back = visual.debug_bounds(BACK_TO_CHANNEL_TAG);
                    // Only a Posts channel opens a conversation over its posts.
                    let over_the_posts = conversation.is_some() && channel != "demo-channel-1-2";
                    assert_eq!(back.is_some(), over_the_posts, "{channel}");
                    let title = visual.debug_bounds(CHAT_HEADER_TITLE_TAG).expect("title");
                    f32::from(title.size.width)
                };
                for width in [640., 760., 880., 1000.] {
                    let shown = title_width(width);
                    assert!(
                        shown >= whole - TOLERANCE,
                        "{locale} {channel} {conversation:?} at {width} px: the name has {shown} of {whole} px"
                    );
                }
            }
        }
    }

    #[gpui_kit::test]
    fn a_meeting_chat_keeps_its_name_beside_recap_and_added_tabs(cx: &mut TestAppContext) {
        use crate::views::conversation::HEADER_TITLE_MIN_WIDTH;
        use crate::views::conversation::chat_header_actions::CHAT_HEADER_TITLE_TAG;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, _| {
                let tabs = state.chat_tabs[MEMBERS_CHAT].clone();
                state.chat_tabs.insert(RECAP_MEETING_CHAT.to_owned(), tabs);
            })
        });
        let whole = visual
            .update(|window, _| header_name_width("Daily standup".to_owned(), window))
            .min(HEADER_TITLE_MIN_WIDTH);
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            for width in [1400., 1040., 1010., 980., 950., 900.] {
                visual.simulate_resize(size(px(width), px(800.)));
                // Coming from a group, whose title has a rename button.
                for chat in [MEMBERS_CHAT, RECAP_MEETING_CHAT] {
                    let selection = Selection::Chat(chat.to_owned());
                    visual.update(|_, cx| app.update(cx, |state, cx| state.select(selection, cx)));
                    visual.run_until_parked();
                }
                collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
                let title = visual.debug_bounds(CHAT_HEADER_TITLE_TAG).expect("title");
                assert!(
                    f32::from(title.size.width) >= whole - TOLERANCE,
                    "{locale} at {width} px: the name has {} of {whole} px",
                    title.size.width
                );
            }
        }
    }

    #[gpui_kit::test]
    fn an_idle_chat_with_tabs_below_its_title_stops_drawing(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHAT_HEADER_FIND_TAG, CHAT_HEADER_TITLE_TAG,
        };
        use app_ui_kit::channel_tabs::CHAT_SHARED_TAB_TAG;
        const IDLE_CHAT: &str = "demo-chat-jonas";
        const FRAMES: usize = 20;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        // Wide enough for every button, too narrow for the tabs beside the title.
        visual.simulate_resize(size(px(930.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(IDLE_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
        let mut asked_for = Vec::new();
        for _ in 0..FRAMES {
            // An animation that is about to end goes by the real clock.
            std::thread::sleep(SETTLE_STEP);
            asked_for.push(visual.update(|window, cx| window.simulate_next_frame(cx)));
            visual.run_until_parked();
        }
        let title = visual.debug_bounds(CHAT_HEADER_TITLE_TAG).expect("title");
        let tab = visual.debug_bounds(CHAT_SHARED_TAB_TAG).expect("tab");
        assert!(tab.top() > title.bottom(), "the tabs are beside the title");
        assert!(
            visual.debug_bounds(CHAT_HEADER_FIND_TAG).is_some(),
            "the buttons are folded"
        );
        assert_eq!(
            asked_for.last(),
            Some(&0),
            "frames asked for: {asked_for:?}"
        );
    }

    #[gpui_kit::test]
    fn a_folded_chat_header_opens_again_in_a_shorter_language(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHAT_HEADER_FIND_TAG, CHAT_HEADER_TITLE_TAG,
        };
        const WIDE: f32 = 1600.;
        const STEP: f32 = 20.;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        let mut shows_every_button = |locale: &str, width: f32| {
            app_base::ui_locale::apply_locale(locale);
            visual.simulate_resize(size(px(width), px(800.)));
            collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
            visual.debug_bounds(CHAT_HEADER_FIND_TAG).is_some()
        };
        // The narrowest window that still shows every button in English.
        let mut fits = WIDE;
        while shows_every_button("en", fits - STEP) {
            fits -= STEP;
        }
        assert!(shows_every_button("de", WIDE));
        assert!(!shows_every_button("de", fits));
        assert!(shows_every_button("en", fits));
    }

    #[gpui_kit::test]
    fn a_chat_header_without_copilot_gives_its_room_back(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHAT_HEADER_COPILOT_TAG, CHAT_HEADER_FIND_TAG, CHAT_HEADER_MORE_TAG,
            CHAT_HEADER_TITLE_TAG,
        };
        const HEADER_PADDING: f32 = 20.;
        const WIDE: f32 = 1600.;
        const STEP: f32 = 20.;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.mode.demo = false;
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        let mut draw = |licensed: bool, width: f32| {
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.copilot_licence = Some(licensed);
                    state.changed(cx);
                })
            });
            visual.simulate_resize(size(px(width), px(800.)));
            collect(&mut visual, Some(CHAT_HEADER_TITLE_TAG));
            let main = visual.debug_bounds("shell/islands/main").expect("main");
            let more = visual.debug_bounds(CHAT_HEADER_MORE_TAG).expect("More");
            assert!(
                (f32::from(main.right() - more.right()) - HEADER_PADDING).abs() < TOLERANCE,
                "licensed {licensed} at {width} px: More {} in {}",
                describe(more),
                describe(main)
            );
            let copilot = visual.debug_bounds(CHAT_HEADER_COPILOT_TAG);
            let find = visual.debug_bounds(CHAT_HEADER_FIND_TAG);
            assert_eq!(
                copilot.is_some(),
                licensed && find.is_some(),
                "licensed {licensed} at {width} px"
            );
            find.is_some()
        };

        // The narrowest window that still shows every button of a licensed account.
        let mut fits = WIDE;
        while draw(true, fits - STEP) {
            fits -= STEP;
        }
        assert!(!draw(true, fits - STEP));
        assert!(
            draw(false, fits - STEP),
            "the header stays folded at {} px although the button is gone",
            fits - STEP
        );
        assert!(!draw(true, fits - STEP));
    }

    #[gpui_kit::test]
    fn a_narrow_composer_puts_its_actions_below_a_full_width_input(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        // Narrow enough that the conversation is tight even with the rail folded away.
        visual.simulate_resize(size(px(700.), px(700.)));
        collect(&mut visual, Some(COMPOSER_STACKED_ACTIONS_TAG));
        let bounds_of = |visual: &mut VisualTestContext, path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} missing"))
        };
        let card = bounds_of(&mut visual, COMPOSER_BOX_TAG);
        let input = bounds_of(&mut visual, COMPOSER_INPUT_TAG);
        let stacked = bounds_of(&mut visual, COMPOSER_STACKED_ACTIONS_TAG);
        let send = bounds_of(&mut visual, COMPOSER_SEND_TAG);
        assert!(
            input.bottom() <= stacked.top(),
            "actions {} not below input {}",
            describe(stacked),
            describe(input)
        );
        assert!(
            contains(card, stacked) && contains(stacked, send),
            "send {} outside {}",
            describe(send),
            describe(stacked)
        );
        let side = f32::from(card.right() - send.right());
        let bottom = f32::from(card.bottom() - send.bottom());
        assert!(
            (side - bottom).abs() < TOLERANCE,
            "send insets: side {side}, bottom {bottom}"
        );
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(COMPOSER_SEND_TAG));
        assert!(
            visual.debug_bounds(COMPOSER_STACKED_ACTIONS_TAG).is_none(),
            "wide composer stacked"
        );
    }

    #[gpui_kit::test]
    fn wrapped_draft_uses_full_width_then_returns_to_inline(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(COMPOSER_INPUT_TAG));
        for _ in 0..SETTLE_LIMIT {
            if visual.debug_bounds("shell/splash").is_none() {
                break;
            }
            collect(&mut visual, None);
        }
        assert!(
            visual.debug_bounds("shell/splash").is_none(),
            "startup splash still blocks the composer"
        );
        let compact = visual.debug_bounds(COMPOSER_INPUT_TAG).unwrap();
        visual.simulate_click(compact.center(), Default::default());
        // Stop at the first soft wrap. The draft still fits on one line in the
        // wider input, which is the boundary at which using its height would flap.
        for _ in 0..100 {
            visual.simulate_input("sample ");
            visual.update(|window, cx| window.render_frame(cx));
            visual.run_until_parked();
            if visual.debug_bounds(COMPOSER_STACKED_ACTIONS_TAG).is_some() {
                break;
            }
        }
        collect(&mut visual, Some(COMPOSER_STACKED_ACTIONS_TAG));
        let expanded = visual.debug_bounds(COMPOSER_INPUT_TAG).unwrap();
        let actions = visual.debug_bounds(COMPOSER_ACTIONS_TAG).unwrap();
        assert!(expanded.size.width > compact.size.width);
        assert!(expanded.bottom() <= actions.top());
        assert_eq!(expanded.size.height, compact.size.height);
        for _ in 0..4 {
            visual.update(|window, cx| window.render_frame(cx));
            assert!(visual.debug_bounds(COMPOSER_STACKED_ACTIONS_TAG).is_some());
        }
        visual.simulate_resize(size(px(1560.), px(800.)));
        collect(&mut visual, Some(COMPOSER_SEND_TAG));
        assert!(visual.debug_bounds(COMPOSER_STACKED_ACTIONS_TAG).is_none());
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(COMPOSER_STACKED_ACTIONS_TAG));

        visual.simulate_input(&"More release notes. ".repeat(12));
        collect(&mut visual, Some(COMPOSER_STACKED_ACTIONS_TAG));
        assert!(visual.debug_bounds(COMPOSER_INPUT_TAG).unwrap().size.height > compact.size.height);

        visual.simulate_keystrokes("secondary-a backspace");
        visual.simulate_input("Thanks");
        collect(&mut visual, Some(COMPOSER_SEND_TAG));
        assert!(visual.debug_bounds(COMPOSER_STACKED_ACTIONS_TAG).is_none());
        assert_eq!(
            visual.debug_bounds(COMPOSER_INPUT_TAG).unwrap().size.width,
            compact.size.width
        );
    }

    const TITLE_SEARCH: &str = "shell/title-bar/search";
    const TITLE_NEIGHBOURS: &[&str] = &[
        "shell/title-bar/leading",
        "shell/title-bar/navigation",
        "shell/title-bar/mode-pill",
        "shell/title-bar/trailing",
        "shell/title-bar/update",
        OWN_STATUS,
    ];
    const TITLE_SEARCH_SIZES: [(f32, f32, bool); 3] = [
        (1920., 1080., true),
        (1280., 800., true),
        (640., 480., false),
    ];

    #[gpui_kit::test]
    fn title_search_is_centered_on_the_window(cx: &mut TestAppContext) {
        // The update button's label sets how much room the search has, so the language is fixed.
        let _locale = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let shell = visual.update(|window, cx| {
            window
                .root::<gpui_kit::base::Root>()
                .flatten()
                .and_then(|root| root.read(cx).view().clone().downcast::<AppShell>().ok())
                .expect("app shell is the root view")
        });
        visual.update(|_, cx| {
            shell.update(cx, |shell, cx| {
                shell.set_update_status(crate::updater::UpdateStatus::Ready, cx)
            })
        });
        let mut found = Vec::new();
        for (width, height, centered) in TITLE_SEARCH_SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            collect(&mut visual, Some(TITLE_SEARCH));
            let search = visual
                .debug_bounds(TITLE_SEARCH)
                .expect("title search rendered");
            let search_center = f32::from(search.center().x);
            eprintln!(
                "title search @{width}x{height}: {} center {search_center:.1}, window center {:.1}",
                describe(search),
                width / 2.
            );
            if centered && (search_center - width / 2.).abs() > 1. {
                found.push(format!(
                    "@{width}x{height}: search center {search_center:.1} is not the window center {:.1}",
                    width / 2.
                ));
            }
            if !contains(rectangle(0., 0., width, height), search) {
                found.push(format!(
                    "@{width}x{height}: search {} leaves the window",
                    describe(search)
                ));
            }
            // A narrow title bar may hide the arrows so the search keeps its room.
            let arrows = visual.debug_bounds("shell/title-bar/navigation");
            if centered && arrows.is_none() {
                found.push(format!(
                    "@{width}x{height}: back and forward were not rendered"
                ));
            }
            if let Some(arrows) = arrows {
                let leading = visual
                    .debug_bounds("shell/title-bar/leading")
                    .expect("leading rendered");
                if overlaps(arrows, leading) {
                    found.push(format!(
                        "@{width}x{height}: arrows {} overlap the leading items {}",
                        describe(arrows),
                        describe(leading)
                    ));
                }
                // Teams puts Back and Forward right before the search field.
                let arrows_to_search = f32::from(search.left() - arrows.right());
                if !(0. ..=12.).contains(&arrows_to_search) {
                    found.push(format!(
                        "@{width}x{height}: arrows end {arrows_to_search:.1} px before the search"
                    ));
                }
            }
            for neighbour in TITLE_NEIGHBOURS {
                match visual.debug_bounds(neighbour) {
                    // Checked above: a narrow title bar may hide the arrows.
                    None if *neighbour == "shell/title-bar/navigation" => {}
                    None => found.push(format!("@{width}x{height}: {neighbour} was not rendered")),
                    Some(bounds) if overlaps(search, bounds) => found.push(format!(
                        "@{width}x{height}: search {} overlaps {neighbour} {}",
                        describe(search),
                        describe(bounds)
                    )),
                    Some(_) => {}
                }
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[gpui_kit::test]
    fn the_update_pill_sits_on_the_title_bar_middle_line(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        let shell = visual.update(|window, cx| {
            window
                .root::<gpui_kit::base::Root>()
                .flatten()
                .and_then(|root| root.read(cx).view().clone().downcast::<AppShell>().ok())
                .expect("app shell is the root view")
        });
        let mut found = Vec::new();
        for status in [
            crate::updater::UpdateStatus::Ready,
            crate::updater::UpdateStatus::Installing,
        ] {
            visual.update(|_, cx| {
                shell.update(cx, |shell, cx| shell.set_update_status(status.clone(), cx))
            });
            collect(&mut visual, Some("shell/title-bar/update"));
            let pill = visual
                .debug_bounds("shell/title-bar/update")
                .expect("update pill rendered");
            let more = visual
                .debug_bounds("shell/title-bar/settings-more")
                .expect("settings and more rendered");
            let middle = crate::views::title_bar::TITLE_BAR_HEIGHT / 2.;
            for (name, bounds) in [("update pill", pill), ("settings and more", more)] {
                let center = f32::from(bounds.center().y);
                if (center - middle).abs() > 0.5 {
                    found.push(format!(
                        "{status:?}: {name} {} centers at {center:.1}, title bar middle {middle:.1}",
                        describe(bounds)
                    ));
                }
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// The sizes Teams desktop uses: a 48 px title bar with a 470 x 32 px search field.
    #[gpui_kit::test]
    fn the_title_bar_and_its_search_have_the_sizes_of_teams(cx: &mut TestAppContext) {
        // The labels' width depends on the language, as in `title_search_is_centered_on_the_window`.
        let _locale = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height, full_width) in TITLE_SEARCH_SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            collect(&mut visual, Some(TITLE_SEARCH));
            let bar = visual
                .debug_bounds("shell/title-bar")
                .expect("title bar rendered");
            let search = visual
                .debug_bounds(TITLE_SEARCH)
                .expect("title search rendered");
            eprintln!(
                "title bar @{width}x{height}: {} search {}",
                describe(bar),
                describe(search)
            );
            if (f32::from(bar.size.height) - 48.).abs() > TOLERANCE {
                found.push(format!(
                    "@{width}x{height}: title bar {} is not 48 px high",
                    describe(bar)
                ));
            }
            if (f32::from(search.size.height) - 32.).abs() > TOLERANCE {
                found.push(format!(
                    "@{width}x{height}: search {} is not 32 px high",
                    describe(search)
                ));
            }
            let above = f32::from(search.top() - bar.top());
            let below = f32::from(bar.bottom() - search.bottom());
            if (above - below).abs() > TOLERANCE {
                found.push(format!(
                    "@{width}x{height}: search {} is not centered in the title bar {}",
                    describe(search),
                    describe(bar)
                ));
            }
            let search_width = f32::from(search.size.width);
            if full_width && (search_width - 470.).abs() > TOLERANCE {
                found.push(format!(
                    "@{width}x{height}: search {} is not 470 px wide",
                    describe(search)
                ));
            }
            if search_width > 470. + TOLERANCE {
                found.push(format!(
                    "@{width}x{height}: search {} is wider than 470 px",
                    describe(search)
                ));
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// Opens the meeting chat in a call with the side panels at `width` and
    /// returns the call window.
    fn call_with_chat_panel(
        visual: &mut VisualTestContext,
        app: &Entity<AppState>,
        width: u32,
        size_px: (f32, f32),
        people: bool,
    ) -> VisualTestContext {
        visual.simulate_resize(size(px(size_px.0), px(size_px.1)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = gallery_call();
                call.conversation_id = Some(RECAP_MEETING_CHAT.to_owned());
                call.chat_open = true;
                call.people_open = people;
                state.call_view.side_panel_width = width;
                state.call = Some(call);
                cx.notify();
            })
        });
        let mut call_visual = call_window_context(visual);
        call_visual.simulate_resize(size(px(size_px.0), px(size_px.1)));
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        call_visual
    }

    const CALL_HEADER: &str = "shell/islands/main/call-header";
    const CALL_CONTROLS: &str = "shell/islands/main/call-header/controls";
    const CALL_LEAVE: &str = "shell/islands/main/call-header/leave";
    const CALL_RETURN_MAIN: &str = "shell/islands/main/call-header/return-main";
    const CALL_STAGE: &str = "shell/islands/main/call-stage";

    /// What goes wrong in a call with side panels: the toolbar must span
    /// the whole call above the stage and the panels, keep its controls and
    /// Leave inside and apart, and keep "Return to main meeting" clear of
    /// the controls. Stage and panels sit below the toolbar, the panels
    /// beside the stage or over it, never over the toolbar.
    fn call_layout_overlaps(call_visual: &mut VisualTestContext, at: &str) -> Vec<String> {
        let mut found = Vec::new();
        let (Some(main), Some(header), Some(controls), Some(mic), Some(leave), Some(stage)) = (
            call_visual.debug_bounds(MAIN),
            call_visual.debug_bounds(CALL_HEADER),
            call_visual.debug_bounds(CALL_CONTROLS),
            call_visual.debug_bounds("shell/islands/main/call-header/controls/mic"),
            call_visual.debug_bounds(CALL_LEAVE),
            call_visual.debug_bounds(CALL_STAGE),
        ) else {
            return vec![format!("{at}: a call part was not rendered")];
        };
        eprintln!(
            "call layout {at}: main {} header {} controls {} leave {} stage {}",
            describe(main),
            describe(header),
            describe(controls),
            describe(leave),
            describe(stage)
        );
        if (f32::from(header.left() - main.left())).abs() > TOLERANCE
            || (f32::from(main.right() - header.right())).abs() > TOLERANCE
            || (f32::from(header.top() - main.top())).abs() > TOLERANCE
        {
            found.push(format!(
                "{at}: toolbar {} does not span the top of the call {}",
                describe(header),
                describe(main)
            ));
        }
        for (name, part) in [("controls", controls), ("mic", mic), ("leave", leave)] {
            if !contains(header, part) {
                found.push(format!(
                    "{at}: {name} {} leaves the toolbar {}",
                    describe(part),
                    describe(header)
                ));
            }
        }
        if overlaps(controls, leave) {
            found.push(format!(
                "{at}: controls {} overlap leave {}",
                describe(controls),
                describe(leave)
            ));
        }
        if let Some(return_main) = call_visual.debug_bounds(CALL_RETURN_MAIN)
            && (overlaps(controls, return_main) || !contains(header, return_main))
        {
            found.push(format!(
                "{at}: return {} crosses the controls {} or leaves the toolbar {}",
                describe(return_main),
                describe(controls),
                describe(header)
            ));
        }
        if stage.top() < header.bottom() {
            found.push(format!(
                "{at}: stage {} starts above the toolbar's bottom {}",
                describe(stage),
                describe(header)
            ));
        }
        for panel_tag in [
            CHAT_PANEL_TAG,
            PEOPLE_PANEL,
            MEETING_INFO_PANEL,
            CALL_TRANSCRIPT,
        ] {
            let Some(panel) = call_visual.debug_bounds(panel_tag) else {
                continue;
            };
            if panel.top() < header.bottom() || overlaps(panel, header) {
                found.push(format!(
                    "{at}: {panel_tag} {} reaches into the toolbar {}",
                    describe(panel),
                    describe(header)
                ));
            }
            if !contains(main, panel) {
                found.push(format!(
                    "{at}: {panel_tag} {} leaves the call {}",
                    describe(panel),
                    describe(main)
                ));
            }
        }
        if f32::from(stage.size.width) < 100. || f32::from(stage.size.height) < 100. {
            found.push(format!("{at}: stage {} is too small", describe(stage)));
        }
        found
    }

    fn end_guard_call(visual: &mut VisualTestContext, app: &Entity<AppState>) {
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.call = None;
                cx.notify();
            })
        });
    }

    #[gpui_kit::test]
    fn the_call_toolbar_spans_the_call_above_stage_and_side_panel(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height) in [(640., 480.), (1280., 800.), (1920., 1080.), (2560., 1440.)] {
            for panel_width in [320, 5000] {
                let at = format!("@{width}x{height} panel {panel_width}");
                let mut call_visual =
                    call_with_chat_panel(&mut visual, &app, panel_width, (width, height), false);
                found.extend(call_layout_overlaps(&mut call_visual, &at));
                let main = call_visual.debug_bounds(MAIN).expect("call rendered");
                let window = call_visual
                    .debug_bounds(CALL_WINDOW_TAG)
                    .expect("call window rendered");
                // The call fills the window but its ISLAND_GAP inset.
                if (f32::from(main.size.width) - (width - 2. * ISLAND_GAP)).abs() > TOLERANCE
                    || !contains(window, main)
                {
                    found.push(format!(
                        "{at}: call {} does not fill the window {}",
                        describe(main),
                        describe(window)
                    ));
                }
                let (Some(header), Some(stage), Some(panel)) = (
                    call_visual.debug_bounds(CALL_HEADER),
                    call_visual.debug_bounds(CALL_STAGE),
                    call_visual.debug_bounds(CHAT_PANEL_TAG),
                ) else {
                    found.push(format!("{at}: toolbar, stage or chat missing"));
                    end_guard_call(&mut visual, &app);
                    continue;
                };
                let inline = !overlaps(panel, stage);
                if inline {
                    // Stage and panel share the row below the toolbar.
                    let gap = f32::from(panel.top() - header.bottom());
                    if (gap - ISLAND_GAP).abs() > TOLERANCE {
                        found.push(format!(
                            "{at}: panel {} sits {gap:.1} below the toolbar {}, not {ISLAND_GAP}",
                            describe(panel),
                            describe(header)
                        ));
                    }
                    let row = f32::from(main.size.width);
                    let taken = f32::from(main.right() - panel.left()) + ISLAND_GAP;
                    if taken > row * SIDE_PANELS_MAX_SHARE + 1. {
                        found.push(format!(
                            "{at}: panels take {taken:.1} of {row:.1}, more than 80 %"
                        ));
                    }
                    let stage_width = f32::from(panel.left() - main.left()) - ISLAND_GAP;
                    if stage_width < row * (1. - SIDE_PANELS_MAX_SHARE) - 1. {
                        found.push(format!(
                            "{at}: stage {stage_width:.1} is narrower than a fifth of {row:.1}"
                        ));
                    }
                } else {
                    found.push(format!(
                        "{at}: panel {} floats over the stage {}",
                        describe(panel),
                        describe(stage)
                    ));
                }
                end_guard_call(&mut visual, &app);
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[gpui_kit::test]
    fn dragging_the_chat_list_edge_resizes_it_and_a_double_click_resets_it(
        cx: &mut TestAppContext,
    ) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, None);
        let width = |visual: &mut VisualTestContext| {
            let list = visual.debug_bounds(SIDEBAR).expect("chat list rendered");
            let main = visual.debug_bounds(MAIN).expect("main area rendered");
            assert_eq!(f32::from(main.left() - list.right()), ISLAND_GAP);
            f32::from(list.size.width)
        };
        let grip = |visual: &mut VisualTestContext| {
            visual
                .debug_bounds(CHAT_LIST_HANDLE_TAG)
                .expect("chat list handle rendered")
                .center()
        };
        let before = width(&mut visual);
        let mut found = Vec::new();
        for (distance, expected) in [(100., before + 100.), (900., 520.), (-900., 240.)] {
            let from = grip(&mut visual);
            let to = point(from.x + px(distance), from.y);
            let start = point(from.x + px(distance.signum() * 10.), from.y);
            visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
            visual.simulate_mouse_move(start, MouseButton::Left, Default::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Default::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
            let tags = collect(&mut visual, None);
            assert_eq!(width(&mut visual), expected, "dragged by {distance}");
            let window = rectangle(0., 0., 1280., 800.);
            found.extend(violations(&tags, window, &[SIDEBAR, MAIN]));
        }
        let messages: Vec<String> = found.into_iter().map(|(_, text)| text).collect();
        assert!(messages.is_empty(), "{}", messages.join("\n"));

        let at = grip(&mut visual);
        for click_count in [1, 2] {
            visual.simulate_event(MouseDownEvent {
                position: at,
                click_count,
                ..Default::default()
            });
            visual.simulate_event(MouseUpEvent {
                position: at,
                click_count,
                ..Default::default()
            });
        }
        collect(&mut visual, None);
        assert_eq!(width(&mut visual), before);
    }

    /// The app state, watched by many views, only changes when the drag ends.
    #[gpui_kit::test]
    fn the_chat_list_width_reaches_the_app_state_on_release(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, None);
        let saved = |visual: &mut VisualTestContext| {
            app.read_with(visual, |state, _| state.chat_list_width.shown(1280.))
        };
        let before = saved(&mut visual);
        let from = visual
            .debug_bounds(CHAT_LIST_HANDLE_TAG)
            .expect("chat list handle rendered")
            .center();
        let to = point(from.x + px(80.), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(
            point(from.x + px(10.), from.y),
            MouseButton::Left,
            Default::default(),
        );
        visual.simulate_mouse_move(to, MouseButton::Left, Default::default());
        collect(&mut visual, None);
        let list = visual.debug_bounds(SIDEBAR).expect("chat list rendered");
        assert_eq!(f32::from(list.size.width), before + 80.);
        assert_eq!(saved(&mut visual), before);
        visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
        collect(&mut visual, None);
        assert_eq!(saved(&mut visual), before + 80.);
    }

    /// The widest list in the narrowest window: the list gives way, the conversation keeps its
    /// room and nothing overlaps.
    #[gpui_kit::test]
    fn the_widest_chat_list_gives_way_in_a_640_window(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, None);
        let from = visual
            .debug_bounds(CHAT_LIST_HANDLE_TAG)
            .expect("chat list handle rendered")
            .center();
        let to = point(from.x + px(900.), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(
            point(from.x + px(10.), from.y),
            MouseButton::Left,
            Default::default(),
        );
        visual.simulate_mouse_move(to, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
        collect(&mut visual, None);
        assert_eq!(
            app.read_with(&visual, |state, _| state.chat_list_width.shown(1920.)),
            520.
        );
        visual.simulate_resize(size(px(640.), px(800.)));
        let tags = collect(&mut visual, None);
        let list = visual.debug_bounds(SIDEBAR).expect("chat list rendered");
        let main = visual.debug_bounds(MAIN).expect("main area rendered");
        // The rail has folded away at 640, so only the outer gap is left of the list.
        assert_eq!(f32::from(list.size.width), 640. - 3. * ISLAND_GAP - 360.);
        assert_eq!(f32::from(main.left() - list.right()), ISLAND_GAP);
        let window = rectangle(0., 0., 640., 800.);
        let found: Vec<String> = violations(&tags, window, &[SIDEBAR, MAIN])
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
        // A wider window gets the chosen width back.
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, None);
        let list = visual.debug_bounds(SIDEBAR).expect("chat list rendered");
        assert_eq!(f32::from(list.size.width), 520.);
    }

    /// Below the fold width the rail leaves the islands; the title bar's menu button opens it over
    /// them. Picking an app, a click outside (in the title bar too), the menu button, Escape or an
    /// app shortcut closes it again. A wide window brings the rail back in place.
    #[gpui_kit::test]
    fn a_narrow_window_folds_the_rail_into_the_menu_button(cx: &mut TestAppContext) {
        use crate::views::shell::rail_flyout::{RAIL_FLYOUT_TAG, SHOW_APPS_TAG};
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(700.), px(800.)));
        collect(&mut visual, Some(SHOW_APPS_TAG));
        assert!(visual.debug_bounds(RAIL_TAG).is_none(), "rail stays folded");
        let list = visual.debug_bounds(SIDEBAR).expect("chat list rendered");
        assert_eq!(f32::from(list.left()), ISLAND_GAP);

        let button = visual.debug_bounds(SHOW_APPS_TAG).expect("menu button");
        let open = |visual: &mut VisualTestContext| {
            visual.simulate_click(button.center(), Default::default());
            collect(visual, Some(RAIL_FLYOUT_TAG))
        };
        let closed = |visual: &mut VisualTestContext| {
            collect(visual, None);
            visual.debug_bounds(RAIL_FLYOUT_TAG).is_none()
        };

        let tags = open(&mut visual);
        let flyout = visual.debug_bounds(RAIL_FLYOUT_TAG).expect("flyout open");
        let rail = visual.debug_bounds(RAIL_TAG).expect("rail in the flyout");
        assert!(
            contains(flyout, rail),
            "rail {} leaves the flyout {}",
            describe(rail),
            describe(flyout)
        );
        let window = rectangle(0., 0., 700., 800.);
        let messages: Vec<String> = violations(&tags, window, &[SIDEBAR, MAIN, RAIL_FLYOUT_TAG])
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        assert!(messages.is_empty(), "{}", messages.join("\n"));

        // The first app sits at the top of the rail.
        let first_app = point(rail.center().x, rail.top() + px(RAIL_WIDTH / 2.));
        visual.simulate_click(first_app, Default::default());
        assert!(closed(&mut visual), "picking an app closes");

        open(&mut visual);
        let main = visual.debug_bounds(MAIN).expect("main area rendered");
        visual.simulate_click(main.center(), Default::default());
        assert!(closed(&mut visual), "outside click closes");

        open(&mut visual);
        visual.simulate_keystrokes("escape");
        assert!(closed(&mut visual), "Escape closes");

        open(&mut visual);
        visual.simulate_keystrokes("ctrl-2");
        assert!(closed(&mut visual), "an app shortcut closes");

        open(&mut visual);
        visual.simulate_click(button.center(), Default::default());
        assert!(closed(&mut visual), "the menu button closes it again");

        // The backdrop leaves the title bar free, so a press there must close the flyout too.
        open(&mut visual);
        let search = visual
            .debug_bounds(TITLE_SEARCH)
            .expect("title search rendered");
        visual.simulate_click(search.center(), Default::default());
        assert!(
            closed(&mut visual),
            "a click in the title bar search closes"
        );
        let shell = visual.update(|window, cx| {
            window
                .root::<gpui_kit::base::Root>()
                .flatten()
                .and_then(|root| root.read(cx).view().clone().downcast::<AppShell>().ok())
                .expect("app shell is the root view")
        });
        assert!(
            visual.update(|_, cx| shell.read(cx).switcher_open()),
            "the click still opens the search"
        );

        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(RAIL_TAG));
        assert!(
            visual.debug_bounds(SHOW_APPS_TAG).is_none(),
            "no menu button when wide"
        );
    }

    #[gpui_kit::test]
    fn dragging_the_side_panel_keeps_the_toolbar_as_it_is(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut call_visual = call_with_chat_panel(&mut visual, &app, 320, (1280., 800.), false);
        let toolbar = |call_visual: &mut VisualTestContext| {
            [CALL_HEADER, CALL_CONTROLS, CALL_LEAVE].map(|tag| {
                call_visual
                    .debug_bounds(tag)
                    .expect("toolbar part rendered")
            })
        };
        let before = toolbar(&mut call_visual);
        let panel_before = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        let grip = call_visual
            .debug_bounds(SIDE_PANEL_HANDLE_TAG)
            .expect("side panel handle rendered")
            .center();
        let target = point(px(100.), grip.y);
        call_visual.simulate_mouse_down(grip, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_move(
            point(grip.x - px(20.), grip.y),
            MouseButton::Left,
            Default::default(),
        );
        call_visual.simulate_mouse_move(target, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_up(target, MouseButton::Left, Default::default());
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        let panel_after = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        assert!(
            panel_after.size.width > panel_before.size.width + px(300.),
            "panel {} did not widen from {}",
            describe(panel_after),
            describe(panel_before)
        );
        let after = toolbar(&mut call_visual);
        assert_eq!(
            before.map(describe),
            after.map(describe),
            "toolbar, controls and Leave moved while the panel was dragged"
        );
        let found = call_layout_overlaps(&mut call_visual, "dragged @1280x800");
        assert!(found.is_empty(), "{}", found.join("\n"));
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn a_wide_call_side_panel_takes_at_most_four_fifths_of_the_call(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height, people) in [
            (1280., 800., false),
            (1920., 1080., false),
            (2560., 1440., false),
            (2560., 1440., true),
            (3840., 2160., false),
        ] {
            let mut call_visual =
                call_with_chat_panel(&mut visual, &app, 5000, (width, height), people);
            let count = if people { 2. } else { 1. };
            let island = call_visual
                .debug_bounds(MAIN)
                .expect("call island rendered");
            let panel = call_visual
                .debug_bounds(CHAT_PANEL_TAG)
                .expect("chat panel rendered");
            let handle = call_visual
                .debug_bounds(SIDE_PANEL_HANDLE_TAG)
                .expect("side panel handle rendered");
            let stage = f32::from(panel.left() - island.left()) - ISLAND_GAP;
            let panel_width = f32::from(panel.size.width);
            eprintln!(
                "side panel @{width}x{height}: island {} panel {} handle {} stage {stage:.1}",
                describe(island),
                describe(panel),
                describe(handle)
            );
            if panel_width <= SIDE_PANEL_WIDTH {
                found.push(format!(
                    "@{width}x{height}: panel {panel_width:.1} did not widen"
                ));
            }
            let island_width = f32::from(island.size.width);
            let panels_taken = f32::from(island.right() - panel.left()) + ISLAND_GAP;
            let allowed = island_width * SIDE_PANELS_MAX_SHARE;
            if (panels_taken - allowed).abs() > 1. {
                found.push(format!(
                    "@{width}x{height}: panels take {panels_taken:.1} of {island_width:.1}, not {allowed:.1}"
                ));
            }
            if stage < island_width * (1. - SIDE_PANELS_MAX_SHARE) - 1. {
                found.push(format!(
                    "@{width}x{height}: stage {stage:.1} is narrower than a fifth of {island_width:.1}"
                ));
            }
            found.extend(call_layout_overlaps(
                &mut call_visual,
                &format!("@{width}x{height}"),
            ));
            if people {
                let people_panel = call_visual
                    .debug_bounds(PEOPLE_PANEL)
                    .expect("people panel rendered");
                if (f32::from(people_panel.size.width) - panel_width).abs() > 1. {
                    found.push(format!(
                        "@{width}x{height}: people {} and chat {} differ in width",
                        describe(people_panel),
                        describe(panel)
                    ));
                }
            }
            let panels_room = f32::from(island.right() - panel.left());
            if (panels_room - count * panel_width - (count - 1.) * ISLAND_GAP).abs() > 1. {
                found.push(format!(
                    "@{width}x{height}: {count} panels do not fill {panels_room:.1} beside the stage"
                ));
            }
            if !contains(island, handle) {
                found.push(format!(
                    "@{width}x{height}: handle {} leaves the island",
                    describe(handle)
                ));
            }
            for neighbour in [CHAT_PANEL_TAG, PEOPLE_PANEL]
                .into_iter()
                .chain(CALL_GUARDED.iter().copied())
            {
                if let Some(bounds) = call_visual.debug_bounds(neighbour)
                    && overlaps(handle, bounds)
                {
                    found.push(format!(
                        "@{width}x{height}: handle {} overlaps {neighbour} {}",
                        describe(handle),
                        describe(bounds)
                    ));
                }
            }
            end_guard_call(&mut visual, &app);
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// Opens a breakout room call with the meeting chat and a wide side
    /// panel at `size_px` and returns the call window.
    fn breakout_call_with_chat(
        visual: &mut VisualTestContext,
        app: &Entity<AppState>,
        size_px: (f32, f32),
    ) -> VisualTestContext {
        visual.simulate_resize(size(px(size_px.0), px(size_px.1)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = gallery_call();
                call.conversation_id = Some(RECAP_MEETING_CHAT.to_owned());
                call.chat_open = true;
                call.model.breakout = Some(crate::call::model::BreakoutState {
                    room_name: "Room 1".into(),
                    main: Some(calling::MeetingTarget {
                        thread_id: "19:meeting_guard@thread.v2".into(),
                        message_id: None,
                        tenant_id: "tenant".into(),
                        organizer_id: "organizer".into(),
                        meeting_data: None,
                    }),
                    main_title: "Standup".into(),
                });
                state.call_view.side_panel_width = 5000;
                state.call = Some(call);
                cx.notify();
            })
        });
        let mut call_visual = call_window_context(visual);
        call_visual.simulate_resize(size(px(size_px.0), px(size_px.1)));
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        call_visual
    }

    /// Whether "..." offers "Return to main meeting". Closes the menu again.
    fn more_menu_offers_return_main(call_visual: &mut VisualTestContext) -> bool {
        click_control(call_visual, "call-more");
        let label = crate::i18n::tr("calls.chrome.return_main");
        let found = menu_item(call_visual, &label).is_some();
        call_visual.simulate_keystrokes("escape");
        collect(call_visual, None);
        found
    }

    #[gpui_kit::test]
    fn a_wide_side_panel_leaves_a_breakout_room_its_return_button(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height) in [
            (640., 480.),
            (1000., 700.),
            (1280., 800.),
            (1920., 1080.),
            (2560., 1440.),
        ] {
            let mut call_visual = breakout_call_with_chat(&mut visual, &app, (width, height));
            // Too narrow, the button moves into "..."; from 1280 px on it
            // stays in the toolbar.
            let in_toolbar = call_visual.debug_bounds(CALL_RETURN_MAIN).is_some();
            if width >= 1280. && !in_toolbar {
                found.push(format!("@{width}x{height}: no return button"));
            }
            found.extend(call_layout_overlaps(
                &mut call_visual,
                &format!("breakout @{width}x{height}"),
            ));
            // Out of the toolbar, the button is in "..." instead; never in
            // both, never in neither.
            let in_menu = more_menu_offers_return_main(&mut call_visual);
            if in_menu == in_toolbar {
                found.push(format!(
                    "@{width}x{height}: return in toolbar {in_toolbar}, in \"...\" {in_menu}"
                ));
            }
            end_guard_call(&mut visual, &app);
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// Restores English when a test that switched the UI language ends,
    /// also when it fails.
    struct LocaleReset;

    impl Drop for LocaleReset {
        fn drop(&mut self) {
            app_base::ui_locale::apply_locale("en");
        }
    }

    /// A call per language and width takes long, so the languages are shared by this many tests,
    /// one for each part.
    const BREAKOUT_PARTS: usize = 4;

    /// "Return to main meeting" is longer in other languages ("Revenir à la
    /// réunion principale"): in every shipped language it keeps clear of the
    /// controls, in the toolbar or in "...".
    fn breakout_return_button_fits(part: usize, cx: &mut TestAppContext) {
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for locale in (app_base::ui_locale::available_locales().iter())
            .skip(part)
            .step_by(BREAKOUT_PARTS)
        {
            app_base::ui_locale::apply_locale(locale);
            for (width, height) in (1000..1330)
                .step_by(30)
                .map(|width| (width as f32, 800.))
                .chain([(1920., 1080.)])
            {
                let mut call_visual = breakout_call_with_chat(&mut visual, &app, (width, height));
                let at = format!("{locale} breakout @{width}x{height}");
                // The fold keeps room for the button by its label; the
                // button must not be wider than that room.
                if let Some(return_main) = call_visual.debug_bounds(CALL_RETURN_MAIN) {
                    let reserve = crate::views::call_view::return_main_reserve();
                    if f32::from(return_main.size.width) > reserve {
                        found.push(format!(
                            "{at}: return {} is wider than its reserve {reserve:.1}",
                            describe(return_main)
                        ));
                    }
                }
                found.extend(call_layout_overlaps(&mut call_visual, &at));
                end_guard_call(&mut visual, &app);
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[gpui_kit::test]
    fn the_breakout_return_button_fits_in_every_language_1(cx: &mut TestAppContext) {
        breakout_return_button_fits(0, cx);
    }

    #[gpui_kit::test]
    fn the_breakout_return_button_fits_in_every_language_2(cx: &mut TestAppContext) {
        breakout_return_button_fits(1, cx);
    }

    #[gpui_kit::test]
    fn the_breakout_return_button_fits_in_every_language_3(cx: &mut TestAppContext) {
        breakout_return_button_fits(2, cx);
    }

    #[gpui_kit::test]
    fn the_breakout_return_button_fits_in_every_language_4(cx: &mut TestAppContext) {
        breakout_return_button_fits(3, cx);
    }

    /// Two side panels sit beside the tiles. Only a call too narrow for that
    /// lays them over the stage, flush with the call's right edge.
    #[gpui_kit::test]
    fn two_side_panels_cover_the_stage_only_in_a_very_narrow_call(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height) in [(640., 480.), (900., 600.), (1000., 700.), (1280., 800.)] {
            let at = format!("two panels @{width}x{height}");
            let mut call_visual =
                call_with_chat_panel(&mut visual, &app, 5000, (width, height), true);
            collect(&mut call_visual, Some(PEOPLE_PANEL));
            found.extend(call_layout_overlaps(&mut call_visual, &at));
            let (Some(main), Some(stage), Some(chat), Some(people)) = (
                call_visual.debug_bounds(MAIN),
                call_visual.debug_bounds(CALL_STAGE),
                call_visual.debug_bounds(CHAT_PANEL_TAG),
                call_visual.debug_bounds(PEOPLE_PANEL),
            ) else {
                found.push(format!("{at}: stage, chat or people missing"));
                end_guard_call(&mut visual, &app);
                continue;
            };
            eprintln!(
                "{at}: stage {} chat {} people {}",
                describe(stage),
                describe(chat),
                describe(people)
            );
            if overlaps(chat, people) {
                found.push(format!(
                    "{at}: chat {} and people {} overlap",
                    describe(chat),
                    describe(people)
                ));
            }
            let covers = width < 1000.;
            if overlaps(chat, stage) != covers || overlaps(people, stage) != covers {
                found.push(format!(
                    "{at}: panels {} {} against the stage {}, expected over it: {covers}",
                    describe(chat),
                    describe(people),
                    describe(stage)
                ));
            }
            let rightmost = if chat.right() > people.right() {
                chat
            } else {
                people
            };
            if (f32::from(main.right() - rightmost.right())).abs() > TOLERANCE {
                found.push(format!(
                    "{at}: panels end at {} off the call's right edge {}",
                    describe(rightmost),
                    describe(main)
                ));
            }
            if covers && call_visual.debug_bounds(SIDE_PANEL_HANDLE_TAG).is_some() {
                found.push(format!("{at}: floating panels show a resize handle"));
            }
            end_guard_call(&mut visual, &app);
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// Opens the meeting chat in a full-screen call whose controls were last
    /// touched `idle` ago, with or without the chat, and returns the call
    /// window.
    fn fullscreen_call(
        visual: &mut VisualTestContext,
        app: &Entity<AppState>,
        chat: bool,
        idle: Duration,
    ) -> VisualTestContext {
        visual.simulate_resize(size(px(1920.), px(1080.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = gallery_call();
                call.conversation_id = Some(RECAP_MEETING_CHAT.to_owned());
                call.chat_open = chat;
                call.fullscreen = Some(crate::call::fullscreen::FullscreenState::new(
                    Instant::now() - idle,
                ));
                state.call = Some(call);
                cx.notify();
            })
        });
        let mut call_visual = call_window_context(visual);
        call_visual.simulate_resize(size(px(1920.), px(1080.)));
        collect(&mut call_visual, chat.then_some(CHAT_PANEL_TAG));
        call_visual
    }

    /// In full screen the toolbar hides after a while. With a side panel
    /// open it stays: the panel sits below it, and hiding it would move the
    /// chat's messages and composer. Without a panel it still hides.
    #[gpui_kit::test]
    fn a_full_screen_side_panel_keeps_the_toolbar_and_stays_put(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut call_visual = fullscreen_call(&mut visual, &app, true, Duration::ZERO);
        let header = call_visual.debug_bounds(CALL_HEADER);
        let panel = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        assert!(header.is_some(), "no toolbar right after full screen");
        end_guard_call(&mut visual, &app);

        let idle = crate::call::fullscreen::CHROME_IDLE + Duration::from_secs(5);
        let mut call_visual = fullscreen_call(&mut visual, &app, true, idle);
        let idle_header = call_visual.debug_bounds(CALL_HEADER);
        let idle_panel = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        assert!(idle_header.is_some(), "the toolbar hid with the chat open");
        assert_eq!(
            describe(panel),
            describe(idle_panel),
            "the chat moved when the toolbar timed out"
        );
        end_guard_call(&mut visual, &app);

        let mut call_visual = fullscreen_call(&mut visual, &app, false, idle);
        assert!(
            call_visual.debug_bounds(CALL_HEADER).is_none(),
            "the toolbar stayed over an idle stage without side panels"
        );
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn a_narrow_call_window_keeps_the_side_panel_at_its_default(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut call_visual = call_with_chat_panel(&mut visual, &app, 5000, (560., 480.), false);
        let panel = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        assert_eq!(f32::from(panel.size.width), SIDE_PANEL_WIDTH);
        assert!(call_visual.debug_bounds(SIDE_PANEL_HANDLE_TAG).is_none());
        let found = call_layout_overlaps(&mut call_visual, "@560x480");
        assert!(found.is_empty(), "{}", found.join("\n"));
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn dragging_the_side_panel_edge_widens_it_and_stores_the_width(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut call_visual = call_with_chat_panel(&mut visual, &app, 320, (1920., 1080.), false);
        let grip = call_visual
            .debug_bounds(SIDE_PANEL_HANDLE_TAG)
            .expect("side panel handle rendered")
            .center();
        let target = point(grip.x - px(200.), grip.y);
        call_visual.simulate_mouse_down(grip, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_move(
            point(grip.x - px(20.), grip.y),
            MouseButton::Left,
            Default::default(),
        );
        call_visual.simulate_mouse_move(target, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_up(target, MouseButton::Left, Default::default());
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        let panel = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        let (live, stored) = visual.update(|_, cx| {
            let state = app.read(cx);
            (
                state.call_view.side_panel_width,
                crate::call::ViewSettings::load(&state.store).side_panel_width,
            )
        });
        assert_eq!(live, 520, "panel {}", describe(panel));
        assert!(
            (f32::from(panel.size.width) - 520.).abs() <= 1.,
            "{}",
            describe(panel)
        );
        assert_eq!(stored, 520);

        // Released in the window padding, outside the call row, the drag
        // still stores the width: the widest the call allows.
        let grip = call_visual
            .debug_bounds(SIDE_PANEL_HANDLE_TAG)
            .expect("side panel handle rendered")
            .center();
        let outside = point(px(2.), grip.y);
        call_visual.simulate_mouse_down(grip, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_move(
            point(grip.x - px(20.), grip.y),
            MouseButton::Left,
            Default::default(),
        );
        call_visual.simulate_mouse_move(outside, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_up(outside, MouseButton::Left, Default::default());
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        let island = f32::from(
            call_visual
                .debug_bounds(MAIN)
                .expect("call island rendered")
                .size
                .width,
        );
        let widest = (island * SIDE_PANELS_MAX_SHARE - ISLAND_GAP).round() as u32;
        let (live, stored) = visual.update(|_, cx| {
            let state = app.read(cx);
            (
                state.call_view.side_panel_width,
                crate::call::ViewSettings::load(&state.store).side_panel_width,
            )
        });
        assert_eq!((live, stored), (widest, widest));
        end_guard_call(&mut visual, &app);
    }

    /// The width is stored however the drag ends: also when the button
    /// comes up over the chat, whose rows handle mouse-up themselves.
    #[gpui_kit::test]
    fn a_side_panel_drag_released_over_the_chat_stores_the_width(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut call_visual = call_with_chat_panel(&mut visual, &app, 600, (1920., 1080.), false);
        visual.update(|_, cx| {
            let state = app.read(cx);
            state.call_view.save(&state.store);
        });
        let grip = call_visual
            .debug_bounds(SIDE_PANEL_HANDLE_TAG)
            .expect("side panel handle rendered")
            .center();
        // Dragged past the narrowest width, the panel stops at 320 px and
        // the button comes up over the chat.
        let release = point(grip.x + px(400.), grip.y);
        call_visual.simulate_mouse_down(grip, MouseButton::Left, Default::default());
        call_visual.simulate_mouse_move(
            point(grip.x + px(20.), grip.y),
            MouseButton::Left,
            Default::default(),
        );
        call_visual.simulate_mouse_move(release, MouseButton::Left, Default::default());
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        let panel = call_visual
            .debug_bounds(CHAT_PANEL_TAG)
            .expect("chat panel rendered");
        assert!(
            panel.contains(&release),
            "release point {release:?} is not over the chat {}",
            describe(panel)
        );
        call_visual.simulate_mouse_up(release, MouseButton::Left, Default::default());
        collect(&mut call_visual, Some(CHAT_PANEL_TAG));
        let (live, stored) = visual.update(|_, cx| {
            let state = app.read(cx);
            (
                state.call_view.side_panel_width,
                crate::call::ViewSettings::load(&state.store).side_panel_width,
            )
        });
        assert_eq!((live, stored), (320, 320));
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn call_chat_bubbles_stay_inside_the_panel(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    let mut call = gallery_call();
                    call.conversation_id = Some(RECAP_MEETING_CHAT.to_owned());
                    call.chat_open = true;
                    state.call = Some(call);
                    cx.notify();
                })
            });
            let mut call_visual = call_window_context(&mut visual);
            call_visual.simulate_resize(size(px(width), px(height)));
            collect(&mut call_visual, Some(CHAT_PANEL_TAG));
            let panel = call_visual
                .debug_bounds(CHAT_PANEL_TAG)
                .expect("chat panel rendered");
            let bubbles: Vec<(usize, Bounds<Pixels>)> = BUBBLE_TAGS
                .iter()
                .enumerate()
                .filter_map(|(index, tag)| {
                    call_visual.debug_bounds(tag).map(|bounds| (index, bounds))
                })
                .collect();
            assert!(!bubbles.is_empty(), "no bubbles rendered in the call chat");
            let found: Vec<String> = bubbles
                .into_iter()
                .filter(|(_, bounds)| {
                    !inside_horizontally(panel, *bounds) || !overlaps(panel, *bounds)
                })
                .map(|(index, bounds)| {
                    format!(
                        "call-chat@{width}x{height}: bubble {index} {} leaves the chat panel {}",
                        describe(bounds),
                        describe(panel)
                    )
                })
                .collect();
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.call = None;
                    cx.notify();
                })
            });
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    fn publish_screen_frame(
        visual: &mut VisualTestContext,
        app: &Entity<AppState>,
        width: u32,
        height: u32,
    ) {
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let call = state.call.as_mut().expect("sharing call mounted");
                call.video.publish(
                    VideoKey::Screen,
                    VideoPicture::solid(width, height, 17, 31, 53),
                );
                call.pictures.apply(&call.video, cx);
                assert!(
                    call.pictures
                        .live(&VideoKey::Screen, Instant::now())
                        .is_some()
                );
                cx.notify();
            });
        });
    }

    /// Someone shares a 1920x1080 screen, shown unzoomed.
    fn start_full_hd_share(visual: &mut VisualTestContext, app: &Entity<AppState>) {
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = sharing_call();
                call.share_stage.view.reset();
                state.call = Some(call);
                cx.notify();
            });
        });
        publish_screen_frame(visual, app, 1920, 1080);
    }

    fn assert_shared_frame_fits(
        visual: &mut VisualTestContext,
        source: (u32, u32),
        scenario: &str,
    ) -> (Bounds<Pixels>, Bounds<Pixels>) {
        const STAGE: &str = "shell/islands/main/call-stage/share-content";
        const FRAME: &str = "call-stage-share-frame";
        const TOLERANCE: f32 = 1.;

        collect(visual, Some(FRAME));
        let stage = visual.debug_bounds(STAGE).expect("shared stage rendered");
        let frame = visual
            .debug_bounds(FRAME)
            .expect("synthetic RenderImage reached the stage painter");
        let stage_width = f32::from(stage.size.width);
        let stage_height = f32::from(stage.size.height);
        let scale = (stage_width / source.0 as f32).min(stage_height / source.1 as f32);
        let expected_width = source.0 as f32 * scale;
        let expected_height = source.1 as f32 * scale;
        let expected_left = f32::from(stage.origin.x) + (stage_width - expected_width) / 2.;
        let expected_top = f32::from(stage.origin.y) + (stage_height - expected_height) / 2.;
        let actual_left = f32::from(frame.origin.x);
        let actual_top = f32::from(frame.origin.y);
        let actual_width = f32::from(frame.size.width);
        let actual_height = f32::from(frame.size.height);

        assert!(
            (actual_left - expected_left).abs() <= TOLERANCE
                && (actual_top - expected_top).abs() <= TOLERANCE
                && (actual_width - expected_width).abs() <= TOLERANCE
                && (actual_height - expected_height).abs() <= TOLERANCE,
            "{scenario}: stage {stage:?} with {source:?} RenderImage should paint a centered contained frame at ({expected_left:.1}, {expected_top:.1}) {expected_width:.1}x{expected_height:.1}, got {}",
            describe(frame)
        );
        (stage, frame)
    }

    fn share_frame_origin(window: &mut VisualTestContext) -> Point<Pixels> {
        collect(window, Some("call-stage-share-frame"));
        window
            .debug_bounds("call-stage-share-frame")
            .expect("share frame rendered")
            .origin
    }

    /// Alt+Shift+arrows pan zoomed shared content, as in Teams.
    #[gpui_kit::test]
    fn pan_keys_move_zoomed_shared_content(cx: &mut TestAppContext) {
        let (main_window, app) = mount(cx);
        let mut main_visual = VisualTestContext::from_window(main_window, cx);
        start_full_hd_share(&mut main_visual, &app);
        let mut call_visual = call_window_context(&mut main_visual);
        collect(&mut call_visual, Some("call-stage-share-frame"));
        call_visual.simulate_keystrokes("alt-shift-= alt-shift-=");
        let zoomed = share_frame_origin(&mut call_visual);
        call_visual.simulate_keystrokes("alt-shift-left");
        let left = share_frame_origin(&mut call_visual);
        assert!(
            left.x > zoomed.x,
            "panning left shows the content's left side"
        );
        call_visual.simulate_keystrokes("alt-shift-up");
        let up = share_frame_origin(&mut call_visual);
        assert!(up.y > left.y, "panning up shows the content's top");
        call_visual.simulate_keystrokes("alt-shift-right alt-shift-down");
        let back = share_frame_origin(&mut call_visual);
        assert!(
            (back - zoomed).x.abs() < px(0.5) && (back - zoomed).y.abs() < px(0.5),
            "opposite steps return to {zoomed:?}, got {back:?}"
        );
    }

    #[gpui_kit::test]
    fn shared_render_image_stays_centered_and_fitted_through_wide_and_tall_resizes(
        cx: &mut TestAppContext,
    ) {
        let (main_window, app) = mount(cx);
        let mut main_visual = VisualTestContext::from_window(main_window, cx);
        start_full_hd_share(&mut main_visual, &app);

        let mut call_visual = call_window_context(&mut main_visual);
        call_visual.simulate_resize(size(px(3440.), px(1440.)));
        collect(
            &mut call_visual,
            Some("shell/islands/main/call-stage/share-content"),
        );
        let (_, fitted_wide) =
            assert_shared_frame_fits(&mut call_visual, (1920, 1080), "wide-short viewport");

        // Manual zoom and pan still affect the real image while the stage is
        // stable; the next resize must return it to a whole-frame fit.
        call_visual.update(|_, cx| {
            app.update(cx, |state, cx| state.zoom_share(ZoomStep::In, cx));
        });
        collect(&mut call_visual, Some("call-stage-share-frame"));
        let zoomed = call_visual
            .debug_bounds("call-stage-share-frame")
            .expect("zoomed share frame rendered");
        assert!(
            f32::from(zoomed.size.width) > f32::from(fitted_wide.size.width)
                && f32::from(zoomed.size.height) > f32::from(fitted_wide.size.height),
            "manual share zoom should enlarge the painted frame: fitted {}, zoomed {}",
            describe(fitted_wide),
            describe(zoomed)
        );
        call_visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.begin_share_pan((100., 100.), cx);
                state.pan_share_to((140., 130.), cx);
                state.end_share_pan(cx);
            });
        });
        collect(&mut call_visual, Some("call-stage-share-frame"));
        let panned = call_visual
            .debug_bounds("call-stage-share-frame")
            .expect("panned share frame rendered");
        assert!(
            panned.origin != zoomed.origin,
            "manual share pan should move the painted frame: zoomed {}, panned {}",
            describe(zoomed),
            describe(panned)
        );

        call_visual.simulate_resize(size(px(900.), px(1400.)));
        assert_shared_frame_fits(&mut call_visual, (1920, 1080), "tall viewport after zoom");
        let remains_zoomed = call_visual.update(|_, cx| {
            app.read(cx)
                .call
                .as_ref()
                .is_some_and(|call| call.share_stage.view.is_zoomed())
        });
        assert!(
            !remains_zoomed,
            "resizing the stage must restore the whole-frame zoom state"
        );

        publish_screen_frame(&mut call_visual, &app, 1080, 1920);
        assert_shared_frame_fits(
            &mut call_visual,
            (1080, 1920),
            "portrait source on tall stage",
        );
        call_visual.simulate_resize(size(px(1280.), px(720.)));
        assert_shared_frame_fits(
            &mut call_visual,
            (1080, 1920),
            "restored viewport with portrait source",
        );
        call_visual.simulate_resize(size(px(3440.), px(1440.)));
        assert_shared_frame_fits(
            &mut call_visual,
            (1080, 1920),
            "wide viewport with portrait source",
        );
    }

    #[gpui_kit::test]
    fn the_mic_level_row_sits_in_the_mic_menu_and_keys_pass_over_it(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = gallery_call();
                let device = |index: u16, name: &str| calling::AudioDevice {
                    index,
                    guid: format!("guard-{index}"),
                    name: name.to_owned(),
                };
                call.model.apply(CallUpdate::Devices(calling::DeviceLists {
                    inputs: vec![device(0, "Headset Microphone"), device(1, "USB Microphone")],
                    outputs: vec![device(0, "Headset")],
                }));
                call.model.apply(CallUpdate::Levels {
                    local: 0.1,
                    remote: 0.0,
                });
                state.call = Some(call);
                state.call_mic = calling::MicSettings::default();
                cx.notify();
            })
        });
        let lit = visual.update(|_, cx| app.read(cx).call.as_ref().unwrap().model.mic_level);
        assert!(lit > 0, "the level lights segments");
        let mut call_visual = call_window_context(&mut visual);
        call_visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut call_visual, Some(MIC_CONTROLS));
        let mic = call_visual
            .debug_bounds(MIC_CONTROLS)
            .expect("mic controls rendered");
        let chevron = point(mic.right() - px(6.), mic.center().y);
        call_visual.simulate_click(chevron, Default::default());
        collect(&mut call_visual, Some(MIC_LEVEL_TAG));
        let menu = call_visual.debug_bounds(MENU).expect("mic menu open");
        let meter = call_visual
            .debug_bounds(MIC_LEVEL_TAG)
            .expect("mic level row rendered");
        let mut found = Vec::new();
        if !contains(menu, meter) {
            found.push(format!(
                "level row {} leaves the menu {}",
                describe(meter),
                describe(menu)
            ));
        }
        let rows = menu_rows(&mut call_visual);
        let own = rows
            .iter()
            .find(|row| contains(row.item, meter))
            .map(|row| row.index);
        assert!(own.is_some(), "the level row sits in a menu row");
        for row in rows.iter().filter(|row| Some(row.index) != own) {
            if overlaps(row.item, meter) {
                found.push(format!(
                    "level row {} overlaps menu row {} {}",
                    describe(meter),
                    row.index,
                    describe(row.item)
                ));
            }
        }
        let above = rows
            .iter()
            .filter(|row| row.item.bottom() <= meter.top())
            .count();
        assert!(above >= 4, "the level row sits under the microphones");
        assert!(found.is_empty(), "{}", found.join("\n"));
        // The first key stops at the speaker label, the later ones pass over labels: Default
        // device, the headset, the volume, Default device, the two microphones, and past the
        // level row the automatic sensitivity switch.
        for _ in 0..8 {
            call_visual.simulate_keystrokes("down");
        }
        // The pointer resting on the level row does not take the pick away.
        call_visual.simulate_mouse_move(meter.center(), None, Default::default());
        call_visual.simulate_keystrokes("enter");
        call_visual.run_until_parked();
        let picked = visual.update(|_, cx| app.read(cx).call_mic.auto_gain);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.call = None;
                cx.notify();
            })
        });
        assert!(
            !picked,
            "arrow keys and the pointer must pass over the level row"
        );
    }

    #[gpui_kit::test]
    fn the_typing_bubble_stays_put_when_an_own_message_arrives(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(520.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(REACTION_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TYPING_TAG));
        collect(&mut visual, None);
        let resting = visual
            .debug_bounds(TYPING_TAG)
            .expect("typing bubble")
            .bottom();
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let record = store::MessageRecord {
                    conversation_id: REACTION_CHAT.to_owned(),
                    message_id: "guard-own".to_owned(),
                    sender_id: Some(demo::DEMO_USER_ID.to_owned()),
                    sender_name: Some("Me".to_owned()),
                    created_at: chrono::Utc::now().max(demo::at(0, 10, 48)),
                    body_html: "<p>Sent while Mara types</p>".to_owned(),
                    links_json: "[]".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: "[]".to_owned(),
                    mentions_json: "[]".to_owned(),
                    ..Default::default()
                };
                state
                    .store
                    .upsert_messages(&[record])
                    .expect("store message");
                state.typing.start(
                    REACTION_CHAT,
                    demo::MARA_ID,
                    "Mara Lindqvist",
                    std::time::Instant::now(),
                    chrono::Utc::now() + chrono::Duration::days(1),
                );
                state.apply(
                    crate::backend::BackendEvent::Core(teams_core::CoreEvent::MessagesChanged {
                        conversation_id: REACTION_CHAT.to_owned(),
                    }),
                    cx,
                );
            })
        });
        let mut bottoms = Vec::new();
        for _ in 0..12 {
            visual.executor().advance_clock(Duration::from_millis(16));
            visual.run_until_parked();
            visual.update(|window, cx| window.render_frame(cx));
            bottoms.push(
                visual
                    .debug_bounds(TYPING_TAG)
                    .map(|bounds| f32::from(bounds.bottom())),
            );
        }
        let positions: Vec<f32> = bottoms
            .iter()
            .map(|bottom| bottom.expect("typing bubble"))
            .collect();
        let steps: Vec<f32> = positions
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .filter(|step| step.abs() > 0.5)
            .collect();
        let reversals = steps
            .windows(2)
            .filter(|pair| pair[0].signum() != pair[1].signum())
            .count();
        assert_eq!(reversals, 0, "resting {resting:?}, frames {positions:?}");
    }

    #[gpui_kit::test]
    fn a_chat_with_someone_of_another_organization_says_external(cx: &mut TestAppContext) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state
                    .directory
                    .external
                    .insert(demo::MARA_ID.to_owned(), Some("Example Corp".to_owned()));
                state.select(Selection::Chat(REACTION_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TIMELINE_TAG));
        collect(&mut visual, None);
        assert!(
            visual
                .debug_bounds(crate::views::conversation::chat_header_actions::EXTERNAL_BADGE)
                .is_some()
        );
    }

    #[gpui_kit::test]
    fn the_time_of_a_short_own_message_with_a_reaction_stays_in_its_bubble(
        cx: &mut TestAppContext,
    ) {
        const SHORT_CHAT: &str = "demo-chat-priya";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let reactions = vec![teams_core::ReactionInfo {
                    reaction_type: "like".to_owned(),
                    user_id: Some(demo::MARA_ID.to_owned()),
                    user_name: Some("Mara Lindqvist".to_owned()),
                    created_at: Some(chrono::Utc::now()),
                }];
                let record = store::MessageRecord {
                    conversation_id: SHORT_CHAT.to_owned(),
                    message_id: "guard-short".to_owned(),
                    sender_id: Some(demo::DEMO_USER_ID.to_owned()),
                    sender_name: Some("Me".to_owned()),
                    created_at: chrono::Utc::now().max(demo::at(0, 10, 48)),
                    body_html: "<p>danke</p>".to_owned(),
                    links_json: "[]".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: serde_json::to_string(&reactions).expect("reactions"),
                    mentions_json: "[]".to_owned(),
                    ..Default::default()
                };
                state
                    .store
                    .upsert_messages(&[record])
                    .expect("store message");
                state.select(Selection::Chat(SHORT_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TIMELINE_TAG));
        collect(&mut visual, None);
        let pairs: Vec<(Bounds<Pixels>, Bounds<Pixels>)> = BUBBLE_TAGS
            .iter()
            .zip(BUBBLE_META_TAGS)
            .filter_map(|(bubble, meta)| {
                Some((visual.debug_bounds(bubble)?, visual.debug_bounds(meta)?))
            })
            .collect();
        let (bubble, meta) = pairs
            .iter()
            .max_by(|left, right| f32::from(left.0.top()).total_cmp(&f32::from(right.0.top())))
            .expect("the newest bubble and its time");
        assert_eq!(
            f32::from(bubble.right() - meta.right()),
            8.,
            "time {meta:?} is not 8 px inside its bubble {bubble:?}"
        );
    }

    #[gpui_kit::test]
    fn a_new_message_never_opens_a_gap_between_the_rows_above(cx: &mut TestAppContext) {
        const GAP_CHAT: &str = "demo-chat-priya";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(GAP_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TIMELINE_TAG));
        collect(&mut visual, None);
        let bubble_positions = |visual: &mut VisualTestContext| -> Vec<(usize, f32, f32)> {
            BUBBLE_TAGS
                .iter()
                .enumerate()
                .filter_map(|(index, tag)| {
                    visual
                        .debug_bounds(tag)
                        .map(|bounds| (index, f32::from(bounds.top()), f32::from(bounds.bottom())))
                })
                .collect()
        };
        let before = bubble_positions(&mut visual);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let record = store::MessageRecord {
                    conversation_id: GAP_CHAT.to_owned(),
                    message_id: "guard-new".to_owned(),
                    sender_id: Some(demo::PRIYA_ID.to_owned()),
                    sender_name: Some("Priya Nair".to_owned()),
                    created_at: chrono::Utc::now().max(demo::at(0, 10, 48)),
                    body_html: "<p>Fresh message</p>".to_owned(),
                    links_json: "[]".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: "[]".to_owned(),
                    mentions_json: "[]".to_owned(),
                    ..Default::default()
                };
                state
                    .store
                    .upsert_messages(&[record])
                    .expect("store message");
                state.apply(
                    crate::backend::BackendEvent::Core(teams_core::CoreEvent::MessagesChanged {
                        conversation_id: GAP_CHAT.to_owned(),
                    }),
                    cx,
                );
            })
        });
        let mut frames = Vec::new();
        for _ in 0..12 {
            visual.executor().advance_clock(Duration::from_millis(16));
            visual.run_until_parked();
            visual.update(|window, cx| window.render_frame(cx));
            frames.push(bubble_positions(&mut visual));
        }
        let spacing = |positions: &[(usize, f32, f32)]| -> Vec<(usize, f32)> {
            positions
                .windows(2)
                .map(|pair| (pair[1].0, pair[1].1 - pair[0].2))
                .collect()
        };
        let resting = spacing(&before);
        let found: Vec<String> = frames
            .iter()
            .enumerate()
            .flat_map(|(frame, positions)| {
                let resting = resting.clone();
                spacing(positions)
                    .into_iter()
                    .filter_map(move |(index, gap)| {
                        let expected = resting.iter().find(|(known, _)| *known == index)?.1;
                        ((gap - expected).abs() > TOLERANCE).then(|| {
                            format!(
                                "frame {frame}: gap above bubble {index} is {gap}, was {expected}"
                            )
                        })
                    })
            })
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// A table message with `columns` columns of long words, in a window `window` wide.
    fn open_table_chat(cx: &mut TestAppContext, columns: usize, window: f32) -> VisualTestContext {
        const CHAT: &str = "demo-chat-priya";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(window), px(800.)));
        let cell = |tag: &str, n: usize| {
            format!("<{tag}>{tag}{n} words that keep going for a while</{tag}>")
        };
        let head: String = (0..columns).map(|n| cell("th", n)).collect();
        let body: String = (0..columns).map(|n| cell("td", n)).collect();
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let record = store::MessageRecord {
                    conversation_id: CHAT.to_owned(),
                    message_id: "wide-table".to_owned(),
                    sender_id: Some("someone-else".to_owned()),
                    sender_name: Some("Priya".to_owned()),
                    created_at: chrono::Utc::now().max(demo::at(0, 10, 48)),
                    body_html: format!("<table><thead><tr>{head}</tr></thead><tbody><tr>{body}</tr></tbody></table>"),
                    links_json: "[]".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: "[]".to_owned(),
                    mentions_json: "[]".to_owned(),
                    ..Default::default()
                };
                state.store.upsert_messages(&[record]).expect("store message");
                state.select(Selection::Chat(CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TABLE_TAG));
        visual
    }

    #[gpui_kit::test]
    fn a_wide_table_scrolls_sideways(cx: &mut TestAppContext) {
        let mut visual = open_table_chat(cx, 40, 900.);
        let viewport = visual.debug_bounds(TABLE_SCROLL_TAG).expect("scroll area");
        let table = visual.debug_bounds(TABLE_TAG).expect("table");
        assert!(viewport.right() <= px(900.));
        assert!(table.right() > viewport.right());

        visual.simulate_event(ScrollWheelEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-80.))),
            ..Default::default()
        });
        collect(&mut visual, None);
        let viewport = visual.debug_bounds(TABLE_SCROLL_TAG).expect("scroll area");
        let after_vertical = visual.debug_bounds(TABLE_TAG).expect("table");
        assert_eq!(after_vertical.left(), table.left());

        visual.simulate_event(ScrollWheelEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(viewport.right() - table.right(), px(0.))),
            ..Default::default()
        });
        collect(&mut visual, None);
        let scrolled = visual.debug_bounds(TABLE_TAG).expect("table");
        assert!(
            scrolled.left() < table.left(),
            "the table must scroll sideways"
        );
        assert!((scrolled.right() - viewport.right()).abs() <= px(1.));
    }

    #[gpui_kit::test]
    fn a_long_code_line_scrolls_sideways(cx: &mut TestAppContext) {
        let mut visual = open_code_chat(cx, &format!("{}\nshort", "x".repeat(300)));
        let block = visual.debug_bounds(CODE_BLOCK_TAG).expect("code block");
        let lines = visual.debug_bounds(CODE_LINES_TAG).expect("code lines");
        assert!(
            lines.size.width > block.size.width,
            "the long line keeps its width instead of being squeezed: lines {lines:?} block {block:?}"
        );
        visual.simulate_event(ScrollWheelEvent {
            position: point(lines.left() + px(40.), lines.center().y),
            delta: ScrollDelta::Pixels(point(px(-50.), px(0.))),
            ..Default::default()
        });
        collect(&mut visual, None);
        let scrolled = visual.debug_bounds(CODE_LINES_TAG).expect("code lines");
        assert!(
            scrolled.left() < lines.left(),
            "a sideways wheel scrolls the code: before {lines:?} after {scrolled:?}"
        );
    }

    /// `lines` short lines of code.
    fn code_of(lines: usize) -> String {
        (1..=lines)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Opens the demo chat with one stored message holding a code block with this `code`.
    fn open_code_chat(cx: &mut TestAppContext, code: &str) -> VisualTestContext {
        const CHAT: &str = "demo-chat-priya";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let record = store::MessageRecord {
                    conversation_id: CHAT.to_owned(),
                    message_id: "tall-code".to_owned(),
                    sender_id: Some(demo::DEMO_USER_ID.to_owned()),
                    sender_name: Some("Me".to_owned()),
                    // Newer than every demo message, so the block is the last row and the chat
                    // sits at its end.
                    created_at: chrono::Utc::now().max(demo::at(0, 10, 48)),
                    body_html: format!("<pre><code>{code}</code></pre>"),
                    links_json: "[]".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: "[]".to_owned(),
                    mentions_json: "[]".to_owned(),
                    ..Default::default()
                };
                state
                    .store
                    .upsert_messages(&[record])
                    .expect("store message");
                state.select(Selection::Chat(CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(CODE_LINES_TAG));
        visual
    }

    fn wheel_over_code(visual: &mut VisualTestContext, delta: f32) {
        let body = visual.debug_bounds(CODE_BODY_TAG).expect("code body");
        visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        collect(visual, None);
    }

    #[gpui_kit::test]
    fn a_tall_code_block_stops_at_372px_and_scrolls(cx: &mut TestAppContext) {
        let mut visual = open_code_chat(cx, &code_of(40));
        let body = visual.debug_bounds(CODE_BODY_TAG).expect("code body");
        assert!(
            (f32::from(body.size.height) - 372.).abs() < TOLERANCE,
            "a 40 line block is capped: {body:?}"
        );
        let lines = visual.debug_bounds(CODE_LINES_TAG).expect("code lines");
        wheel_over_code(&mut visual, -100.);
        let scrolled = visual.debug_bounds(CODE_LINES_TAG).expect("code lines");
        assert!(
            scrolled.top() < lines.top() - px(50.),
            "the wheel scrolls the code: before {lines:?} after {scrolled:?}"
        );
    }

    #[gpui_kit::test]
    fn a_short_code_block_keeps_its_height(cx: &mut TestAppContext) {
        let mut visual = open_code_chat(cx, &code_of(3));
        let body = visual.debug_bounds(CODE_BODY_TAG).expect("code body");
        let lines = visual.debug_bounds(CODE_LINES_TAG).expect("code lines");
        let line = f32::from(lines.size.height) / 3.;
        assert!(line > 10., "three lines of text: {lines:?}");
        // Three lines plus the 8px above and below.
        assert!(
            (f32::from(body.size.height) - (3. * line + 16.)).abs() < TOLERANCE,
            "a 3 line block is as high as its lines: {body:?} {lines:?}"
        );
    }

    #[gpui_kit::test]
    fn the_chat_stays_put_when_a_code_block_is_at_its_edge(cx: &mut TestAppContext) {
        let mut visual = open_code_chat(cx, &code_of(40));
        // The chat sits at its end, so only a wheel up could move it. The block starts at its top
        // edge: a wheel up there must still not reach the chat, which has history above.
        let block = visual.debug_bounds(CODE_BLOCK_TAG).expect("block").top();
        let lines = visual.debug_bounds(CODE_LINES_TAG).expect("lines").top();
        wheel_over_code(&mut visual, 100.);
        assert_eq!(
            visual.debug_bounds(CODE_BLOCK_TAG).expect("block").top(),
            block,
            "the chat did not move"
        );
        assert_eq!(
            visual.debug_bounds(CODE_LINES_TAG).expect("lines").top(),
            lines,
            "the block stayed at its top"
        );
    }

    #[gpui_kit::test]
    fn the_chat_scrolls_over_a_short_code_block(cx: &mut TestAppContext) {
        let mut visual = open_code_chat(cx, &code_of(3));
        let block = visual.debug_bounds(CODE_BLOCK_TAG).expect("block").top();
        wheel_over_code(&mut visual, 100.);
        let moved = visual.debug_bounds(CODE_BLOCK_TAG).expect("block").top();
        assert!(moved > block, "the chat moved: {block:?} to {moved:?}");
    }

    fn inside_horizontally(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
        let tolerance = px(TOLERANCE);
        inner.left() >= outer.left() - tolerance && inner.right() <= outer.right() + tolerance
    }

    fn scroll_sidebar(visual: &mut VisualTestContext, delta: f32) {
        let sidebar = visual.debug_bounds(SIDEBAR).expect("sidebar rendered");
        visual.simulate_event(ScrollWheelEvent {
            position: sidebar.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
    }

    #[gpui_kit::test]
    fn chat_list_line_shows_only_while_scrolled(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            collect(&mut visual, None);
            scroll_sidebar(&mut visual, 100_000.);
            let tags = collect(&mut visual, None);
            assert!(
                visual.debug_bounds(SIDEBAR_SCROLL_DIVIDER).is_none(),
                "chat list at its top must not show the line at {width}x{height}"
            );
            scroll_sidebar(&mut visual, -120.);
            let scrolled = collect(&mut visual, Some(SIDEBAR_SCROLL_DIVIDER));
            let sidebar = visual.debug_bounds(SIDEBAR).expect("sidebar rendered");
            let line = visual
                .debug_bounds(SIDEBAR_SCROLL_DIVIDER)
                .expect("scrolled chat list shows the line");
            assert!(
                line.top() > sidebar.top() + px(TOLERANCE),
                "the line sits under the Chats header, not on the island edge: {} in {}",
                describe(line),
                describe(sidebar)
            );
            let found: Vec<String> = violations(&scrolled, window, &[SIDEBAR_SCROLL_DIVIDER])
                .into_iter()
                .chain(violations(&tags, window, &[]))
                .map(|(key, message)| format!("chat-list@{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
            scroll_sidebar(&mut visual, 100_000.);
            collect(&mut visual, None);
            assert!(
                visual.debug_bounds(SIDEBAR_SCROLL_DIVIDER).is_none(),
                "the line goes away once the chat list is back at its top"
            );
        }
    }

    #[gpui_kit::test]
    fn header_tabs_sit_above_the_header_line(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(RECAP_MEETING_CHAT.to_owned()), cx)
                })
            });
            let tags = collect(&mut visual, Some(RECAP_TAB));
            let main = visual.debug_bounds(MAIN).expect("main island rendered");
            let tab = visual.debug_bounds(RECAP_TAB).expect("recap tab rendered");
            let line = visual
                .debug_bounds(HEADER_DIVIDER)
                .expect("the header line is always shown");
            let near = |first: Pixels, second: Pixels| f32::from(first - second).abs() <= TOLERANCE;
            assert!(
                tab.top() >= main.top() && near(tab.bottom(), line.top()),
                "tab {} must sit in the top bar above the line {}",
                describe(tab),
                describe(line)
            );
            let found: Vec<String> = violations(&tags, window, &[HEADER_DIVIDER, RECAP_TAB])
                .into_iter()
                .map(|(key, message)| format!("header@{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    #[gpui_kit::test]
    fn only_a_meeting_chat_has_the_whiteboard_tab_after_the_recap(cx: &mut TestAppContext) {
        const BOARD_TAB: &str = "shell/islands/main/whiteboard-tab";
        const MESSAGE_BOX_BUTTON: &str = "composer/fun";
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let select = |chat: &str, visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(chat.into()), cx)
                })
            });
            collect(visual, None);
            visual.debug_bounds(BOARD_TAB)
        };
        assert!(select("demo-chat-mara", &mut visual).is_none());
        let tab = select(RECAP_MEETING_CHAT, &mut visual).expect("whiteboard tab");
        let recap = visual.debug_bounds(RECAP_TAB).expect("recap tab");
        assert!(recap.right() <= tab.left());
        assert!(visual.debug_bounds(MESSAGE_BOX_BUTTON).is_some());
        visual.simulate_click(tab.center(), Default::default());
        collect(&mut visual, None);
        assert!(visual.debug_bounds(MESSAGE_BOX_BUTTON).is_none());
    }

    #[gpui_kit::test]
    fn recap_tab_stays_inside_the_main_island(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(RECAP_MEETING_CHAT.to_owned()), cx)
                })
            });
            collect(&mut visual, Some(RECAP_TAB));
            let tab = visual.debug_bounds(RECAP_TAB).expect("recap tab rendered");
            visual.simulate_click(tab.center(), Default::default());
            let tags = collect(&mut visual, Some(RECAP_REGION));
            let mut expected = GUARDED.to_vec();
            expected.extend([RECAP_TAB, RECAP_REGION]);
            let found: Vec<String> = violations(&tags, window, &expected)
                .into_iter()
                .map(|(key, message)| format!("recap@{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    #[gpui_kit::test]
    fn a_recap_opens_once_in_its_own_window_and_leaves_the_chat_unread(cx: &mut TestAppContext) {
        use crate::views::recap_tab::RECAP_POP_OUT_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let select = |chat: &str, visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(chat.into()), cx)
                })
            })
        };
        select(RECAP_MEETING_CHAT, &mut visual);
        collect(&mut visual, Some(RECAP_TAB));
        let tab = visual.debug_bounds(RECAP_TAB).expect("recap tab");
        visual.simulate_click(tab.center(), Default::default());
        let press = |visual: &mut VisualTestContext| {
            collect(visual, Some(RECAP_POP_OUT_TAG));
            let button = visual.debug_bounds(RECAP_POP_OUT_TAG).expect("button");
            visual.simulate_click(button.center(), Default::default());
            visual.run_until_parked();
        };
        press(&mut visual);
        press(&mut visual);
        let others = visual.update(|window, cx| {
            let main = window.window_handle();
            let windows = cx.windows().into_iter();
            windows.filter(|other| *other != main).collect::<Vec<_>>()
        });
        assert_eq!(others.len(), 1);
        select("demo-chat-mara", &mut visual);
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.mark_chat_unread(RECAP_MEETING_CHAT, cx)
            })
        });
        let mut recap = VisualTestContext::from_window(others[0], &visual);
        for (width, height) in [(760., 820.), (420., 480.)] {
            recap.simulate_resize(size(px(width), px(height)));
            recap.update(|window, _| window.activate_window());
            collect(&mut recap, Some(RECAP_REGION));
            let region = recap.debug_bounds(RECAP_REGION).expect("the recap");
            assert!(region.right() <= px(width) && region.bottom() <= px(height));
            assert!(region.size.height >= px(height - 60.));
            assert!(recap.debug_bounds(RECAP_POP_OUT_TAG).is_none());
        }
        let store = visual.update(|_, cx| state.read(cx).store.clone());
        assert!(store.chat(RECAP_MEETING_CHAT).unwrap().unwrap().unread);
    }

    // Devices opens a camera preview; the effects worker schedules onto the
    // deterministic test scheduler and trips "Your test is not deterministic".
    #[gpui_kit::test]
    fn settings_dialog_keeps_its_inset_at_every_size(cx: &mut TestAppContext) {
        let sections: Vec<_> = SETTINGS_SECTIONS
            .into_iter()
            .filter(|section| *section != SettingsSection::Devices)
            .collect();
        check_settings_dialog(cx, &sections);
    }

    #[gpui_kit::test]
    fn settings_dialog_keeps_its_inset_in_french(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        let sections: Vec<_> = SETTINGS_SECTIONS
            .into_iter()
            .filter(|section| *section != SettingsSection::Devices)
            .collect();
        check_settings_dialog(cx, &sections);
    }

    #[gpui_kit::test]
    fn settings_dialog_keeps_its_inset_in_the_teams_scheme(cx: &mut TestAppContext) {
        crate::theme::set_thread_scheme(Some("teams"));
        check_settings_dialog(cx, &[SettingsSection::Appearance, SettingsSection::General]);
        crate::theme::set_thread_scheme(None);
    }

    #[gpui_kit::test]
    fn settings_dialog_keeps_its_inset_in_the_light_theme(cx: &mut TestAppContext) {
        crate::theme::set_thread_shade(Some(crate::theme::Shade::Light));
        check_settings_dialog(cx, &[SettingsSection::Appearance, SettingsSection::General]);
        crate::theme::set_thread_shade(None);
    }

    fn check_settings_dialog(cx: &mut TestAppContext, sections: &[SettingsSection]) {
        let (handle, state) = mount_with(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES.into_iter().chain([(960., 640.)]) {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            let metrics = metrics(width, height);
            let (inset, side) = (metrics.inset, (width - metrics.width) / 2.);
            let label_sizes = NAV_LABEL_SIZES.contains(&(width, height));
            for &section in sections {
                visual
                    .update(|_, cx| state.update(cx, |state, cx| state.open_settings(section, cx)));
                let tags = collect(&mut visual, Some(SETTINGS_TAGS[0]));
                let mut found: Vec<(String, String)> = violations(&tags, window, SETTINGS_TAGS)
                    .into_iter()
                    .filter(|(key, _)| key.starts_with("settings"))
                    .chain(inset_violations(&tags, INSET_RULES))
                    .collect();
                if label_sizes {
                    found.extend(nav_label_violations(&mut visual));
                }
                let scrolled_exempt = SCROLLED_INSET_ALLOWLIST
                    .iter()
                    .any(|(exempt, _)| *exempt == section);
                if !scrolled_exempt {
                    found.extend(scrolled_inset_violation(&mut visual));
                }
                let found: Vec<String> = found
                    .into_iter()
                    .map(|(key, message)| format!("{section:?}@{width}x{height}:{key}: {message}"))
                    .collect();
                assert!(found.is_empty(), "{}", found.join("\n"));
                let dialog = visual
                    .debug_bounds(SETTINGS_TAGS[0])
                    .expect("settings dialog");
                let edges = [
                    f32::from(dialog.left()),
                    f32::from(dialog.top()),
                    width - f32::from(dialog.right()),
                    height - f32::from(dialog.bottom()),
                ];
                assert!(
                    edges
                        .iter()
                        .zip([side, inset, side, inset])
                        .all(|(edge, expected)| (edge - expected).abs() <= TOLERANCE),
                    "{section:?}@{width}x{height}: dialog edges {edges:?}, expected {side} and {inset}"
                );
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui_kit::test]
    fn settings_user_agent_wraps_buttons_at_narrow_width(cx: &mut TestAppContext) {
        struct ResetUserAgent;
        impl Drop for ResetUserAgent {
            fn drop(&mut self) {
                crate::settings::set_thread_saved_user_agent(None);
            }
        }
        let _locale = crate::i18n::locale_test_lock();
        let _reset = ResetUserAgent;
        crate::settings::set_thread_saved_user_agent(Some(Some(
            "Mozilla/5.0 Custom/1.0".to_owned(),
        )));

        for locale in ["en", "fr"] {
            app_base::ui_locale::apply_locale(locale);
            let (handle, state) = mount_with(cx, true);
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_resize(size(px(640.), px(480.)));
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.open_settings(SettingsSection::General, cx)
                })
            });
            collect(&mut visual, Some("settings/general/user-agent-reset"));
            let row = visual
                .debug_bounds("settings/general/user-agent-row")
                .expect("user-agent row");
            let input = visual
                .debug_bounds("settings/general/user-agent-input")
                .expect("user-agent input");
            let save = visual
                .debug_bounds("settings/general/user-agent-save")
                .expect("user-agent save button");
            let reset = visual
                .debug_bounds("settings/general/user-agent-reset")
                .expect("user-agent reset button");
            let input_width = f32::from(input.size.width);
            assert!(
                input_width >= 160.,
                "{locale}: user-agent input squeezed to {input_width}px in row {}",
                describe(row)
            );
            assert!(
                save.top() >= input.bottom() - px(1.) && reset.top() >= input.bottom() - px(1.),
                "{locale}: buttons should wrap below input; input={}, save={}, reset={}",
                describe(input),
                describe(save),
                describe(reset)
            );
            for (name, button) in [("save", save), ("reset", reset)] {
                assert!(
                    button.left() >= row.left() - px(1.) && button.right() <= row.right() + px(1.),
                    "{locale}: {name} button {} overflows row {}",
                    describe(button),
                    describe(row)
                );
            }
            let separate = save.right() <= reset.left() + px(1.)
                || reset.right() <= save.left() + px(1.)
                || save.bottom() <= reset.top() + px(1.)
                || reset.bottom() <= save.top() + px(1.);
            assert!(
                separate,
                "{locale}: save {} and reset {} overlap",
                describe(save),
                describe(reset)
            );
        }
    }

    #[gpui_kit::test]
    fn downloads_dialog_shows_progress_saved_and_failed_rows(cx: &mut TestAppContext) {
        use crate::downloads::DownloadKey;

        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some("shell/title-bar/settings-more"));
        assert!(
            visual
                .debug_bounds(crate::views::downloads_dialog::DOWNLOADS_BUTTON_TAG)
                .is_none(),
            "the title bar shows Downloads before anything was downloaded"
        );
        open_downloads_popover(&mut visual, &state);
        visual.update(|window, cx| window.render_frame(cx));
        let dialog = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("downloads dialog");
        let more = visual
            .debug_bounds("shell/title-bar/settings-more")
            .expect("settings and more rendered");
        assert!(
            dialog.top() >= more.bottom() && (dialog.right() - more.right()).abs() <= px(1.),
            "downloads {} does not hang below settings and more {}",
            describe(dialog),
            describe(more)
        );
        let empty = visual
            .debug_bounds(DOWNLOADS_EMPTY_TAG)
            .expect("empty downloads hint");
        assert!(f32::from(empty.bottom() - empty.top()) > 0.);
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                let saving = DownloadKey::new("chat-1", "m1", "https://example.invalid/a.pdf");
                state.begin_download(saving.clone(), "a.pdf", "Design", cx);
                state.set_download_progress(&saving, 42, cx);
                let saved = DownloadKey::new("chat-2", "m2", "https://example.invalid/b.pdf");
                state.begin_download(saved.clone(), "b.pdf", "Weekly sync", cx);
                state.finish_download(&saved, Ok(std::path::PathBuf::from("/tmp/b.pdf")), cx);
                let failed = DownloadKey::new("chat-3", "m3", "https://example.invalid/c.pdf");
                state.begin_download(failed.clone(), "c.pdf", "Design", cx);
                state.finish_download(&failed, Err("HTTP 500".to_owned()), cx);
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        let dialog = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("downloads dialog");
        assert!(f32::from(dialog.right() - dialog.left()) > 0.);
        assert!(visual.debug_bounds(DOWNLOADS_EMPTY_TAG).is_none());
        for index in 0..3 {
            let row = downloads_row_selector(index);
            let bounds = visual
                .debug_bounds(Box::leak(row.into_boxed_str()))
                .unwrap_or_else(|| panic!("download row {index} did not render"));
            assert!(
                f32::from(bounds.bottom() - bounds.top()) > 0.,
                "download row {index} has no height"
            );
        }
        assert!(visual.debug_bounds("downloads-close").is_some());
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(visual.debug_bounds(DOWNLOADS_DIALOG_TAG).is_none());
    }

    #[gpui_kit::test]
    fn title_bar_downloads_button_leaves_ten_seconds_after_the_last_download(
        cx: &mut TestAppContext,
    ) {
        use crate::downloads::DownloadKey;
        use crate::views::downloads_dialog::DOWNLOADS_BUTTON_TAG;

        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        let key = DownloadKey::new("chat-1", "m1", "https://example.invalid/a.pdf");
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.begin_download(key.clone(), "a.pdf", "Design", cx);
            })
        });
        collect(&mut visual, Some(DOWNLOADS_BUTTON_TAG));
        assert!(visual.debug_bounds(DOWNLOADS_BUTTON_TAG).is_some());
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.finish_download(&key, Ok(std::path::PathBuf::from("/tmp/a.pdf")), cx);
            })
        });
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(9));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual.debug_bounds(DOWNLOADS_BUTTON_TAG).is_some(),
            "Downloads left the title bar before 10 s"
        );
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(
            visual.debug_bounds(DOWNLOADS_BUTTON_TAG).is_none(),
            "Downloads stayed in the title bar after 10 s"
        );
    }

    #[gpui_kit::test]
    fn a_starting_download_shows_the_list_for_three_seconds_without_focus(cx: &mut TestAppContext) {
        use crate::downloads::DownloadKey;
        use crate::views::downloads_dialog::{DOWNLOADS_BUTTON_TAG, DOWNLOADS_PEEK_TAG};

        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.run_until_parked();
        let focused_before = visual.update(|window, cx| window.focused(cx));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                let key = DownloadKey::new("chat-1", "m1", "https://example.invalid/a.pdf");
                state.begin_download(key, "a.pdf", "Design", cx);
            })
        });
        collect(&mut visual, Some(DOWNLOADS_PEEK_TAG));
        let button = visual
            .debug_bounds(DOWNLOADS_BUTTON_TAG)
            .expect("Downloads in the title bar");
        let peek = visual
            .debug_bounds(DOWNLOADS_PEEK_TAG)
            .expect("the list shows when a download starts");
        assert!(
            peek.top() >= button.bottom() && (peek.right() - button.right()).abs() <= px(1.),
            "list {} does not hang below Downloads {}",
            describe(peek),
            describe(button)
        );
        assert_eq!(
            visual.update(|window, cx| window.focused(cx)),
            focused_before,
            "the list took focus"
        );
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(3));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        assert!(visual.debug_bounds(DOWNLOADS_PEEK_TAG).is_none());
        assert!(visual.debug_bounds(DOWNLOADS_BUTTON_TAG).is_some());
    }

    #[gpui_kit::test]
    fn downloads_opens_from_the_menu_and_from_the_title_bar_button(cx: &mut TestAppContext) {
        use crate::downloads::DownloadKey;
        use crate::views::downloads_dialog::DOWNLOADS_BUTTON_TAG;

        const MORE: &str = "shell/title-bar/settings-more";
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, Some(MORE));
        let more = visual.debug_bounds(MORE).expect("settings and more");
        click_at(&mut visual, more.center());
        let downloads_item: &'static str = Box::leak(menu_item_selector(1).into_boxed_str());
        collect(&mut visual, Some(downloads_item));
        let item = visual
            .debug_bounds(downloads_item)
            .expect("Downloads in the ... menu");
        click_at(&mut visual, item.center());
        visual.update(|window, cx| window.render_frame(cx));
        let dialog = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("the menu item opens the list");
        assert!(dialog.top() >= more.bottom());
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                let key = DownloadKey::new("chat-1", "m1", "https://example.invalid/a.pdf");
                state.begin_download(key, "a.pdf", "Design", cx);
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        let still = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("the list stays open");
        assert!(
            still.origin == dialog.origin && still.right() == dialog.right(),
            "a starting download moved the open list from {} to {}",
            describe(dialog),
            describe(still)
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        collect(&mut visual, Some(DOWNLOADS_BUTTON_TAG));
        let button = visual
            .debug_bounds(DOWNLOADS_BUTTON_TAG)
            .expect("Downloads in the title bar once the list closed");
        click_at(&mut visual, button.center());
        visual.update(|window, cx| window.render_frame(cx));
        let dialog = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("the title bar button opens the list");
        assert!(dialog.top() >= button.bottom());
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(60));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        let after = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("the list stays open");
        assert!(
            after.origin == dialog.origin,
            "the open list moved from {} to {} when its button's time ran out",
            describe(dialog),
            describe(after)
        );
    }

    fn click_at(visual: &mut VisualTestContext, position: gpui_kit::Point<Pixels>) {
        visual.simulate_mouse_down(position, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
        visual.run_until_parked();
    }

    #[gpui_kit::test]
    fn downloads_dialog_fits_minimum_window_with_long_history(cx: &mut TestAppContext) {
        use crate::downloads::DownloadKey;

        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(640.), px(480.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                for index in 0..15 {
                    let key = DownloadKey::new(
                        "chat-1",
                        &format!("m{index}"),
                        &format!("https://example.invalid/{index}.pdf"),
                    );
                    state.begin_download(key.clone(), &format!("{index}.pdf"), "Design", cx);
                    state.finish_download(
                        &key,
                        Ok(std::path::PathBuf::from(format!("/tmp/{index}.pdf"))),
                        cx,
                    );
                }
            });
        });
        open_downloads_popover(&mut visual, &state);
        visual.update(|window, cx| window.render_frame(cx));
        let dialog = visual
            .debug_bounds(DOWNLOADS_DIALOG_TAG)
            .expect("downloads dialog");
        assert!(f32::from(dialog.top()) >= 0., "dialog top is off-screen");
        assert!(
            f32::from(dialog.bottom()) <= 480.,
            "dialog bottom is off-screen"
        );
        let close = visual
            .debug_bounds("downloads-close")
            .expect("downloads close button");
        assert!(f32::from(close.top()) >= 0.);
        assert!(f32::from(close.bottom()) <= 480.);
    }

    fn open_downloads_popover(visual: &mut VisualTestContext, state: &Entity<AppState>) {
        visual.update(|_, cx| state.update(cx, |state, cx| state.set_downloads_open(true, cx)));
        visual.run_until_parked();
    }

    const NAV_LABEL_SIZES: [(f32, f32); 3] = [(960., 640.), (1280., 800.), (1920., 1080.)];

    fn nav_label_violations(visual: &mut VisualTestContext) -> Vec<(String, String)> {
        let Some(nav) = visual.debug_bounds(SETTINGS_NAV) else {
            return vec![(SETTINGS_NAV.to_owned(), "not rendered".to_owned())];
        };
        let mut found = Vec::new();
        for section in SETTINGS_SECTIONS {
            let label_path: &'static str = Box::leak(label_selector(section).into_boxed_str());
            let item_path: &'static str = if section == SettingsSection::About {
                SETTINGS_NAV_ABOUT
            } else if section == SettingsSection::Help {
                SETTINGS_NAV_HELP
            } else {
                Box::leak(item_selector(section).into_boxed_str())
            };
            let (Some(label_bounds), Some(item)) = (
                visual.debug_bounds(label_path),
                visual.debug_bounds(item_path),
            ) else {
                if section != SettingsSection::Agents {
                    found.push((label_path.to_owned(), "not rendered".to_owned()));
                }
                continue;
            };
            let text = label(section);
            let text_width = visual.update(|window, _| {
                let run = window.text_style().to_run(text.len());
                f32::from(
                    window
                        .text_system()
                        .shape_line(text.clone().into(), px(NAV_LABEL_SIZE), &[run], None)
                        .width,
                )
            });
            let label_width = f32::from(label_bounds.size.width);
            let label_height = f32::from(label_bounds.size.height);
            if text_width > label_width + TOLERANCE
                && label_height < 2. * NAV_LINE_HEIGHT - TOLERANCE
            {
                found.push((
                    label_path.to_owned(),
                    format!("{text:?} needs {text_width} px, has {label_width} px on one line: truncated"),
                ));
            }
            let outside = |inner: Bounds<Pixels>, outer: Bounds<Pixels>| {
                inner.left() < outer.left() - px(TOLERANCE)
                    || inner.right() > outer.right() + px(TOLERANCE)
                    || inner.top() < outer.top() - px(TOLERANCE)
                    || inner.bottom() > outer.bottom() + px(TOLERANCE)
            };
            if outside(label_bounds, item) {
                found.push((
                    label_path.to_owned(),
                    format!("label {label_bounds:?} outside item {item:?}"),
                ));
            }
            if item.left() < nav.left() || item.right() > nav.right() {
                found.push((
                    item_path.to_owned(),
                    format!("item {item:?} outside nav {nav:?}"),
                ));
            }
        }
        found
    }

    fn scrolled_inset_violation(visual: &mut VisualTestContext) -> Option<(String, String)> {
        let body = visual.debug_bounds(SETTINGS_BODY)?;
        let content = visual.debug_bounds(SETTINGS_CONTENT)?;
        if content.bottom() <= body.bottom() {
            return None;
        }
        visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
            ..Default::default()
        });
        collect(visual, None);
        let body = visual.debug_bounds(SETTINGS_BODY)?;
        let content = visual.debug_bounds(SETTINGS_CONTENT)?;
        inset_violation(&SCROLLED_INSET_RULE, body, content)
    }

    #[gpui_kit::test]
    fn members_popup_lines_reach_the_edges(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
                })
            });
            collect(&mut visual, Some(MEMBERS_BUTTON));
            let button = visual
                .debug_bounds(MEMBERS_BUTTON)
                .expect("members button rendered");
            visual.simulate_click(button.center(), Default::default());
            let tags = collect(&mut visual, Some(MEMBERS_TAGS[0]));
            let found: Vec<String> = violations(&tags, window, MEMBERS_TAGS)
                .into_iter()
                .filter(|(key, _)| key.starts_with("chat-members"))
                .map(|(key, message)| format!("members@{width}x{height}:{key}: {message}"))
                .collect();
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    #[gpui_kit::test]
    fn a_long_members_list_scrolls_to_its_last_person(cx: &mut TestAppContext) {
        const PEOPLE: usize = 12;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                if let Some(chat) = state
                    .sidebar
                    .chats
                    .iter_mut()
                    .find(|chat| chat.id == MEMBERS_CHAT)
                {
                    chat.members = (0..PEOPLE)
                        .map(|index| store::MemberRecord {
                            user_id: Some(format!("guard-person-{index}")),
                            display_name: format!("Person {index}"),
                        })
                        .collect();
                }
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(MEMBERS_BUTTON));
        let button = visual
            .debug_bounds(MEMBERS_BUTTON)
            .expect("members button rendered");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some("chat-members-popup/list"));
        let list = visual
            .debug_bounds("chat-members-popup/list")
            .expect("list");
        let last_row = "chat-members-popup/row-11";
        visual.simulate_event(ScrollWheelEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2_000.))),
            ..Default::default()
        });
        collect(&mut visual, None);
        let list = visual
            .debug_bounds("chat-members-popup/list")
            .expect("list");
        let last = visual.debug_bounds(last_row).expect("last person rendered");
        assert!(
            last.bottom() <= list.bottom() + px(0.5),
            "last person {last:?} below the list {list:?}"
        );
    }

    #[gpui_kit::test]
    fn the_group_name_field_keeps_typed_text_across_frames(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(GROUP_NAME_BUTTON));
        let button = visual
            .debug_bounds(GROUP_NAME_BUTTON)
            .expect("group name button rendered");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(GROUP_NAME_FORM));
        assert!(
            visual.debug_bounds(GROUP_NAME_FORM).is_some(),
            "group name form open"
        );
        visual.simulate_keystrokes("backspace x space y enter");
        visual.run_until_parked();
        let title = visual.update(|_, cx| {
            state
                .read(cx)
                .sidebar
                .chats
                .iter()
                .find(|chat| chat.id == MEMBERS_CHAT)
                .map(|chat| chat.title.clone())
        });
        assert_eq!(title.as_deref(), Some("Release planninx y"));
    }

    #[gpui_kit::test]
    fn the_group_picture_dialog_centres_the_picture_above_upload_and_save(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(GROUP_PICTURE_BUTTON));
        let button = visual
            .debug_bounds(GROUP_PICTURE_BUTTON)
            .expect("group picture button rendered");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(GROUP_PICTURE_DIALOG));
        let dialog = visual
            .debug_bounds(GROUP_PICTURE_DIALOG)
            .expect("group picture dialog open");
        let preview = visual.debug_bounds(GROUP_PICTURE_PREVIEW).expect("preview");
        let upload = visual.debug_bounds(GROUP_PICTURE_UPLOAD).expect("upload");
        let save = visual.debug_bounds(GROUP_PICTURE_SAVE).expect("save");
        let inside = |part: Bounds<Pixels>| {
            part.left() >= dialog.left() - px(TOLERANCE)
                && part.right() <= dialog.right() + px(TOLERANCE)
                && part.top() >= dialog.top() - px(TOLERANCE)
                && part.bottom() <= dialog.bottom() + px(TOLERANCE)
        };
        for (name, part) in [("preview", preview), ("upload", upload), ("save", save)] {
            assert!(
                inside(part),
                "{name} {part:?} outside the dialog {dialog:?}"
            );
        }
        let off_centre = f32::from(preview.center().x - dialog.center().x).abs();
        assert!(off_centre <= 1., "preview {off_centre}px off centre");
        assert!(
            upload.top() >= preview.bottom() && save.top() >= preview.bottom(),
            "buttons {upload:?} {save:?} overlap the preview {preview:?}"
        );
        assert!(
            upload.right() < save.left(),
            "upload {upload:?} not left of save {save:?}"
        );
        assert!(
            (f32::from(upload.left() - dialog.left())).abs() <= 1.
                && (f32::from(dialog.right() - save.right())).abs() <= 1.,
            "upload {upload:?} and save {save:?} not at the dialog edges {dialog:?}"
        );
    }

    #[gpui_kit::test]
    fn a_recorded_clip_is_cut_and_goes_into_the_message_box(cx: &mut TestAppContext) {
        use crate::views::composer::clip_dialog::{CLIP_ADD_TAG, CLIP_DIALOG_TAG, CLIP_RECORD_TAG};
        cx.executor().allow_parking();
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            cx.set_reduce_motion(true);
            state.update(cx, |state, cx| {
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        for tag in [COMPOSER_PLUS_TAG, PlusAction::RecordClip.tag()] {
            collect(&mut visual, Some(tag));
            let entry = visual.debug_bounds(tag).expect("menu entry");
            visual.simulate_click(entry.center(), Default::default());
        }
        let pause = |visual: &mut VisualTestContext, time: u64| {
            std::thread::sleep(std::time::Duration::from_millis(time));
            visual
                .executor()
                .advance_clock(std::time::Duration::from_millis(150));
            visual.run_until_parked();
        };
        let press = |visual: &mut VisualTestContext, tag: &'static str| {
            collect(visual, Some(tag));
            let button = visual.debug_bounds(tag).expect(tag);
            visual.simulate_click(button.center(), Default::default());
        };
        pause(&mut visual, 400);
        press(&mut visual, CLIP_RECORD_TAG);
        pause(&mut visual, 1500);
        press(&mut visual, CLIP_RECORD_TAG);
        for _ in 0..50 {
            pause(&mut visual, 100);
            collect(&mut visual, None);
            if visual.debug_bounds(CLIP_ADD_TAG).is_some() {
                break;
            }
        }
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            collect(&mut visual, Some(CLIP_ADD_TAG));
            let body = visual.debug_bounds(CLIP_DIALOG_TAG).expect("clip dialog");
            let add = visual.debug_bounds(CLIP_ADD_TAG).expect("add button");
            assert!(
                body.right() <= px(width) && add.bottom() <= px(height),
                "{body:?} {add:?} leave the window {width}x{height}"
            );
        }
        press(&mut visual, CLIP_ADD_TAG);
        pause(&mut visual, 100);
        collect(&mut visual, None);
        assert!(
            visual.debug_bounds(CLIP_DIALOG_TAG).is_none(),
            "the dialog stays open while the clip is not in the message box"
        );
    }

    #[gpui_kit::test]
    fn an_app_puts_a_card_into_the_message_box(cx: &mut TestAppContext) {
        use crate::views::composer::app_picker::{APP_CARD_TAG, APP_PICKER_TAG};
        cx.executor().allow_parking();
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            cx.set_reduce_motion(true);
            state.update(cx, |state, cx| {
                state.select(Selection::Chat(MEMBERS_CHAT.to_owned()), cx)
            })
        });
        let wait = |visual: &mut VisualTestContext, tag: &'static str| {
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                visual.run_until_parked();
                collect(visual, None);
                if visual.debug_bounds(tag).is_some() {
                    return;
                }
            }
            panic!("{tag} never shows");
        };
        for tag in [
            COMPOSER_PLUS_TAG,
            PlusAction::Apps.tag(),
            "composer-app-1",
            "composer-app-result-0",
        ] {
            wait(&mut visual, tag);
            for (width, height) in SIZES {
                visual.simulate_resize(size(px(width), px(height)));
                collect(&mut visual, None);
                if let Some(picker) = visual.debug_bounds(APP_PICKER_TAG) {
                    assert!(
                        picker.top() >= px(0.) && picker.right() <= px(width),
                        "the app list {picker:?} leaves the window {width}x{height}"
                    );
                }
            }
            let entry = visual.debug_bounds(tag).expect("entry");
            visual.simulate_click(entry.center(), Default::default());
        }
        wait(&mut visual, APP_CARD_TAG);
        assert!(visual.debug_bounds(APP_PICKER_TAG).is_none());

        for tag in [COMPOSER_PLUS_TAG, PlusAction::Apps.tag(), "composer-app-1"] {
            wait(&mut visual, tag);
            let entry = visual.debug_bounds(tag).expect("entry");
            visual.simulate_click(entry.center(), Default::default());
        }
        wait(&mut visual, "composer-app-result-0");
        visual.simulate_keystrokes("enter");
        collect(&mut visual, None);
        assert!(
            visual.debug_bounds(APP_CARD_TAG).is_some(),
            "Enter in the search does not send the message"
        );
        visual.simulate_keystrokes("escape");
        wait(&mut visual, "composer-app-1");
        visual.simulate_keystrokes("escape");
        collect(&mut visual, None);
        assert!(visual.debug_bounds(APP_PICKER_TAG).is_none());
    }

    const FORWARD_CHAT: &str = "demo-chat-release";
    const FORWARD_FOOTER_TAGS: [&str; 4] = [
        FORWARD_FOOTER_TAG,
        FORWARD_FOOTER_BAR_TAG,
        FORWARD_FOOTER_COUNT_TAG,
        FORWARD_FOOTER_NEXT_TAG,
    ];
    const FORWARD_DIALOG_PADDING: f32 = 16.;
    const FORWARD_BAR_PADDING: f32 = 8.;
    const FORWARD_ROWS_SCANNED: usize = 80;

    fn forward_message_ids(
        state: &Entity<AppState>,
        visual: &mut VisualTestContext,
    ) -> Vec<String> {
        visual.update(|_, cx| {
            let mut records = state
                .read(cx)
                .store
                .messages(FORWARD_CHAT, None, 50)
                .expect("demo messages");
            records.retain(|record| !record.deleted);
            records.sort_by_key(|record| record.created_at);
            records
                .iter()
                .rev()
                .take(2)
                .map(|record| record.message_id.clone())
                .collect()
        })
    }

    const TEXT_VIEWER_TAGS: [&str; 6] = [
        TEXT_VIEWER_HEADER_TAG,
        TEXT_VIEWER_NAME_TAG,
        TEXT_VIEWER_CLOSE_TAG,
        TEXT_VIEWER_BODY_TAG,
        TEXT_VIEWER_OPEN_TAG,
        TEXT_VIEWER_DOWNLOAD_TAG,
    ];

    #[gpui_kit::test]
    fn text_viewer_long_name_and_refusal_buttons_stay_apart(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let card = FileCard {
            name: format!("{}.exe", "long-file-name-".repeat(14)),
            kind: FileKind::Other,
            content_type: None,
            size: Some(5 * 1024 * 1024),
            open_url: "https://example.invalid/file.exe".to_owned(),
        };
        visual.update(|window, cx| {
            open_text_viewer(
                state,
                card,
                DownloadSource::Share,
                Rc::new(|_, _| {}),
                window,
                cx,
            )
        });
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            collect(&mut visual, Some(TEXT_VIEWER_DOWNLOAD_TAG));
            let tags: Vec<Tag> = TEXT_VIEWER_TAGS
                .iter()
                .filter_map(|path| visual.debug_bounds(path).map(|bounds| (*path, bounds)))
                .collect();
            let found: Vec<String> = violations(&tags, window, &TEXT_VIEWER_TAGS)
                .into_iter()
                .map(|(key, message)| format!("text-viewer@{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    /// GPUI's list forgets row heights on a width change; the viewer re-estimates them so the
    /// scrollbar thumb does not shrink as rows get drawn.
    #[gpui_kit::test]
    fn text_viewer_scrollbar_counts_rows_not_yet_drawn(cx: &mut TestAppContext) {
        let (handle, _state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let list = visual.update(|window, cx| {
            open_with_text_for_test("x\n".repeat(1000).into_bytes(), window, cx)
        });
        let expected = 1000. * app_ui_kit::render::CODE_ROW_HEIGHT;
        let mut widths = Vec::new();
        for (width, height) in [(1280., 800.), (900., 700.)] {
            visual.simulate_resize(size(px(width), px(height)));
            for _ in 0..3 {
                visual.run_until_parked();
                visual.update(|window, _| window.refresh());
            }
            let total =
                f32::from(list.max_offset_for_scrollbar().y + list.viewport_bounds().size.height);
            assert!(
                (total - expected).abs() < 40.,
                "{width}x{height}: scrollbar content {total}, expected about {expected}"
            );
            widths.push(list.viewport_bounds().size.width);
        }
        // The second size must narrow the list, or the width-change wipe goes untested.
        assert_ne!(widths[0], widths[1], "the resize kept the list width");
    }

    #[gpui_kit::test]
    fn text_viewer_copies_everything_after_select_all(cx: &mut TestAppContext) {
        let (handle, _state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual
            .update(|window, cx| open_with_text_for_test(b"one\ntwo\nthree".to_vec(), window, cx));
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-a secondary-c");
        let copied = visual.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("one\ntwo\nthree"));
    }

    /// The list reports rows without its top padding; a drag must still land mid-line.
    #[gpui_kit::test]
    fn text_viewer_drag_selects_from_mid_line(cx: &mut TestAppContext) {
        let (handle, _state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let text = format!("{}\n{}", "a".repeat(60), "b".repeat(60));
        let list =
            visual.update(|window, cx| open_with_text_for_test(text.into_bytes(), window, cx));
        visual.run_until_parked();
        let viewport = list.viewport_bounds();
        let row = |index: f32| {
            gpui_kit::point(
                viewport.left() + px(300.),
                viewport.top() + px(8. + (index + 0.5) * app_ui_kit::render::CODE_ROW_HEIGHT),
            )
        };
        visual.simulate_mouse_down(row(0.), MouseButton::Left, Default::default());
        visual.simulate_mouse_move(row(1.), MouseButton::Left, Default::default());
        visual.simulate_mouse_up(row(1.), MouseButton::Left, Default::default());
        visual.simulate_keystrokes("secondary-c");
        let copied = visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let (first, second) = copied.split_once('\n').expect("two lines copied");
        assert!((1..60).contains(&first.len()), "copied {copied:?}");
        assert!((1..60).contains(&second.len()), "copied {copied:?}");
    }

    #[gpui_kit::test]
    fn sharing_a_card_only_message_image_opens_the_forward_dialog(cx: &mut TestAppContext) {
        use gpui_kit::http_client::{FakeHttpClient, Response};

        const CHAT: &str = "demo-chat-wiki-bot";
        const IMAGE: &str = "b1-card-0-0-0-0";
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            cx.set_http_client(FakeHttpClient::create(|_| async {
                let mut png = std::io::Cursor::new(Vec::new());
                image::RgbaImage::new(2, 2).write_to(&mut png, image::ImageFormat::Png)?;
                Ok(Response::new(png.into_inner().into()))
            }));
            state.update(cx, |state, cx| {
                let mut record = state
                    .store
                    .messages_by_id(CHAT, &["b1".to_owned()])
                    .unwrap()
                    .remove("b1")
                    .expect("Wiki Cloud card");
                record.created_at = demo::at(0, 23, 59);
                state.store.upsert_messages(&[record]).unwrap();
                state.select(Selection::Chat(CHAT.to_owned()), cx);
            });
        });
        collect(&mut visual, Some(IMAGE));
        let image = visual.debug_bounds(IMAGE).unwrap().center();
        visual.simulate_mouse_down(image, MouseButton::Right, Default::default());
        visual.simulate_mouse_up(image, MouseButton::Right, Default::default());
        visual.update(|window, cx| {
            window.render_frame(cx);
            let mut menu = window.within("popup-menu");
            assert_eq!(menu.find(2usize).label(), Some("Share"));
            menu.click(2usize, cx);
        });
        collect(&mut visual, Some(FORWARD_PREVIEW_TAG));
    }

    #[gpui_kit::test]
    fn forward_selection_footer_checks_and_dialog_keep_their_insets(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(FORWARD_CHAT.to_owned()), cx)
                })
            });
            collect(&mut visual, Some(COMPOSER_BOX_TAG));
            let composer = visual.debug_bounds(COMPOSER_BOX_TAG).expect("composer");
            let ids = forward_message_ids(&state, &mut visual);
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.start_forward_selection(FORWARD_CHAT, &ids[0], cx);
                    state.toggle_forward_selected(&ids[1], cx);
                })
            });
            collect(&mut visual, Some(FORWARD_FOOTER_NEXT_TAG));
            assert!(
                visual.debug_bounds(COMPOSER_BOX_TAG).is_none(),
                "the footer replaces the composer"
            );
            let tags: Vec<Tag> = FORWARD_FOOTER_TAGS
                .iter()
                .filter_map(|path| visual.debug_bounds(path).map(|bounds| (*path, bounds)))
                .collect();
            let mut found: Vec<String> = violations(&tags, window, &FORWARD_FOOTER_TAGS)
                .into_iter()
                .map(|(key, message)| format!("forward@{width}x{height}:{key}: {message}"))
                .collect();
            let main = visual.debug_bounds(MAIN).expect("main island");
            let bar = visual.debug_bounds(FORWARD_FOOTER_BAR_TAG).expect("bar");
            let next = visual.debug_bounds(FORWARD_FOOTER_NEXT_TAG).expect("next");
            if (f32::from(bar.left() - composer.left())).abs() > TOLERANCE
                || (f32::from(bar.right() - composer.right())).abs() > TOLERANCE
            {
                found.push(format!(
                    "forward@{width}x{height}: bar {} not on the composer edges {}",
                    describe(bar),
                    describe(composer)
                ));
            }
            for edge in [Edge::Top, Edge::Right, Edge::Bottom] {
                let gap = inset(bar, next, edge);
                if (gap - FORWARD_BAR_PADDING).abs() > TOLERANCE {
                    found.push(format!(
                        "forward@{width}x{height}: next button {edge:?} inset {gap} != {FORWARD_BAR_PADDING}"
                    ));
                }
            }
            let checks: Vec<Bounds<Pixels>> = (0..FORWARD_ROWS_SCANNED)
                .filter_map(|index| {
                    visual.debug_bounds(Box::leak(select_box_selector(index).into_boxed_str()))
                })
                .filter(|check| contains(main, *check))
                .collect();
            if checks.is_empty() {
                found.push(format!("forward@{width}x{height}: no checkbox rendered"));
            }
            let expected_left = ROW_PADDING + runway_margin(f32::from(main.size.width));
            for check in &checks {
                let left = inset(main, *check, Edge::Left);
                if (left - expected_left).abs() > TOLERANCE {
                    found.push(format!(
                        "forward@{width}x{height}: checkbox {} starts {left} from the island, not {expected_left}",
                        describe(*check)
                    ));
                }
            }
            visual.simulate_click(next.center(), Default::default());
            collect(&mut visual, Some(FORWARD_PREVIEW_TAG));
            let card = visual.debug_bounds(FORWARD_CARD_TAG).expect("dialog card");
            let preview = visual.debug_bounds(FORWARD_PREVIEW_TAG).expect("preview");
            if !contains(window, card) || !contains(card, preview) {
                found.push(format!(
                    "forward@{width}x{height}: dialog {} or preview {} clipped",
                    describe(card),
                    describe(preview)
                ));
            }
            // The list lies over the dialog, which keeps its size.
            for search in ["", "Release"] {
                visual.simulate_input(search);
                collect(&mut visual, Some(FORWARD_PREVIEW_TAG));
                let searched = visual.debug_bounds(FORWARD_CARD_TAG).expect("dialog card");
                let first_row = visual
                    .debug_bounds("chat-target-0")
                    .expect("a chat to pick");
                if searched != card || !contains(window, first_row) {
                    found.push(format!(
                        "forward@{width}x{height}: card {} moved to {} or row {} clipped after \"{search}\"",
                        describe(card),
                        describe(searched),
                        describe(first_row)
                    ));
                }
            }
            let (left, right) = (
                inset(card, preview, Edge::Left),
                inset(card, preview, Edge::Right),
            );
            if (left - FORWARD_DIALOG_PADDING).abs() > TOLERANCE
                || (right - FORWARD_DIALOG_PADDING).abs() > TOLERANCE
            {
                found.push(format!(
                    "forward@{width}x{height}: preview insets {left}/{right} != {FORWARD_DIALOG_PADDING}"
                ));
            }
            visual.simulate_keystrokes("escape");
            collect(&mut visual, None);
            assert!(visual.debug_bounds(FORWARD_CARD_TAG).is_none());
            assert!(
                visual.debug_bounds(FORWARD_FOOTER_TAG).is_some(),
                "closing the dialog keeps the selection"
            );
            visual.update(|_, cx| state.update(cx, |state, cx| state.cancel_forward_selection(cx)));
            collect(&mut visual, Some(COMPOSER_BOX_TAG));
            assert!(visual.debug_bounds(FORWARD_FOOTER_TAG).is_none());
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    const MENU_ITEMS_SCANNED: usize = 40;
    const MENU_CHAT: &str = "demo-chat-release";
    const MENU_SECTION: &str = "demo-folder-atlas";
    const THEME_SELECT: &str = "settings-theme";
    const CALENDAR_DEFAULT_VIEW_SELECT: &str = "settings-calendar-default-view";

    pub(crate) struct MenuRow {
        pub(crate) index: usize,
        pub(crate) item: Bounds<Pixels>,
        icon: Option<Bounds<Pixels>>,
        label: Option<Bounds<Pixels>>,
    }

    pub(crate) fn menu_rows(visual: &mut VisualTestContext) -> Vec<MenuRow> {
        (0..MENU_ITEMS_SCANNED)
            .filter_map(|index| {
                let item =
                    visual.debug_bounds(Box::leak(menu_item_selector(index).into_boxed_str()))?;
                Some(MenuRow {
                    index,
                    item,
                    icon: visual.debug_bounds(Box::leak(icon_selector(index).into_boxed_str())),
                    label: visual
                        .debug_bounds(Box::leak(menu_label_selector(index).into_boxed_str())),
                })
            })
            .collect()
    }

    fn menu_row_violations(rows: &[MenuRow], expected_gap: f32) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for row in rows {
            let Some(icon) = row.icon else {
                continue;
            };
            let key = format!("{MENU}/item-{}", row.index);
            if let Some(label) = row.label {
                let gap = f32::from(label.left() - icon.right());
                if (gap - expected_gap).abs() > TOLERANCE {
                    found.push((
                        format!("{key}:icon-gap"),
                        format!(
                            "icon {} to label {} is {gap} px, expected {expected_gap}",
                            describe(icon),
                            describe(label)
                        ),
                    ));
                }
            }
            let offset = f32::from(icon.center().y - row.item.center().y);
            if offset.abs() > TOLERANCE {
                found.push((
                    format!("{key}:icon-off-centre"),
                    format!(
                        "icon {} sits {offset} px off the centre of item {}",
                        describe(icon),
                        describe(row.item)
                    ),
                ));
            }
        }
        found
    }

    fn listbox_violations(
        trigger: Bounds<Pixels>,
        menu: Bounds<Pixels>,
        items: Bounds<Pixels>,
        rows: &[MenuRow],
    ) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let near = |value: f32, expected: f32| (value - expected).abs() <= TOLERANCE;
        if !near(f32::from(menu.left() - trigger.left()), 0.) {
            found.push((
                format!("{MENU}:not-aligned-to-trigger"),
                format!(
                    "list {} must start at the trigger's left edge {}",
                    describe(menu),
                    describe(trigger)
                ),
            ));
        }
        if !near(
            f32::from(menu.top() - trigger.bottom()),
            f32::from(DROPDOWN_OFFSET),
        ) {
            found.push((
                format!("{MENU}:trigger-offset"),
                format!(
                    "list {} must open {} px below the trigger {}",
                    describe(menu),
                    f32::from(DROPDOWN_OFFSET),
                    describe(trigger)
                ),
            ));
        }
        if menu.size.width < trigger.size.width - px(TOLERANCE) {
            found.push((
                format!("{MENU}:narrower-than-trigger"),
                format!(
                    "list {} is narrower than the trigger {}",
                    describe(menu),
                    describe(trigger)
                ),
            ));
        }
        if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
            let top = f32::from(first.item.top() - items.top());
            let bottom = f32::from(items.bottom() - last.item.bottom());
            let padding = f32::from(MENU_LIST_PADDING);
            if !near(top, padding) || !near(bottom, padding) {
                found.push((
                    format!("{MENU}:uneven-padding"),
                    format!("list padding top {top} / bottom {bottom}, both must be {padding}"),
                ));
            }
            let expected_inset = f32::from(MENU_LIST_PADDING + OPTION_CHECK_INSET);
            match first.icon {
                Some(check) if near(f32::from(check.left() - menu.left()), expected_inset) => {}
                check => found.push((
                    format!("{MENU}:check-inset"),
                    format!(
                        "check column {check:?} must start {expected_inset} px inside the list {}",
                        describe(menu)
                    ),
                )),
            }
        }
        found
    }

    #[test]
    fn menu_rules_flag_gaps_offsets_and_misaligned_lists() {
        let row =
            |index: usize, item_top: f32, icon_left: f32, icon_top: f32, label_left: f32| MenuRow {
                index,
                item: rectangle(4., item_top, 120., 32.),
                icon: Some(rectangle(icon_left, icon_top, 20., 20.)),
                label: Some(rectangle(label_left, item_top + 6., 60., 20.)),
            };
        let rows = [row(0, 4., 10., 10., 36.), row(1, 38., 10., 46., 32.)];
        let keys: Vec<String> = menu_row_violations(&rows, f32::from(MENU_ICON_LABEL_GAP))
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        assert_eq!(
            keys,
            [
                "popup-menu/item-1:icon-gap",
                "popup-menu/item-1:icon-off-centre"
            ]
        );

        let trigger = rectangle(100., 50., 216., 32.);
        let option = |index: usize, top: f32| MenuRow {
            index,
            item: rectangle(104., top, 208., 32.),
            icon: Some(rectangle(110., top + 8., 16., 16.)),
            label: Some(rectangle(132., top + 6., 80., 20.)),
        };
        let aligned = [option(0, 88.), option(1, 122.)];
        let menu = rectangle(100., 84., 216., 74.);
        assert!(listbox_violations(trigger, menu, menu, &aligned).is_empty());
        let shifted = rectangle(96., 90., 200., 80.);
        let keys: Vec<String> = listbox_violations(trigger, shifted, shifted, &aligned)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        assert_eq!(
            keys,
            [
                "popup-menu:not-aligned-to-trigger",
                "popup-menu:trigger-offset",
                "popup-menu:narrower-than-trigger",
                "popup-menu:uneven-padding",
                "popup-menu:check-inset",
            ]
        );
    }

    #[gpui_kit::test]
    fn combined_view_lists_chats_and_team_channels_in_the_chat_sidebar(cx: &mut TestAppContext) {
        use crate::views::shortcuts::{FilterUnreadChats, NextConversation, PreviousConversation};
        use crate::views::sidebar::CHANNEL_ROW_TAG;

        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(2400.)));
        let chat: &'static str = Box::leak(chat_row_selector(MENU_CHAT).into_boxed_str());
        collect(&mut visual, Some(chat));
        assert!(visual.debug_bounds(CHANNEL_ROW_TAG).is_none());

        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.set_chat_section(ChatSection::CombinedView, true, cx)
            })
        });
        collect(&mut visual, Some(CHANNEL_ROW_TAG));
        let chat_bounds = visual.debug_bounds(chat).expect("chat remains visible");
        let channel = visual
            .debug_bounds(CHANNEL_ROW_TAG)
            .expect("team channel in Chat");
        assert!(channel.top() >= chat_bounds.bottom());
        visual.simulate_click(channel.center(), Default::default());
        let selected = visual.update(|_, cx| app.read(cx).selection.clone());
        assert!(matches!(selected, Some(Selection::Channel(_))));
        visual.update(|window, cx| window.dispatch_action(Box::new(NextConversation), cx));
        let mut adjacent = visual.update(|_, cx| app.read(cx).selection.clone());
        // The selector can resolve to the last rendered channel in the list.
        if adjacent == selected {
            visual.update(|window, cx| window.dispatch_action(Box::new(PreviousConversation), cx));
            adjacent = visual.update(|_, cx| app.read(cx).selection.clone());
        }
        assert!(matches!(adjacent, Some(Selection::Channel(_))));
        assert_ne!(adjacent, selected);

        visual.update(|window, cx| window.dispatch_action(Box::new(FilterUnreadChats), cx));
        collect(&mut visual, Some(CHANNEL_ROW_TAG));
        assert!(visual.debug_bounds(CHANNEL_ROW_TAG).is_some());
        visual.update(|window, cx| window.dispatch_action(Box::new(FilterUnreadChats), cx));

        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.set_chat_section(ChatSection::CombinedView, false, cx)
            })
        });
        collect(&mut visual, Some(chat));
        assert!(visual.debug_bounds(CHANNEL_ROW_TAG).is_none());
    }

    #[gpui_kit::test]
    fn the_teams_section_of_the_combined_view_closes_like_the_chat_sections(
        cx: &mut TestAppContext,
    ) {
        use crate::views::shortcuts::{CollapseAllSections, FilterUnreadChats, NextConversation};
        use crate::views::sidebar::{CHANNEL_ROW_TAG, TEAM_ROW_TAG, TEAMS_SECTION_ID};

        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(2400.)));
        let header: &'static str =
            Box::leak(section_header_selector(TEAMS_SECTION_ID).into_boxed_str());
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.set_chat_section(ChatSection::CombinedView, true, cx)
            })
        });
        collect(&mut visual, Some(CHANNEL_ROW_TAG));
        let channel = visual.debug_bounds(CHANNEL_ROW_TAG).expect("team channel");
        visual.simulate_click(channel.center(), Default::default());
        let selected = visual.update(|_, cx| app.read(cx).selection.clone());
        assert!(matches!(selected, Some(Selection::Channel(_))));
        let click = |visual: &mut VisualTestContext| {
            let bounds = visual.debug_bounds(header).expect("section header");
            visual.simulate_click(bounds.center(), Default::default());
            collect(visual, Some(header));
        };
        click(&mut visual);
        assert!(visual.debug_bounds(TEAM_ROW_TAG).is_none(), "closed");
        visual.update(|window, cx| window.dispatch_action(Box::new(NextConversation), cx));
        let next = visual.update(|_, cx| app.read(cx).selection.clone());
        assert!(
            matches!(next, Some(Selection::Chat(_))),
            "steps over the channels"
        );

        // The filter looks into the closed section.
        visual.update(|window, cx| window.dispatch_action(Box::new(FilterUnreadChats), cx));
        collect(&mut visual, Some(TEAM_ROW_TAG));
        assert!(visual.debug_bounds(TEAM_ROW_TAG).is_some());
        visual.update(|window, cx| window.dispatch_action(Box::new(FilterUnreadChats), cx));
        collect(&mut visual, Some(header));
        assert!(visual.debug_bounds(TEAM_ROW_TAG).is_none());

        click(&mut visual);
        assert!(visual.debug_bounds(TEAM_ROW_TAG).is_some(), "open again");
        visual.update(|window, cx| window.dispatch_action(Box::new(CollapseAllSections), cx));
        collect(&mut visual, Some(header));
        assert!(visual.debug_bounds(TEAM_ROW_TAG).is_none(), "collapse all");
        let closed = visual.update(|_, cx| app.read(cx).collapsed.contains(TEAMS_SECTION_ID));
        assert!(closed);
    }

    /// The demo keeps a favorite channel in Favorites between two chats. Its row takes the chat
    /// row's slot, with message previews and without, and never runs into the row below it.
    #[gpui_kit::test]
    fn a_favorite_channel_fills_a_chat_row_slot(cx: &mut TestAppContext) {
        use crate::views::sidebar::channel_row_selector;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        let channel: &'static str =
            Box::leak(channel_row_selector("demo-channel-1-2").into_boxed_str());
        let below: &'static str =
            Box::leak(chat_row_selector("demo-chat-release").into_boxed_str());
        for (previews, height) in [(true, 54.), (false, 32.)] {
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.set_chat_section(ChatSection::MessagePreviews, previews, cx)
                })
            });
            collect(&mut visual, Some(channel));
            let row = visual
                .debug_bounds(channel)
                .expect("favorite channel listed");
            let next = visual.debug_bounds(below).expect("next favorite listed");
            assert_eq!(f32::from(row.size.height), height, "previews {previews}");
            assert!(
                row.bottom() <= next.top(),
                "previews {previews}: row runs into the next one"
            );
        }
    }

    #[gpui_kit::test]
    fn menu_items_keep_one_icon_gap_and_centred_icons(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        let chat_row: &'static str = Box::leak(chat_row_selector(MENU_CHAT).into_boxed_str());
        collect(&mut visual, Some(chat_row));
        let mut found = Vec::new();
        let own_status = visual
            .debug_bounds(OWN_STATUS)
            .expect("own status button rendered");
        visual.simulate_click(own_status.center(), Default::default());
        collect(&mut visual, Some(MENU));
        let status_rows = menu_rows(&mut visual);
        assert!(
            status_rows.iter().any(|row| row.icon.is_some()),
            "status menu shows icons"
        );
        found.extend(menu_row_violations(
            &status_rows,
            f32::from(MENU_ICON_LABEL_GAP),
        ));
        visual.simulate_keystrokes("escape");
        collect(&mut visual, None);
        let row = visual.debug_bounds(chat_row).expect("chat row rendered");
        visual.simulate_mouse_down(row.center(), MouseButton::Right, Default::default());
        visual.simulate_mouse_up(row.center(), MouseButton::Right, Default::default());
        collect(&mut visual, Some(MENU));
        let chat_rows = menu_rows(&mut visual);
        assert!(
            chat_rows.iter().any(|row| row.icon.is_some()),
            "chat menu shows icons"
        );
        found.extend(menu_row_violations(
            &chat_rows,
            f32::from(MENU_ICON_LABEL_GAP),
        ));
        visual.simulate_keystrokes("escape");
        let header: &'static str =
            Box::leak(section_header_selector(MENU_SECTION).into_boxed_str());
        collect(&mut visual, Some(header));
        let header = visual
            .debug_bounds(header)
            .expect("section header rendered");
        visual.simulate_mouse_down(header.center(), MouseButton::Right, Default::default());
        visual.simulate_mouse_up(header.center(), MouseButton::Right, Default::default());
        collect(&mut visual, Some(MENU));
        let section_rows = menu_rows(&mut visual);
        assert!(
            section_rows.iter().any(|row| row.icon.is_some()),
            "section menu shows icons"
        );
        found.extend(menu_row_violations(
            &section_rows,
            f32::from(MENU_ICON_LABEL_GAP),
        ));
        let found: Vec<String> = found
            .into_iter()
            .map(|(key, message)| format!("{key}: {message}"))
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[gpui_kit::test]
    fn settings_select_list_lines_up_with_its_trigger(cx: &mut TestAppContext) {
        select_list_lines_up(cx, SettingsSection::Appearance, THEME_SELECT);
    }

    #[gpui_kit::test]
    fn calendar_default_view_list_lines_up_with_its_trigger(cx: &mut TestAppContext) {
        select_list_lines_up(cx, SettingsSection::Calendar, CALENDAR_DEFAULT_VIEW_SELECT);
    }

    fn select_list_lines_up(cx: &mut TestAppContext, section: SettingsSection, id: &str) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| state.update(cx, |state, cx| state.open_settings(section, cx)));
        let select: &'static str = Box::leak(select_selector(id).into_boxed_str());
        collect(&mut visual, Some(select));
        let trigger = visual.debug_bounds(select).expect("select rendered");
        visual.simulate_click(trigger.center(), Default::default());
        collect(&mut visual, Some(MENU));
        let menu = visual.debug_bounds(MENU).expect("list rendered");
        let items = visual
            .debug_bounds(ITEMS_SELECTOR)
            .expect("list items rendered");
        let rows = menu_rows(&mut visual);
        let found: Vec<String> = listbox_violations(trigger, menu, items, &rows)
            .into_iter()
            .chain(menu_row_violations(&rows, f32::from(OPTION_CHECK_GAP)))
            .map(|(key, message)| format!("{key}: {message}"))
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    const BADGE_SAMPLES: [(u32, bool); 5] =
        [(1, false), (42, false), (120, false), (7, true), (15, true)];

    struct BadgeSamples;

    impl gpui_kit::Render for BadgeSamples {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{ParentElement as _, Styled as _};
            gpui_kit::div()
                .flex()
                .gap(px(12.))
                .p(px(12.))
                .children(BADGE_SAMPLES.map(|(count, rail)| {
                    if rail {
                        badge_pill(
                            count,
                            RAIL_BADGE,
                            crate::theme::accent(),
                            crate::theme::on_accent(),
                        )
                    } else {
                        count_badge(count, false)
                    }
                }))
        }
    }

    fn badge_violation(
        text: &str,
        pill: Bounds<Pixels>,
        label: Bounds<Pixels>,
        ink_offset: (f32, f32),
    ) -> Option<(String, String)> {
        let ink_x = f32::from(label.center().x) + ink_offset.0;
        let ink_y = f32::from(label.center().y) + ink_offset.1;
        let off_x = ink_x - f32::from(pill.center().x);
        let off_y = ink_y - f32::from(pill.center().y);
        (off_x.abs() > TOLERANCE || off_y.abs() > TOLERANCE).then(|| {
            (
                format!("count-badge/{text}:off-centre"),
                format!("text ink of {text:?} sits ({off_x:.2}, {off_y:.2}) px off the centre of its circle {}", describe(pill)),
            )
        })
    }

    #[test]
    fn badge_rule_flags_off_centre_text() {
        let pill = rectangle(0., 0., 18., 18.);
        assert!(badge_violation("1", pill, rectangle(6., 0., 6., 18.), (0., 0.)).is_none());
        assert!(badge_violation("1", pill, rectangle(6., 0., 6., 18.), (1., 0.)).is_some());
        assert!(badge_violation("1", pill, rectangle(6., 0., 6., 18.), (0., -1.)).is_some());
    }

    #[gpui_kit::test]
    fn count_badge_text_sits_in_the_centre_of_its_circle(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(crate::theme::apply);
        let (_, visual) = cx.add_window_view(|_, _| BadgeSamples);
        collect(visual, None);
        let mut found = Vec::new();
        for (count, rail) in BADGE_SAMPLES {
            let text = crate::format::badge_text(count);
            let pill = visual
                .debug_bounds(Box::leak(badge_selector(&text).into_boxed_str()))
                .expect("badge rendered");
            let label = visual
                .debug_bounds(Box::leak(badge_text_selector(&text).into_boxed_str()))
                .expect("badge text rendered");
            let font_size = if rail {
                RAIL_BADGE.font_size
            } else {
                COUNT_BADGE.font_size
            };
            let offset = visual.update(|window, _| {
                let origin = badge_text_origin(window, &text, font_size, pill);
                let (ink_centre, cap_height) = badge_ink_centre(window, &text, font_size);
                (
                    f32::from(origin.x) + ink_centre - f32::from(label.center().x),
                    f32::from(origin.y) - cap_height / 2. - f32::from(label.center().y),
                )
            });
            found.extend(badge_violation(&text, pill, label, offset));
        }
        let found: Vec<String> = found
            .into_iter()
            .map(|(key, message)| format!("{key}: {message}"))
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// Side of a small button's icon and of its dropdown arrow, in rems.
    const SMALL_ICON_REMS: f32 = 0.875;

    /// Without its label the view button still has room for the icon and the arrow.
    #[gpui_kit::test]
    fn the_icon_only_view_button_keeps_room_for_its_arrow(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (width, height) = SIZES[0];
        visual.simulate_resize(size(px(width), px(height)));
        visual.dispatch_action(OpenCalendar);
        collect(&mut visual, Some(CALENDAR_SPAN_BUTTON_TAG));
        let button = visual
            .debug_bounds(CALENDAR_SPAN_BUTTON_TAG)
            .expect("view button");
        let header = visual.debug_bounds(CALENDAR_HEADER_TAG).expect("header");
        assert!(
            !crate::views::calendar_view::header_labels(f32::from(header.size.width), 0.).primary,
            "the view button must be icon-only at {width} px for this test"
        );
        // An icon-only small button is a 1.5 rem square, too narrow for the icon, the gap
        // and the arrow.
        let rem = visual.update(|window, _| f32::from(window.rem_size()));
        // Layout rounds an icon to whole pixels.
        let icon = (SMALL_ICON_REMS * rem).round();
        let content = 2. * icon + f32::from(BUTTON_ICON_GAP_SMALL);
        assert!(
            f32::from(button.size.height) < content,
            "a square of {:?} must be too narrow for this test",
            button.size.height
        );
        // The button's padding is half a rem on each side.
        let needed = content + rem - TOLERANCE;
        assert!(
            f32::from(button.size.width) >= needed,
            "view button {button:?} has no room for its icon, arrow and padding ({needed} px)"
        );
    }

    /// A colleague's calendar stands beside the own one. Both keep readable days in a narrow
    /// window: the row of calendars scrolls sideways and stays inside the calendar.
    #[gpui_kit::test]
    fn a_ticked_colleague_makes_the_calendar_scroll_sideways(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1024.), px(640.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        let bounds = |visual: &mut VisualTestContext, tag: &'static str| {
            collect(visual, Some(tag));
            visual.debug_bounds(tag).expect(tag)
        };
        let panels = bounds(&mut visual, CALENDAR_PANELS_TAG);
        let days = bounds(&mut visual, CALENDAR_DAY_HEADERS_TAG);
        assert_eq!(days.size.width, panels.size.width, "one calendar fits");

        let state = visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx)
        });
        let person =
            visual.update(|_, cx| state.read(cx).people_calendars.list.people[0].id.clone());
        visual.update(|_, cx| {
            state.update(cx, |state, cx| state.toggle_person_calendar(&person, cx))
        });
        visual.run_until_parked();
        assert_eq!(bounds(&mut visual, CALENDAR_PANELS_TAG), panels);
        let days = bounds(&mut visual, CALENDAR_DAY_HEADERS_TAG);
        assert!(
            days.size.width > panels.size.width,
            "{days:?} in {panels:?}"
        );

        // Merged, everyone shares one grid, which fits.
        let merge = |visual: &mut VisualTestContext, on: bool| {
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.update_calendar_prefs(|prefs| prefs.merge_people = on, cx)
                })
            });
            visual.run_until_parked();
        };
        merge(&mut visual, true);
        let days = bounds(&mut visual, CALENDAR_DAY_HEADERS_TAG);
        assert_eq!(days.size.width, panels.size.width);
        merge(&mut visual, false);

        // "Show this only" leaves one calendar, which fits again.
        visual.update(|_, cx| {
            state.update(cx, |state, cx| state.show_only_person_calendar(&person, cx))
        });
        visual.run_until_parked();
        assert!(!visual.update(|_, cx| state.read(cx).own_calendars_shown()));
        let days = bounds(&mut visual, CALENDAR_DAY_HEADERS_TAG);
        assert_eq!(days.size.width, panels.size.width);

        // The own calendars stay on for the agenda and the reminders. A click on one shows them
        // again, with the ticks they had.
        let stored = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let app = cx.global::<AppHandle>().0.clone();
                store::load_calendar_accounts(&app.read(cx).store)
            })
        };
        let kept = stored(&mut visual);
        assert!(kept.outlook_selected);
        visual.update(|_, cx| {
            state.update(cx, |state, cx| state.toggle_outlook_calendar_selected(cx))
        });
        visual.run_until_parked();
        assert_eq!(stored(&mut visual), kept);
        assert!(visual.update(|_, cx| state.read(cx).calendar_accounts() == kept));
    }

    /// Both are off by default, so the general check never lays them out.
    #[gpui_kit::test]
    fn week_numbers_and_a_second_time_zone_fit_into_the_calendar(cx: &mut TestAppContext) {
        use app_calendar::views::calendar_month::MONTH_GRID_TAG;
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1024.), px(640.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        let state = visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx)
        });
        let first_day = visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.update_calendar_behaviour(
                    |prefs| {
                        prefs.show_week_numbers = true;
                        prefs.secondary_time_zone = Some("India Standard Time".to_owned());
                        prefs.show_secondary_time_zone = true;
                    },
                    cx,
                );
                state.calendar_layout().first_day
            })
        });
        let bounds = |visual: &mut VisualTestContext, tag: &'static str| {
            collect(visual, Some(tag));
            visual.debug_bounds(tag).expect(tag)
        };
        let pane = bounds(&mut visual, CALENDAR_PANE_TAG);
        let today = chrono::Local::now().date_naive();
        let start = app_base::month_grid::month_grid_start(today, first_day);
        for day in [start, start + chrono::Duration::days(6)] {
            let tag: &'static str = format!("calendar-mini-{day}").leak();
            let cell = bounds(&mut visual, tag);
            assert!(
                cell.left() >= pane.left() && cell.right() <= pane.right(),
                "{day}: {cell:?} in {pane:?}"
            );
        }
        let panels = bounds(&mut visual, CALENDAR_PANELS_TAG);
        let days = bounds(&mut visual, CALENDAR_DAY_HEADERS_TAG);
        assert_eq!(days.size.width, panels.size.width, "one calendar fits");

        calendar_keys(&mut visual, "alt-shift-4");
        let month = bounds(&mut visual, MONTH_GRID_TAG);
        let island = bounds(&mut visual, CALENDAR);
        assert!(
            month.left() >= pane.right() && month.right() <= island.right() + px(TOLERANCE),
            "{month:?} in {island:?}"
        );
    }

    /// A list of people that did not load says so in the calendar list, also when there is no
    /// earlier list to show.
    #[gpui_kit::test]
    fn a_failed_list_of_people_shows_in_the_calendar_list(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(visual.debug_bounds(PEOPLE_FAILED_TAG).is_none());

        visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx).update(cx, |state, cx| {
                state.people_calendars.list = Default::default();
                state.people_calendars.list_failed = true;
                cx.notify();
            })
        });
        visual.run_until_parked();
        collect(&mut visual, Some(PEOPLE_FAILED_TAG));
        let pane = visual.debug_bounds(CALENDAR_PANE_TAG).expect("pane");
        let failed = visual.debug_bounds(PEOPLE_FAILED_TAG).expect("notice");
        assert!(
            failed.left() >= pane.left() && failed.right() <= pane.right(),
            "{failed:?} in {pane:?}"
        );
        assert!(visual.debug_bounds(PEOPLE_NOTICE_TAG).is_none());

        // The narrow calendar has no list, so the grid says it.
        visual.simulate_resize(size(px(900.), px(800.)));
        visual.run_until_parked();
        collect(&mut visual, Some(PEOPLE_NOTICE_TAG));
        assert!(visual.debug_bounds(CALENDAR_PANE_TAG).is_none());
        assert!(visual.debug_bounds(PEOPLE_NOTICE_TAG).is_some());
    }

    /// Teams shows the classic calendar, without groups, for a mailbox on the organization's server.
    #[gpui_kit::test]
    fn an_on_premises_mailbox_is_offered_no_calendar_groups(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(visual.debug_bounds(OWN_GROUP_MENU_TAG).is_some());

        visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx).update(cx, |state, cx| {
                state.people_calendars.list = Default::default();
                state.people_calendars.list.on_premises = true;
                cx.notify();
            })
        });
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(visual.debug_bounds(CALENDAR_PANE_TAG).is_some());
        assert!(visual.debug_bounds(OWN_GROUP_MENU_TAG).is_none());
    }

    /// Somebody Outlook lists under "Other calendars" has that heading, which goes with the last one.
    #[gpui_kit::test]
    fn people_in_other_calendars_have_their_own_heading(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(1000.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        collect(&mut visual, Some(OTHER_PEOPLE_GROUP_TAG));
        let pane = visual.debug_bounds(CALENDAR_PANE_TAG).expect("pane");
        let people = visual.debug_bounds(PEOPLE_GROUP_TAG).expect("people");
        let other = visual.debug_bounds(OTHER_PEOPLE_GROUP_TAG).expect("other");
        assert!(people.bottom() <= other.top(), "{people:?} over {other:?}");
        assert!(other.left() >= pane.left() && other.right() <= pane.right());
        let team = visual.debug_bounds(ORG_TEAM_GROUP_TAG).expect("team");
        assert!(other.bottom() <= team.top(), "{other:?} over {team:?}");
        assert!(team.left() >= pane.left() && team.right() <= pane.right());

        visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx).update(cx, |state, cx| {
                state.remove_person_calendar("demo-sofia", cx)
            })
        });
        visual.run_until_parked();
        collect(&mut visual, Some(PEOPLE_GROUP_TAG));
        assert!(visual.debug_bounds(OTHER_PEOPLE_GROUP_TAG).is_none());
    }

    /// A colleague whose entries are still on their way is marked in every layout: an empty
    /// calendar would look like free time.
    #[gpui_kit::test]
    fn a_colleagues_calendar_says_that_it_is_loading(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.dispatch_action(OpenCalendar);
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(visual.debug_bounds(PERSON_LOADING_TAG).is_none());
        assert!(visual.debug_bounds(PEOPLE_LOADING_TAG).is_none());

        // Ticked, but nothing was loaded for this id.
        let state = visual.update(|_, cx| {
            let app = cx.global::<AppHandle>().0.clone();
            app_calendar_state::calendar(&app, cx)
        });
        let unread = |visual: &mut VisualTestContext, id: &str| {
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    let person = &mut state.people_calendars.list.people[0];
                    person.id = id.to_owned();
                    person.selected = true;
                    cx.notify();
                })
            });
            visual.run_until_parked();
        };
        unread(&mut visual, "unread");
        collect(&mut visual, Some(PERSON_LOADING_TAG));
        let pane = visual.debug_bounds(CALENDAR_PANE_TAG).expect("pane");
        let row = visual.debug_bounds(PERSON_LOADING_TAG).expect("row mark");
        assert!(row.left() >= pane.left() && row.right() <= pane.right());
        assert!(visual.debug_bounds(PEOPLE_LOADING_TAG).is_some());

        // One grid without the list has neither a title nor a row to mark.
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.update_calendar_prefs(|prefs| prefs.merge_people = true, cx)
            })
        });
        visual.simulate_resize(size(px(900.), px(800.)));
        visual.run_until_parked();
        // The change loaded the demo people again.
        unread(&mut visual, "unread-again");
        collect(&mut visual, Some(PEOPLE_LOADING_TAG));
        assert!(visual.debug_bounds(CALENDAR_PANE_TAG).is_none());
        assert!(visual.debug_bounds(PEOPLE_LOADING_TAG).is_some());
    }

    /// Opens Calls in the narrowest window at `zoom` and returns History's filters, each
    /// of which ends inside History's padding.
    fn history_filters_in_the_narrowest_window(
        cx: &mut TestAppContext,
        zoom: f32,
    ) -> Vec<Bounds<Pixels>> {
        let (handle, _) = mount(cx);
        let platform_scale = cx
            .update_window(handle, |_, window, _| window.scale_factor())
            .expect("test window");
        cx.simulate_window_scale_factor_change(handle, platform_scale * zoom);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (width, height) = SIZES[0];
        visual.simulate_resize(size(px(width / zoom), px(height / zoom)));
        visual.dispatch_action(OpenCallsTab);
        collect(&mut visual, Some(CALLS_HISTORY_FILTERS_TAG));
        let history = visual.debug_bounds(CALLS_HISTORY_TAG).expect("history");
        let padding = px(PAGE_PADDING);
        let search = visual
            .debug_bounds(CALLS_HISTORY_SEARCH_TAG)
            .expect("search");
        assert!(
            search.left() >= history.left() + padding
                && search.right() <= history.right() - padding,
            "the search {} leaves the padded History {}",
            describe(search),
            describe(history)
        );
        (0..crate::call::HistoryFilter::ALL.len())
            .map(|index| {
                let filter: &'static str =
                    Box::leak(history_filter_selector(index).into_boxed_str());
                let filter = visual.debug_bounds(filter).expect("filter");
                assert!(
                    filter.left() >= history.left() + padding
                        && filter.right() <= history.right() - padding,
                    "filter {index} {} leaves the padded History {}",
                    describe(filter),
                    describe(history)
                );
                filter
            })
            .collect()
    }

    /// In the narrowest window History's filters end inside History's padding, on one
    /// line.
    #[gpui_kit::test]
    fn calls_history_filters_fit_the_narrowest_window(cx: &mut TestAppContext) {
        let filters = history_filters_in_the_narrowest_window(cx, 1.);
        assert!(
            filters
                .iter()
                .all(|filter| filter.top() == filters[0].top()),
            "the filters do not share a line: {}",
            filters
                .iter()
                .map(|&filter| describe(filter))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    /// Zoomed in, the narrowest window has no room for the filters on one line. They
    /// wrap onto a second one and still end inside History's padding.
    #[gpui_kit::test]
    fn calls_history_filters_wrap_in_the_narrowest_zoomed_window(cx: &mut TestAppContext) {
        let filters = history_filters_in_the_narrowest_window(cx, ZOOM_STEP);
        let mut lines: Vec<Pixels> = filters.iter().map(|filter| filter.top()).collect();
        lines.dedup();
        assert_eq!(
            lines.len(),
            2,
            "the filters must take two lines at this zoom: {}",
            filters
                .iter()
                .map(|&filter| describe(filter))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    /// With the filters under it, History's title is as far from History's top as with
    /// the filters beside it, where it is level with the Speed dial title.
    #[gpui_kit::test]
    fn the_history_title_keeps_its_place_above_wrapped_filters(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut measure = |(width, height): (f32, f32)| {
            visual.simulate_resize(size(px(width), px(height)));
            visual.dispatch_action(OpenCallsTab);
            collect(&mut visual, Some(CALLS_HISTORY_TITLE_TAG));
            let history = visual.debug_bounds(CALLS_HISTORY_TAG).expect("history");
            let title = visual.debug_bounds(CALLS_HISTORY_TITLE_TAG).expect("title");
            let filters = visual
                .debug_bounds(CALLS_HISTORY_FILTERS_TAG)
                .expect("filters");
            (title.top() - history.top(), filters.top() >= title.bottom())
        };
        let (beside, wide_wraps) = measure(SIZES[1]);
        let (above, narrow_wraps) = measure(SIZES[0]);
        assert!(
            !wide_wraps && narrow_wraps,
            "the filters must be under the title only in the narrowest window for this test"
        );
        assert_eq!(
            above, beside,
            "the title moved when the filters wrapped under it"
        );
    }

    /// The dial is narrower in the narrowest window. "To:" and its input still share a
    /// line there, as in a wide window.
    #[gpui_kit::test]
    fn the_narrow_dial_keeps_its_to_field_on_one_line(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut measure = |(width, height): (f32, f32)| {
            visual.simulate_resize(size(px(width), px(height)));
            visual.dispatch_action(OpenCallsTab);
            collect(&mut visual, Some(CALLS_DIAL_TO_TAG));
            (
                visual.debug_bounds(CALLS_DIAL_TAG).expect("dial"),
                visual.debug_bounds(CALLS_DIAL_TO_TAG).expect("to field"),
            )
        };
        let (wide_dial, wide_field) = measure(SIZES[1]);
        let (narrow_dial, narrow_field) = measure(SIZES[0]);
        assert!(
            narrow_dial.size.width < wide_dial.size.width,
            "the dial {} must be narrower than {} for this test",
            describe(narrow_dial),
            describe(wide_dial)
        );
        assert_eq!(
            narrow_field.size.height,
            wide_field.size.height,
            "the To field {} is taller than on one line {}",
            describe(narrow_field),
            describe(wide_field)
        );
    }

    /// Picks a person called `name` in the Calls dial.
    fn pick_in_dial(visual: &mut VisualTestContext, name: &str) {
        let shell = visual.update(|window, cx| {
            window
                .root::<gpui_kit::base::Root>()
                .flatten()
                .and_then(|root| root.read(cx).view().clone().downcast::<AppShell>().ok())
                .expect("app shell is the root view")
        });
        let person = crate::views::new_chat::Pick {
            user_id: "demo-picked".to_owned(),
            name: name.to_owned(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        };
        visual
            .update(|_, cx| shell.update(cx, |shell, cx| shell.set_dial_people(vec![person], cx)));
    }

    /// The dial's "To:" field in a window of the given size.
    fn dial_to_field(
        visual: &mut VisualTestContext,
        (width, height): (f32, f32),
    ) -> Bounds<Pixels> {
        visual.simulate_resize(size(px(width), px(height)));
        collect(visual, Some(CALLS_DIAL_TO_TAG));
        visual.debug_bounds(CALLS_DIAL_TO_TAG).expect("to field")
    }

    /// A picked person whose name is wider than the narrow dial's field is cut short
    /// inside the field, beside "To:": the field is as tall as in a wide window. Only
    /// the name gives way: the remove button keeps its size.
    #[gpui_kit::test]
    fn a_long_name_stays_inside_the_narrow_dial(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.dispatch_action(OpenCallsTab);
        pick_in_dial(&mut visual, "Maximiliane Christina von Hohenberg-Lindqvist");
        let chip: &'static str =
            Box::leak(crate::views::new_chat::chip_selector(0).into_boxed_str());
        let remove: &'static str =
            Box::leak(crate::views::new_chat::chip_remove_selector(0).into_boxed_str());
        let wide_field = dial_to_field(&mut visual, SIZES[1]);
        let wide_chip = visual.debug_bounds(chip).expect("chip");
        let field = dial_to_field(&mut visual, SIZES[0]);
        let chip = visual.debug_bounds(chip).expect("chip");
        let remove = visual.debug_bounds(remove).expect("remove button");
        assert!(
            chip.size.width < wide_chip.size.width,
            "the chip {} must be cut short in the narrow dial for this test, it is {} in a wide one",
            describe(chip),
            describe(wide_chip)
        );
        assert!(
            chip.left() >= field.left() && chip.right() <= field.right(),
            "chip {} leaves the To field {}",
            describe(chip),
            describe(field)
        );
        assert_eq!(
            field.size.height,
            wide_field.size.height,
            "the To field {} is taller than in a wide window {}",
            describe(field),
            describe(wide_field)
        );
        assert_eq!(
            remove.size.width,
            px(crate::views::new_chat::CHIP_REMOVE_SIZE),
            "the chip's remove button {} was squeezed",
            describe(remove)
        );
    }

    /// A name short enough to share the wide dial's line with the input shares the
    /// narrow dial's line too.
    #[gpui_kit::test]
    fn a_short_name_keeps_the_narrow_dial_on_one_line(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.dispatch_action(OpenCallsTab);
        let empty = dial_to_field(&mut visual, SIZES[1]);
        pick_in_dial(&mut visual, "Li");
        let wide = dial_to_field(&mut visual, SIZES[1]);
        let narrow = dial_to_field(&mut visual, SIZES[0]);
        assert_eq!(
            wide.size.height,
            empty.size.height,
            "the name must share the wide dial's line with the input for this test: {}",
            describe(wide)
        );
        assert_eq!(
            narrow.size.height,
            wide.size.height,
            "the To field {} is taller than in a wide window {}",
            describe(narrow),
            describe(wide)
        );
    }

    const PINNED_CHAT: &str = "demo-chat-release";
    const PINNED_CHANNEL: &str = "demo-channel-1-1";

    #[gpui_kit::test]
    fn the_pin_banner_top_gap_matches_its_side_gaps(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    state.select(Selection::Chat(PINNED_CHAT.to_owned()), cx)
                })
            });
            collect(&mut visual, Some(PIN_BANNER_TAG));
            let banner = visual.debug_bounds(PIN_BANNER_TAG).expect("pin banner");
            let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
            let divider = visual.debug_bounds(HEADER_DIVIDER).expect("header divider");
            let gaps = [
                ("top", f32::from(banner.top() - timeline.top())),
                ("left", f32::from(banner.left() - timeline.left())),
                ("right", f32::from(timeline.right() - banner.right())),
                ("below divider", f32::from(banner.top() - divider.bottom())),
            ];
            let runway = runway_margin(f32::from(timeline.size.width) - 2. * BANNER_INSET);
            let sides_ok = gaps[1..3]
                .iter()
                .all(|(_, gap)| (gap - BANNER_INSET - runway).abs() <= INSET_TOLERANCE);
            let vertical_ok = [gaps[0].1, gaps[3].1]
                .iter()
                .all(|gap| (gap - BANNER_INSET).abs() <= INSET_TOLERANCE);
            if !sides_ok || !vertical_ok {
                found.push(format!(
                    "pin banner@{width}x{height}: gaps {gaps:?} must all be {BANNER_INSET}"
                ));
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// A popped-out chat keeps its own selection, so its header's call button must call
    /// that chat and not the one the main window shows.
    #[gpui_kit::test]
    fn a_popped_out_chat_calls_its_own_chat(cx: &mut TestAppContext) {
        use crate::views::call_controls::HEADER_CALL_TAG;
        const POPPED_OUT: &str = "demo-chat-mara";
        // A meeting chat cannot be called: a call that went to it is refused. Of the two
        // chats, only the popped-out one gets as far as placing a call.
        const IN_MAIN_WINDOW: &str = "demo-chat-meeting-standup";
        const TRIED_TO_CALL: &str = "Not connected to Teams yet";
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            let state = state.read(cx);
            let in_main_window = state
                .sidebar
                .chats
                .iter()
                .find(|chat| chat.id == IN_MAIN_WINDOW)
                .expect("the meeting chat");
            let callable =
                crate::call::plan_for_chat(in_main_window, state.directory.me.as_ref()).is_some();
            assert!(!callable, "the test needs a chat that cannot be called");
        });
        visual.update(|_, cx| {
            let target = crate::views::app_hooks::PopOutTarget {
                conversation_id: POPPED_OUT.to_owned(),
                thread_root: None,
            };
            crate::views::chat_pop_out::pop_out(&state, &target, cx);
            state.update(cx, |state, cx| {
                // Outside demo mode a test has no connection, so no call starts. The
                // notice tells whether the app tried to place the call or refused the chat.
                state.mode.demo = false;
                state.select(Selection::Chat(IN_MAIN_WINDOW.to_owned()), cx)
            });
        });
        collect(&mut visual, None);
        let pop_out = visual
            .update(|window, cx| {
                let main = window.window_handle();
                cx.windows().into_iter().find(|handle| *handle != main)
            })
            .expect("pop-out window");
        let mut popped = VisualTestContext::from_window(pop_out, &visual);
        collect(&mut popped, Some(HEADER_CALL_TAG));
        let button = popped.debug_bounds(HEADER_CALL_TAG).expect("call button");
        popped.simulate_click(button.center(), Default::default());
        popped.run_until_parked();
        let notice = popped.update(|_, cx| {
            let state = state.read(cx);
            assert!(state.call.is_none());
            state.notice.as_ref().map(|notice| notice.text.clone())
        });
        assert_eq!(notice.as_deref(), Some(TRIED_TO_CALL));
    }

    #[gpui_kit::test]
    fn an_entry_of_the_app_bar_can_be_dragged_to_another_place(cx: &mut TestAppContext) {
        const CALENDAR: &str = "rail/calendar";
        const CHAT: &str = "rail/chat";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        collect(&mut visual, Some(CALENDAR));
        let mut top = |tag| visual.debug_bounds(tag).expect(tag).top();
        assert!(top(CHAT) < top(CALENDAR));
        let (from, to) = (
            visual.debug_bounds(CALENDAR).unwrap().center(),
            visual.debug_bounds(CHAT).unwrap().center(),
        );
        visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
        for part in [0.2, 0.6, 1.] {
            let step = point(from.x, from.y + (to.y - from.y) * part);
            visual.simulate_mouse_move(step, MouseButton::Left, Default::default());
        }
        visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
        collect(&mut visual, Some(CALENDAR));
        let mut top = |tag| visual.debug_bounds(tag).expect(tag).top();
        assert!(top(CALENDAR) < top(CHAT));
        let saved = app.read_with(&visual, |state, _| {
            state.store.meta("appearance.rail_order").unwrap()
        });
        assert_eq!(
            saved.as_deref(),
            Some("activity,calendar,chat,teams,meet,calls,agents")
        );
    }

    #[gpui_kit::test]
    fn header_buttons_and_their_arrows_are_large_enough_to_hit(cx: &mut TestAppContext) {
        use crate::views::call_controls::{HEADER_CALL_OPTIONS_TAG, HEADER_CALL_TAG};
        use crate::views::sidebar::NEW_ITEMS_TAG;
        const SMALLEST: f32 = 24.;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat("demo-chat-mara".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(HEADER_CALL_TAG));
        let mut bounds = |tag| visual.debug_bounds(tag).expect(tag);
        for tag in [HEADER_CALL_TAG, HEADER_CALL_OPTIONS_TAG, NEW_ITEMS_TAG] {
            let size = bounds(tag).size;
            assert!(
                size.width >= px(SMALLEST) && size.height >= px(SMALLEST),
                "{tag}: {size:?}"
            );
        }
        assert_eq!(
            bounds(HEADER_CALL_TAG).size.height,
            bounds(HEADER_CALL_OPTIONS_TAG).size.height
        );
    }

    #[gpui_kit::test]
    fn the_progress_of_a_sync_moves_nothing_in_the_chat_list(cx: &mut TestAppContext) {
        use crate::views::sidebar::sync_line::{SYNC_LINE_TAG, SYNC_NOTE_TAG};
        const ROW: &str = "demo-chat-mara";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        collect(&mut visual, None);
        let row = |visual: &mut VisualTestContext| {
            let selector: &'static str =
                Box::leak(crate::views::sidebar::chat_row_selector(ROW).into_boxed_str());
            visual.debug_bounds(selector).expect("row")
        };
        let before = row(&mut visual);
        let mut report = |visual: &mut VisualTestContext, progress| {
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.apply(crate::backend::BackendEvent::SyncProgress(progress), cx)
                })
            });
        };
        let progress = crate::backend::SyncProgress { done: 3, total: 8 };
        report(&mut visual, Some(progress));
        collect(&mut visual, Some(SYNC_LINE_TAG));
        assert!(visual.debug_bounds(SYNC_NOTE_TAG).is_some());
        assert_eq!(row(&mut visual), before);

        report(&mut visual, None);
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_secs(1));
        collect(&mut visual, None);
        assert!(visual.debug_bounds(SYNC_LINE_TAG).is_none());
        assert_eq!(row(&mut visual), before);
    }

    #[gpui_kit::test]
    fn the_people_in_a_running_group_call_are_listed_without_joining(cx: &mut TestAppContext) {
        use crate::views::call_controls::HEADER_JOIN_CALL_TAG;
        use crate::views::call_people::{
            CALL_PEOPLE_LIST, CALL_PEOPLE_POPUP, HEADER_CALL_PEOPLE_TAG,
        };
        const CHAT: &str = "demo-chat-muted-lunch";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(CHAT.to_owned()), cx)
            })
        });
        let mut widths = Vec::new();
        for width in [1280., 760.] {
            visual.simulate_resize(size(px(width), px(800.)));
            collect(&mut visual, Some(HEADER_CALL_PEOPLE_TAG));
            let people = visual.debug_bounds(HEADER_CALL_PEOPLE_TAG).unwrap();
            widths.push(people.size.width);
            let join = visual.debug_bounds(HEADER_JOIN_CALL_TAG).unwrap();
            assert!(people.right() <= join.left(), "at {width}");
            visual.simulate_click(people.center(), Default::default());
            collect(&mut visual, Some(CALL_PEOPLE_LIST));
            let popup = visual.debug_bounds(CALL_PEOPLE_POPUP).unwrap();
            assert!(popup.left() >= px(0.) && popup.right() <= px(width));
            assert!(popup.top() >= people.bottom(), "at {width}");
            let list = visual.debug_bounds(CALL_PEOPLE_LIST).unwrap();
            visual.simulate_event(ScrollWheelEvent {
                position: list.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-2_000.))),
                ..Default::default()
            });
            collect(&mut visual, None);
            let last = visual.debug_bounds("call-people-popup/row-10").unwrap();
            assert!(last.bottom() <= list.bottom() + px(0.5), "at {width}");
            visual
                .update(|_, cx| assert!(app.read(cx).prejoin.is_none(), "looking is not joining"));
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert!(visual.debug_bounds(CALL_PEOPLE_POPUP).is_none());
        }
        assert!(widths[1] < widths[0], "a narrow header shows no faces");
        let join = visual.debug_bounds(HEADER_JOIN_CALL_TAG).unwrap();
        visual.simulate_click(join.center(), Default::default());
        visual.update(|_, cx| assert!(app.read(cx).prejoin.is_some(), "Join joins"));
    }

    #[gpui_kit::test]
    fn the_chat_header_unfolds_again_when_people_leave_its_call(cx: &mut TestAppContext) {
        use crate::views::conversation::chat_header_actions::{
            CHAT_HEADER_FIND_TAG, CHAT_HEADER_MORE_TAG,
        };
        const CHAT: &str = "demo-chat-muted-lunch";
        const STEP: f32 = 20.;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let call = visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.select(Selection::Chat(CHAT.to_owned()), cx);
                state.live_meetings[CHAT].clone()
            })
        });
        let mut shows_every_button = |people: usize, width: f32| {
            let mut call = call.clone();
            call.attendance.people.truncate(people);
            call.attendance.count = people;
            visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.apply_live_meeting(CHAT.to_owned(), Some(call), cx)
                })
            });
            visual.simulate_resize(size(px(width), px(800.)));
            collect(&mut visual, Some(CHAT_HEADER_MORE_TAG));
            let more = visual.debug_bounds(CHAT_HEADER_MORE_TAG).expect("More");
            let main = visual.debug_bounds("shell/islands/main").expect("main");
            assert!(more.right() <= main.right(), "{people} at {width} px");
            visual.debug_bounds(CHAT_HEADER_FIND_TAG).is_some()
        };
        let mut fits = 1600.;
        while shows_every_button(1, fits - STEP) {
            fits -= STEP;
        }
        assert!(!shows_every_button(3, fits), "three faces need more room");
        assert!(shows_every_button(1, fits), "one face leaves it again");
    }

    #[gpui_kit::test]
    fn a_running_group_call_puts_join_in_place_of_meet_now(cx: &mut TestAppContext) {
        use crate::views::call_controls::{HEADER_CALL_TAG, HEADER_JOIN_CALL_TAG};
        const CHAT: &str = "demo-chat-muted-lunch";
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for width in [1280., 760.] {
            visual.simulate_resize(size(px(width), px(800.)));
            let live = visual.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.select(Selection::Chat(CHAT.to_owned()), cx);
                    state.live_meetings[CHAT].clone()
                })
            });
            for (call, shown, hidden) in [
                (Some(live.clone()), HEADER_JOIN_CALL_TAG, HEADER_CALL_TAG),
                (None, HEADER_CALL_TAG, HEADER_JOIN_CALL_TAG),
                (Some(live), HEADER_JOIN_CALL_TAG, HEADER_CALL_TAG),
            ] {
                visual.update(|_, cx| {
                    app.update(cx, |state, cx| {
                        state.apply_live_meeting(CHAT.to_owned(), call, cx)
                    })
                });
                collect(&mut visual, Some(shown));
                let button = visual.debug_bounds(shown).unwrap();
                assert!(button.right() <= px(width), "at {width}");
                assert!(visual.debug_bounds(hidden).is_none(), "at {width}");
            }
        }
    }

    #[gpui_kit::test]
    fn the_join_button_becomes_back_to_meeting_after_joining(cx: &mut TestAppContext) {
        use crate::views::call_controls::{HEADER_BACK_TO_MEETING_TAG, HEADER_JOIN_TAG};
        const JOINED: &str = "demo-chat-meeting-standup";
        const OTHER: &str = "demo-chat-meeting-retro";
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let (call_handle, _control) = calling::call_channel();
        for width in [1280., 760.] {
            visual.simulate_resize(size(px(width), px(800.)));
            for (joined, chat, shown, hidden) in [
                (false, JOINED, HEADER_JOIN_TAG, HEADER_BACK_TO_MEETING_TAG),
                (true, OTHER, HEADER_JOIN_TAG, HEADER_BACK_TO_MEETING_TAG),
                (true, JOINED, HEADER_BACK_TO_MEETING_TAG, HEADER_JOIN_TAG),
            ] {
                visual.update(|_, cx| {
                    state.update(cx, |state, cx| {
                        state.call = joined.then(|| {
                            crate::call::ActiveCall::new(
                                1,
                                crate::call::CallModel::meeting("Standup", false),
                                call_handle.commands.clone(),
                                Some(JOINED.into()),
                                call_handle.video.clone(),
                            )
                        });
                        state.select(Selection::Chat(chat.to_owned()), cx);
                        cx.notify();
                    })
                });
                collect(&mut visual, Some(shown));
                assert!(visual.debug_bounds(shown).is_some(), "{chat} at {width}");
                assert!(visual.debug_bounds(hidden).is_none(), "{chat} at {width}");
            }
            // The same chat stays open while the call ends and starts again.
            let mut away = None;
            for shown in [HEADER_JOIN_TAG, HEADER_BACK_TO_MEETING_TAG] {
                visual.update(|_, cx| {
                    state.update(cx, |state, cx| {
                        std::mem::swap(&mut state.call, &mut away);
                        cx.emit(crate::app_state::AppEvent::Call);
                    })
                });
                collect(&mut visual, Some(shown));
                assert!(visual.debug_bounds(shown).is_some(), "at {width}");
            }
            let button = visual.debug_bounds(HEADER_BACK_TO_MEETING_TAG).unwrap();
            assert!(button.right() <= px(width));
            visual.simulate_click(button.center(), Default::default());
            visual.update(|_, cx| {
                let raised = state.read(cx).raise_call_window;
                assert!(raised, "at {width}");
            });
        }
    }

    #[gpui_kit::test]
    fn channels_show_no_pin_banner_like_teams(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel(PINNED_CHANNEL.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(TIMELINE_TAG));
        assert!(visual.debug_bounds(PIN_BANNER_TAG).is_none());
    }

    fn open_channel(cx: &mut TestAppContext, awaited: &'static str) -> VisualTestContext {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel(PINNED_CHANNEL.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(awaited));
        visual
    }

    #[gpui_kit::test]
    fn a_threads_channel_keeps_its_composer_below_the_posts_whatever_the_order(
        cx: &mut TestAppContext,
    ) {
        use crate::chat_settings_actions::ChannelPostOrder;

        let composer_tag = COMPOSER_BOX_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.set_channel_post_order(ChannelPostOrder::NewestFirst, cx);
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("channel timeline");
        let composer = visual.debug_bounds(composer_tag).expect("channel composer");
        assert!(composer.top() >= timeline.bottom());
    }

    #[gpui_kit::test]
    fn the_footer_of_a_threads_post_opens_its_thread(cx: &mut TestAppContext) {
        let composer_tag = COMPOSER_BOX_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        assert!(visual.debug_bounds(POST_CARD_TAG).is_none());
        assert!(visual.debug_bounds(composer_tag).is_some());
        let footer = visual.debug_bounds(THREAD_FOOTER_TAG).expect("footer");
        visual.simulate_click(footer.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_TAG));
        // The thread opens beside the posts, which keep their footers and their composer.
        assert!(visual.debug_bounds(THREAD_FOOTER_TAG).is_some());
        assert!(visual.debug_bounds(composer_tag).is_some());
        let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("thread pane");
        let main = visual.debug_bounds(MAIN).expect("main island");
        assert!(
            (f32::from(main.right() - pane.right())).abs() < INSET_TOLERANCE,
            "pane {pane:?} must end at the main island edge {main:?}"
        );
        assert!(
            pane.top() >= main.top() && pane.bottom() <= main.bottom() + px(INSET_TOLERANCE),
            "pane {pane:?} must stay inside the main island {main:?}"
        );
        // The pane has a timeline and a composer with the same tags as the channel, so the footer
        // of a post stands for the column of the channel.
        let footer = visual.debug_bounds(THREAD_FOOTER_TAG).expect("footer");
        assert!(
            footer.right() <= pane.left() + px(INSET_TOLERANCE),
            "the channel column {footer:?} must end where the pane {pane:?} starts"
        );
    }

    #[gpui_kit::test]
    fn the_line_of_a_shared_reply_ends_in_a_dots_inside_a_narrow_timeline(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(900.), px(820.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_REPLIED_IN_TAG));
        let line = visual
            .debug_bounds(THREAD_REPLIED_IN_TAG)
            .expect("the line of the shared reply");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            line.right() <= timeline.right(),
            "the line {line:?} must not run past the timeline {timeline:?}"
        );
    }

    #[gpui_kit::test]
    fn the_line_of_a_shared_reply_opens_the_thread_it_belongs_to(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_REPLIED_IN_TAG));
        let line = visual
            .debug_bounds(THREAD_REPLIED_IN_TAG)
            .expect("the line of the shared reply");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            line.left() >= timeline.left() && line.right() <= timeline.right(),
            "the line {line:?} must stay inside the timeline {timeline:?}"
        );
        visual.simulate_click(line.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_TAG));
        assert!(visual.debug_bounds(THREAD_PANE_TAG).is_some());
        // The thread of the post, not a thread of the reply: the channel reopens on it.
        let open = visual.update(|_, cx| {
            state
                .read(cx)
                .store
                .meta("ui.thread_pane.demo-channel-1-2")
                .unwrap()
        });
        assert_eq!(open.as_deref(), Some("i3"));
        // The reply is shown in the pane the way a jump to it shows it.
        collect(&mut visual, Some(JUMP_TINT_TAG));
        let pane = visual.debug_bounds(THREAD_PANE_TAG).unwrap();
        let tint = visual
            .debug_bounds(JUMP_TINT_TAG)
            .expect("the reply is highlighted");
        assert!(
            tint.left() >= pane.left(),
            "the highlight {tint:?} is in the pane {pane:?}, not on the post in the channel"
        );
    }

    #[gpui_kit::test]
    fn a_reply_shared_to_a_chat_opens_its_thread_with_the_send_to_choice(cx: &mut TestAppContext) {
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(900.), px(1400.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Chat("demo-chat-atlas".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_REPLIED_IN_TAG));
        let line = visual
            .debug_bounds(THREAD_REPLIED_IN_TAG)
            .expect("the line of the shared reply");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            line.left() >= timeline.left() && line.right() <= timeline.right(),
            "the line {line:?} must stay inside the timeline {timeline:?}"
        );
        visual.simulate_click(line.center(), Default::default());
        for language in ["en", "fr", "vi"] {
            app_base::ui_locale::apply_locale(language);
            collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
            let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("pane");
            let choice = visual
                .debug_bounds(THREAD_PANE_SEND_TO_TAG)
                .expect("choice");
            assert!(
                choice.left() >= pane.left() && choice.right() <= pane.right(),
                "{language}: the choice {choice:?} must stay inside the pane {pane:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn the_send_to_choice_of_a_threads_channel_stays_inside_its_pane(cx: &mut TestAppContext) {
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let footer = visual.debug_bounds(THREAD_FOOTER_TAG).expect("footer");
        visual.simulate_click(footer.center(), Default::default());
        let mut thread_only_width = None;
        for language in ["en", "de", "fr", "ru", "vi"] {
            app_base::ui_locale::apply_locale(language);
            collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
            let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("pane");
            let choice = visual
                .debug_bounds(THREAD_PANE_SEND_TO_TAG)
                .expect("the choice, not the text, in a Threads channel");
            assert!(
                choice.left() >= pane.left() && choice.right() <= pane.right(),
                "{language}: the choice {choice:?} must stay inside the pane {pane:?}"
            );
            thread_only_width.get_or_insert(choice.size.width);
        }
        // The longer label, "thread and channel": open the menu, take its second entry.
        app_base::ui_locale::apply_locale("en");
        collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
        let choice = visual
            .debug_bounds(THREAD_PANE_SEND_TO_TAG)
            .expect("choice");
        visual.simulate_click(choice.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
        visual.simulate_keystrokes("down down enter");
        collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
        for language in ["en", "de", "fr", "ru", "vi"] {
            app_base::ui_locale::apply_locale(language);
            collect(&mut visual, Some(THREAD_PANE_SEND_TO_TAG));
            let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("pane");
            let choice = visual
                .debug_bounds(THREAD_PANE_SEND_TO_TAG)
                .expect("the choice stays");
            assert!(
                choice.left() >= pane.left() && choice.right() <= pane.right(),
                "{language}: the long label {choice:?} must stay inside the pane {pane:?}"
            );
            if language == "en" {
                assert!(
                    Some(choice.size.width) > thread_only_width,
                    "the menu entry was taken: the label is longer now"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn the_thread_pane_is_resized_by_dragging_its_left_edge(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let footer = visual.debug_bounds(THREAD_FOOTER_TAG).expect("footer");
        visual.simulate_click(footer.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_HANDLE_TAG));
        let width = |visual: &mut VisualTestContext| {
            f32::from(
                visual
                    .debug_bounds(THREAD_PANE_TAG)
                    .expect("pane")
                    .size
                    .width,
            )
        };
        let grip = |visual: &mut VisualTestContext| {
            visual
                .debug_bounds(THREAD_PANE_HANDLE_TAG)
                .expect("pane handle")
                .center()
        };
        let drag = |visual: &mut VisualTestContext, distance: f32| {
            let from = grip(visual);
            let to = point(from.x + px(distance), from.y);
            let start = point(from.x + px(distance.signum() * 10.), from.y);
            visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
            visual.simulate_mouse_move(start, MouseButton::Left, Default::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Default::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
            collect(visual, Some(THREAD_PANE_HANDLE_TAG));
        };
        let main = f32::from(visual.debug_bounds(MAIN).expect("main island").size.width);
        let before = width(&mut visual);
        // Dragging left makes the pane wider.
        drag(&mut visual, -60.);
        assert!((width(&mut visual) - (before + 60.)).abs() <= 1.5);
        // The posts keep their room, and the pane its minimum.
        drag(&mut visual, -2000.);
        let widest = width(&mut visual);
        assert!((widest - (main - 360.)).abs() <= 1.5, "widest {widest}");
        drag(&mut visual, 2000.);
        assert!((width(&mut visual) - 280.).abs() <= 1.5);
        let main_after = visual.debug_bounds(MAIN).expect("main island");
        let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("pane");
        assert!(pane.right() <= main_after.right() + px(1.));
        // A double click on the edge goes back to the default width.
        let at = grip(&mut visual);
        for click_count in [1, 2] {
            visual.simulate_event(MouseDownEvent {
                position: at,
                click_count,
                ..Default::default()
            });
            visual.simulate_event(MouseUpEvent {
                position: at,
                click_count,
                ..Default::default()
            });
        }
        collect(&mut visual, Some(THREAD_PANE_HANDLE_TAG));
        assert!((width(&mut visual) - 360.).abs() <= 1.5);
    }

    /// The lowest message bubble that starts at or right of `from`, which tells the pane from the posts.
    fn lowest_bubble(visual: &mut VisualTestContext, from: Pixels) -> Option<Bounds<Pixels>> {
        BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .filter(|bubble| bubble.left() >= from)
            .max_by_key(|bubble| bubble.bottom())
    }

    #[gpui_kit::test]
    fn a_short_threads_channel_rests_against_its_composer(cx: &mut TestAppContext) {
        let composer_tag = COMPOSER_BOX_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        // Tall enough that the few demo posts do not fill it.
        visual.simulate_resize(size(px(1280.), px(1600.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("channel timeline");
        let composer = visual.debug_bounds(composer_tag).expect("channel composer");
        let last = lowest_bubble(&mut visual, timeline.left()).expect("a post");
        let first = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .min_by_key(|bubble| bubble.top())
            .expect("a post");
        assert!(
            composer.top() - last.bottom() < px(80.),
            "the last post {last:?} must end right above the composer {composer:?}"
        );
        assert!(
            first.top() - timeline.top() > px(200.),
            "the free room belongs above the first post {first:?}, not below the last"
        );
    }

    #[gpui_kit::test]
    fn the_subject_line_of_a_threads_channel_sits_under_the_format_bar_inside_the_composer(
        cx: &mut TestAppContext,
    ) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(COMPOSER_FORMAT_TAG));
        assert!(
            visual.debug_bounds(CHAT_SUBJECT_TAG).is_none(),
            "the empty subject line is shown with the format bar closed"
        );
        let toggle = visual
            .debug_bounds(COMPOSER_FORMAT_TAG)
            .expect("format toggle");
        visual.simulate_click(toggle.center(), Default::default());
        collect(&mut visual, Some(CHAT_SUBJECT_TAG));
        let mut bounds_of = |path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} missing"))
        };
        let composer = bounds_of(COMPOSER_BOX_TAG);
        let format_bar = bounds_of(COMPOSER_FORMAT_BAR_TAG);
        let subject = bounds_of(CHAT_SUBJECT_TAG);
        let input = bounds_of(COMPOSER_INPUT_TAG);
        let timeline = bounds_of(TIMELINE_TAG);
        // Subject, then format bar, then the text, all inside the composer and under the posts.
        assert!(subject.top() >= composer.top() && subject.bottom() <= composer.bottom());
        assert!(
            format_bar.bottom() <= subject.top() + px(1.),
            "the subject line {subject:?} must sit under the format bar {format_bar:?}"
        );
        assert!(
            subject.bottom() <= input.top() + px(1.),
            "the subject line {subject:?} must end above the text {input:?}"
        );
        assert!(
            composer.top() >= timeline.bottom() - px(1.),
            "the grown composer {composer:?} must not cover the posts {timeline:?}"
        );
        assert!(subject.left() >= composer.left() && subject.right() <= composer.right());
    }

    #[gpui_kit::test]
    fn a_long_threads_channel_still_fills_the_view(cx: &mut TestAppContext) {
        let composer_tag = COMPOSER_BOX_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(560.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(composer_tag));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("channel timeline");
        let composer = visual.debug_bounds(composer_tag).expect("channel composer");
        let last = lowest_bubble(&mut visual, timeline.left()).expect("a post");
        assert!(composer.top() >= timeline.bottom());
        assert!(
            last.bottom() <= timeline.bottom() + px(1.),
            "the posts {last:?} must stay inside the timeline {timeline:?}"
        );
        // It rests on its newest post, not on the oldest ones.
        assert!(
            timeline.bottom() - last.bottom() < px(60.),
            "the newest post {last:?} must end at the bottom of the timeline {timeline:?}"
        );
        // The list fills the view: no free room above the posts.
        let first = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .filter(|bubble| bubble.left() >= timeline.left())
            .min_by_key(|bubble| bubble.top())
            .expect("a post");
        assert!(
            first.top() - timeline.top() < px(120.),
            "the first post {first:?} must start at the top of the timeline {timeline:?}"
        );
    }

    #[gpui_kit::test]
    fn a_short_thread_rests_against_the_pane_composer(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(1600.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let footer = visual.debug_bounds(THREAD_FOOTER_TAG).expect("footer");
        visual.simulate_click(footer.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_TAG));
        let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("thread pane");
        let last = lowest_bubble(&mut visual, pane.left()).expect("a reply in the pane");
        let first = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .filter(|bubble| bubble.left() >= pane.left())
            .min_by_key(|bubble| bubble.top())
            .expect("the post in the pane");
        // The send-to line and the composer sit under the posts, about 130 px together.
        assert!(
            pane.bottom() - last.bottom() < px(260.),
            "the last reply {last:?} must end right above the composer of the pane {pane:?}"
        );
        assert!(
            first.top() - pane.top() > px(200.),
            "the free room belongs above the thread {first:?}"
        );
    }

    #[gpui_kit::test]
    fn a_titled_post_of_a_threads_channel_shows_its_title_in_the_bubble(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(SUBJECT_TAG));
        let subject = visual.debug_bounds(SUBJECT_TAG).expect("the post title");
        let bubble = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .find(|bubble| bubble.contains(&subject.center()))
            .expect("the title sits inside a bubble");
        assert!(subject.left() >= bubble.left() && subject.right() <= bubble.right());
    }

    #[gpui_kit::test]
    fn a_threads_post_has_a_reply_in_thread_button_that_opens_its_thread(cx: &mut TestAppContext) {
        let composer_tag = COMPOSER_BOX_TAG;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel("demo-channel-1-2".to_owned()), cx)
            })
        });
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        // The list also draws rows beyond the window, so the first bubble is not always on screen.
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        let bubble = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .find(|bounds| timeline.contains(&bounds.center()))
            .expect("a post bubble in view");
        visual.simulate_mouse_move(bubble.center(), None, Default::default());
        collect(&mut visual, Some(TOOLBAR_THREAD_TAG));
        let toolbar = visual.debug_bounds(MESSAGE_TOOLBAR_TAG).expect("toolbar");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        let button = visual
            .debug_bounds(TOOLBAR_THREAD_TAG)
            .expect("Reply in thread button");
        assert!(
            visual.debug_bounds(TOOLBAR_REPLY_TAG).is_none(),
            "Teams has no second reply button on a post of a Threads channel"
        );
        assert!(
            button.left() >= toolbar.left()
                && button.right() <= toolbar.right()
                && toolbar.left() >= timeline.left() - px(TOLERANCE)
                && toolbar.right() <= timeline.right() + px(TOLERANCE),
            "the button and the toolbar stay inside: button {button:?} toolbar {toolbar:?} timeline {timeline:?}"
        );
        // A narrow window and compact density leave the longer bar inside the timeline too.
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.save_chat_setting(
                    teams_core::ChatSettingChange::MessageDensity(
                        teams_core::MessageDensity::Compact,
                    ),
                    cx,
                );
            });
        });
        visual.simulate_resize(size(px(760.), px(800.)));
        collect(&mut visual, Some(THREAD_FOOTER_TAG));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        let bubble = BUBBLE_TAGS
            .iter()
            .filter_map(|tag| visual.debug_bounds(tag))
            .find(|bounds| timeline.contains(&bounds.center()))
            .expect("a compact post bubble in view");
        visual.simulate_mouse_move(bubble.center(), None, Default::default());
        collect(&mut visual, Some(TOOLBAR_THREAD_TAG));
        let toolbar = visual.debug_bounds(MESSAGE_TOOLBAR_TAG).expect("toolbar");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            visual.debug_bounds(TOOLBAR_THREAD_TAG).is_some()
                && toolbar.left() >= timeline.left() - px(TOLERANCE)
                && toolbar.right() <= timeline.right() + px(TOLERANCE),
            "compact narrow toolbar stays inside: toolbar {toolbar:?} timeline {timeline:?}"
        );
        let button = visual.debug_bounds(TOOLBAR_THREAD_TAG).expect("button");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(THREAD_PANE_TAG));
        // Opening a thread leaves the channel on its posts, and no post gets a quote.
        assert!(visual.debug_bounds(composer_tag).is_some());
        // Too narrow to sit beside the posts, the pane covers them and stays inside the island.
        let pane = visual.debug_bounds(THREAD_PANE_TAG).expect("thread pane");
        let main = visual.debug_bounds(MAIN).expect("main island");
        assert!(
            pane.left() >= main.left() && pane.right() <= main.right() + px(TOLERANCE),
            "narrow pane {pane:?} stays inside the main island {main:?}"
        );
        // The follow button sits in the pane header, inside the pane and left of the close button.
        collect(&mut visual, Some(THREAD_PANE_FOLLOW_TAG));
        let follow = visual
            .debug_bounds(THREAD_PANE_FOLLOW_TAG)
            .expect("follow button");
        assert!(
            follow.left() >= pane.left() && follow.right() <= pane.right(),
            "the follow button {follow:?} stays inside the pane {pane:?}"
        );
    }

    #[gpui_kit::test]
    fn channel_composer_follows_the_selected_post_order(cx: &mut TestAppContext) {
        use crate::chat_settings_actions::ChannelPostOrder;

        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel(PINNED_CHANNEL.to_owned()), cx);
            });
        });
        let composer_tag = crate::views::post_card::POST_IN_CHANNEL_TAG;
        collect(&mut visual, Some(composer_tag));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("channel timeline");
        let composer = visual.debug_bounds(composer_tag).expect("channel composer");
        assert!(composer.bottom() <= timeline.top());

        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.set_channel_post_order(ChannelPostOrder::OldestFirst, cx);
            });
        });
        collect(&mut visual, Some(composer_tag));
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("channel timeline");
        let composer = visual.debug_bounds(composer_tag).expect("channel composer");
        assert!(composer.top() >= timeline.bottom());
    }

    #[gpui_kit::test]
    fn the_new_post_is_one_card_with_subject_divider_format_bar_and_post_button(
        cx: &mut TestAppContext,
    ) {
        let mut visual = open_channel(cx, crate::views::post_card::POST_IN_CHANNEL_TAG);
        let open = visual
            .debug_bounds(crate::views::post_card::POST_IN_CHANNEL_TAG)
            .expect("post in channel card");
        visual.simulate_click(open.center(), Default::default());
        collect(&mut visual, Some(POST_CARD_SEND_TAG));
        let mut bounds_of = |path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} missing"))
        };
        let card = bounds_of(COMPOSER_BOX_TAG);
        let header = bounds_of(POST_CARD_HEADER_TAG);
        let subject = bounds_of(POST_CARD_SUBJECT_TAG);
        let divider = bounds_of(POST_CARD_DIVIDER_TAG);
        let format_bar = bounds_of(COMPOSER_FORMAT_BAR_TAG);
        let footer = bounds_of(POST_CARD_FOOTER_TAG);
        let send = bounds_of(POST_CARD_SEND_TAG);
        assert!(
            visual.debug_bounds(COMPOSER_SEND_TAG).is_none(),
            "chat send button shown in a post"
        );
        assert!(
            visual.debug_bounds(COMPOSER_FORMAT_TAG).is_none(),
            "format toggle shown although the bar stays open"
        );
        assert!(header.bottom() <= subject.top() && subject.bottom() <= divider.top());
        assert!(divider.bottom() <= format_bar.top() && format_bar.bottom() <= footer.top());
        assert!(
            f32::from(divider.left() - card.left()).abs() < 1.5
                && f32::from(card.right() - divider.right()).abs() < 1.5,
            "subject divider {} does not run edge to edge in {}",
            describe(divider),
            describe(card)
        );
        let side = f32::from(card.right() - send.right());
        let bottom = f32::from(card.bottom() - send.bottom());
        assert!(
            (side - bottom).abs() < TOLERANCE,
            "Post button insets: side {side}, bottom {bottom}"
        );
    }

    #[gpui_kit::test]
    fn announcement_mode_puts_the_banner_between_author_and_subheading(cx: &mut TestAppContext) {
        let mut visual = open_channel(cx, crate::views::post_card::POST_IN_CHANNEL_TAG);
        let open = visual
            .debug_bounds(crate::views::post_card::POST_IN_CHANNEL_TAG)
            .expect("post in channel card");
        visual.simulate_click(open.center(), Default::default());
        collect(&mut visual, Some(POST_ANNOUNCEMENT_TOGGLE_TAG));
        let toggle = visual
            .debug_bounds(POST_ANNOUNCEMENT_TOGGLE_TAG)
            .expect("announcement toggle in the format bar");
        let format_bar = visual
            .debug_bounds(COMPOSER_FORMAT_BAR_TAG)
            .expect("format bar");
        assert!(
            format_bar.contains(&toggle.center()),
            "toggle outside the format bar"
        );
        visual.simulate_click(toggle.center(), Default::default());
        collect(&mut visual, Some(POST_ANNOUNCEMENT_TAG));
        let mut bounds_of = |path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} missing"))
        };
        let card = bounds_of(COMPOSER_BOX_TAG);
        let header = bounds_of(POST_CARD_HEADER_TAG);
        let banner = bounds_of(POST_ANNOUNCEMENT_TAG);
        let subject = bounds_of(POST_CARD_SUBJECT_TAG);
        assert!(header.bottom() <= banner.top() && banner.bottom() <= subject.top());
        let gap = f32::from(subject.top() - banner.bottom());
        assert!(gap >= 6., "subheading {gap} px under the banner");
        let audience = bounds_of(POST_AUDIENCE_TAG);
        assert!(
            audience.bottom() <= card.top(),
            "audience hint not above the card"
        );
        let left = f32::from(banner.left() - card.left());
        let right = f32::from(card.right() - banner.right());
        assert!(
            (left - right).abs() < TOLERANCE,
            "banner insets: left {left}, right {right}"
        );
    }

    #[gpui_kit::test]
    fn channel_posts_start_the_body_at_the_avatar_edge_like_teams(cx: &mut TestAppContext) {
        let mut visual = open_channel(cx, POST_FOOTER_AVATAR_TAG);
        let bounds_of = |visual: &mut VisualTestContext, path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} rendered"))
        };
        let card = bounds_of(&mut visual, POST_CARD_TAG);
        let avatar = bounds_of(&mut visual, POST_AVATAR_TAG);
        let body = bounds_of(&mut visual, POST_BODY_TAG);
        let footer_avatar = bounds_of(&mut visual, POST_FOOTER_AVATAR_TAG);
        let side = f32::from(avatar.left() - card.left());
        let checks = [
            ("body left", f32::from(body.left() - avatar.left())),
            (
                "footer avatar left",
                f32::from(footer_avatar.left() - avatar.left()),
            ),
            (
                "body right inset",
                f32::from(card.right() - body.right()) - side,
            ),
        ];
        for (name, gap) in checks {
            assert!(
                gap.abs() < INSET_TOLERANCE,
                "{name} off by {gap}: card {card:?} avatar {avatar:?} body {body:?} footer {footer_avatar:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn a_code_line_is_one_frame_inside_the_post_body(cx: &mut TestAppContext) {
        let mut visual = open_channel(cx, CODE_LINE_TAG);
        let code = visual.debug_bounds(CODE_LINE_TAG).expect("code line");
        let body = visual.debug_bounds(POST_BODY_TAG).expect("post body");
        assert!(
            f32::from(code.size.height) > 40.,
            "the long code line wraps inside one frame: {code:?}"
        );
        assert!(
            (f32::from(code.left() - body.left())).abs() < INSET_TOLERANCE
                && code.right() <= body.right() + px(INSET_TOLERANCE),
            "code {code:?} sits inside the body {body:?}"
        );
        assert!(visual.debug_bounds(CODE_BLOCK_TAG).is_none());
    }

    #[gpui_kit::test]
    fn the_new_post_row_shows_a_scroll_edge_only_while_scrolled(cx: &mut TestAppContext) {
        let mut visual = open_channel(cx, POST_CARD_TAG);
        assert!(visual.debug_bounds(FEED_EDGE_TAG).is_none());
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        visual.simulate_event(ScrollWheelEvent {
            position: timeline.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-400.))),
            ..Default::default()
        });
        collect(&mut visual, Some(FEED_EDGE_TAG));
        let edge = visual.debug_bounds(FEED_EDGE_TAG).expect("feed edge");
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            (f32::from(edge.top() - timeline.top())).abs() < INSET_TOLERANCE
                && (f32::from(edge.left() - timeline.left())).abs() < INSET_TOLERANCE
                && (f32::from(timeline.right() - edge.right())).abs() < INSET_TOLERANCE,
            "edge {edge:?} runs across the top of the timeline {timeline:?}"
        );
    }

    #[gpui_kit::test]
    fn the_channel_details_pane_lists_pinned_posts_inside_the_main_island(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel(PINNED_CHANNEL.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(CHANNEL_DETAILS_BUTTON));
        let button = visual
            .debug_bounds(CHANNEL_DETAILS_BUTTON)
            .expect("channel details button");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(CHANNEL_DETAILS_TAG));
        let pane = visual
            .debug_bounds(CHANNEL_DETAILS_TAG)
            .expect("details pane");
        let main = visual.debug_bounds(MAIN).expect("main island");
        let divider = visual.debug_bounds(HEADER_DIVIDER).expect("header divider");
        assert!(
            (f32::from(main.right() - pane.right())).abs() < INSET_TOLERANCE,
            "pane {pane:?} must end at the main island edge {main:?}"
        );
        assert!(
            (f32::from(pane.top() - divider.bottom())).abs() < INSET_TOLERANCE,
            "pane {pane:?} must start under the header divider {divider:?}"
        );
    }

    #[gpui_kit::test]
    fn the_channel_details_sections_follow_teams_order_with_equal_insets(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Channel(PINNED_CHANNEL.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(CHANNEL_DETAILS_BUTTON));
        let button = visual
            .debug_bounds(CHANNEL_DETAILS_BUTTON)
            .expect("channel details button");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(CHANNEL_DETAILS_SHARED_TAG));
        let pane = visual
            .debug_bounds(CHANNEL_DETAILS_TAG)
            .expect("details pane");
        let pinned = visual
            .debug_bounds(CHANNEL_DETAILS_PINNED_TAG)
            .expect("pinned section");
        let shared = visual
            .debug_bounds(CHANNEL_DETAILS_SHARED_TAG)
            .expect("shared section");
        assert!(
            pinned.bottom() <= shared.top(),
            "pinned {pinned:?} must come before shared {shared:?}"
        );
        for (name, section) in [("pinned", pinned), ("shared", shared)] {
            let left = f32::from(section.left() - pane.left());
            let right = f32::from(pane.right() - section.right());
            assert!(
                (left - right).abs() < INSET_TOLERANCE && left > 0.,
                "{name} section insets left {left} right {right} must match"
            );
        }
    }

    #[gpui_kit::test]
    fn the_chat_details_list_people_first_with_equal_insets(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Chat(PINNED_CHAT.to_owned()), cx)
            })
        });
        collect(&mut visual, Some(CHANNEL_DETAILS_BUTTON));
        let button = visual
            .debug_bounds(CHANNEL_DETAILS_BUTTON)
            .expect("chat details button");
        visual.simulate_click(button.center(), Default::default());
        collect(&mut visual, Some(CHANNEL_DETAILS_PEOPLE_TAG));
        let pane = visual
            .debug_bounds(CHANNEL_DETAILS_TAG)
            .expect("details pane");
        let people = visual
            .debug_bounds(CHANNEL_DETAILS_PEOPLE_TAG)
            .expect("people section");
        let pinned = visual
            .debug_bounds(CHANNEL_DETAILS_PINNED_TAG)
            .expect("pinned section");
        assert!(
            people.bottom() <= pinned.top(),
            "people {people:?} must come before pinned {pinned:?}"
        );
        for (name, section) in [("people", people), ("pinned", pinned)] {
            let left = f32::from(section.left() - pane.left());
            let right = f32::from(pane.right() - section.right());
            assert!(
                (left - right).abs() < INSET_TOLERANCE && left > 0.,
                "{name} section insets left {left} right {right} must match"
            );
        }
    }

    fn composer_button_insets(visual: &mut VisualTestContext) -> [f32; 6] {
        collect(visual, Some(COMPOSER_SEND_TAG));
        let mut bounds_of = |path: &'static str| {
            visual
                .debug_bounds(path)
                .unwrap_or_else(|| panic!("{path} rendered"))
        };
        let composer = bounds_of(COMPOSER_BOX_TAG);
        let input = bounds_of(COMPOSER_INPUT_TAG);
        let actions = bounds_of(COMPOSER_ACTIONS_TAG);
        let send = bounds_of(COMPOSER_SEND_TAG);
        [
            f32::from(input.left() - composer.left()),
            f32::from(actions.top() - composer.top()),
            f32::from(composer.bottom() - actions.bottom()),
            f32::from(composer.right() - send.right()),
            f32::from(send.top() - composer.top()),
            f32::from(composer.bottom() - send.bottom()),
        ]
    }

    #[gpui_kit::test]
    fn composer_buttons_keep_equal_insets(cx: &mut TestAppContext) {
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        let single_line = composer_button_insets(&mut visual);
        let left = single_line[0];
        assert!(
            single_line
                .iter()
                .all(|inset| (inset - left).abs() < TOLERANCE),
            "single line: insets of the input left, the actions top and bottom, send right, top and bottom {single_line:?}"
        );
        let input = visual.debug_bounds(COMPOSER_INPUT_TAG).expect("input");
        let send = visual.debug_bounds(COMPOSER_SEND_TAG).expect("send button");
        visual.simulate_click(point(input.center().x, send.center().y), Default::default());
        visual.simulate_keystrokes("o n e shift-enter t w o shift-enter t h r e e");
        let three_lines = composer_button_insets(&mut visual);
        assert!(
            three_lines[1] > single_line[1] + 30.,
            "three lines did not grow the composer: {three_lines:?}"
        );
        for inset in [
            three_lines[0],
            three_lines[2],
            three_lines[3],
            three_lines[5],
        ] {
            assert!(
                (inset - left).abs() < TOLERANCE,
                "three lines: insets of the input left, the actions top and bottom, send right, top and bottom {three_lines:?}, expected {left}"
            );
        }
    }

    #[gpui_kit::test]
    fn the_format_bar_divider_runs_edge_to_edge_inside_the_composer(cx: &mut TestAppContext) {
        const FORMAT_TAGS: [&str; 6] = [
            COMPOSER_BOX_TAG,
            COMPOSER_FORMAT_BAR_TAG,
            COMPOSER_FORMAT_DIVIDER_TAG,
            COMPOSER_ACTIONS_TAG,
            COMPOSER_FORMAT_TAG,
            COMPOSER_SEND_TAG,
        ];
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            collect(&mut visual, Some(COMPOSER_FORMAT_TAG));
            let toggle = visual
                .debug_bounds(COMPOSER_FORMAT_TAG)
                .expect("format button");
            visual.simulate_click(toggle.center(), Default::default());
            collect(&mut visual, Some(COMPOSER_FORMAT_DIVIDER_TAG));
            let tags: Vec<Tag> = FORMAT_TAGS
                .iter()
                .filter_map(|path| visual.debug_bounds(path).map(|bounds| (*path, bounds)))
                .collect();
            let found: Vec<String> = violations(&tags, window, &FORMAT_TAGS)
                .into_iter()
                .map(|(key, message)| format!("format@{width}x{height}:{key}: {message}"))
                .collect();
            let bar = visual.debug_bounds(COMPOSER_FORMAT_BAR_TAG).expect("bar");
            let actions = visual.debug_bounds(COMPOSER_ACTIONS_TAG).expect("actions");
            let toggle = visual
                .debug_bounds(COMPOSER_FORMAT_TAG)
                .expect("format button");
            visual.simulate_click(toggle.center(), Default::default());
            collect(&mut visual, None);
            assert!(found.is_empty(), "{}", found.join("\n"));
            assert!(
                bar.bottom() <= actions.top(),
                "bar {bar:?} over the buttons {actions:?}"
            );
            assert!(visual.debug_bounds(COMPOSER_FORMAT_BAR_TAG).is_none());
        }
    }

    #[gpui_kit::test]
    fn agent_proposals_in_activity_stay_inside_the_sidebar(cx: &mut TestAppContext) {
        let (handle, _) = mount_with(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.dispatch_action(OpenActivity);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            let tags = collect(&mut visual, Some(ACTIVITY_PROPOSALS_TAG));
            let mut expected = GUARDED.to_vec();
            expected.push(ACTIVITY_PROPOSALS_TAG);
            let found: Vec<String> = violations(&tags, window, &expected)
                .into_iter()
                .map(|(key, message)| format!("{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
    }

    #[gpui_kit::test]
    fn delivery_options_label_and_banner_line_up_with_the_composer(cx: &mut TestAppContext) {
        const DELIVERY_TAGS: [&str; 5] = [
            COMPOSER_BOX_TAG,
            COMPOSER_ACTIONS_TAG,
            COMPOSER_PLUS_TAG,
            COMPOSER_IMPORTANCE_LABEL_TAG,
            COMPOSER_URGENT_BANNER_TAG,
        ];
        const URGENT_OPTION: &str = "urgent-delivery-option";
        const TEXT_INSET: f32 = 6.;
        let (handle, _) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            collect(&mut visual, Some(COMPOSER_PLUS_TAG));
            let button = visual.debug_bounds(COMPOSER_PLUS_TAG).expect("plus button");
            visual.simulate_click(button.center(), Default::default());
            let delivery_tag = PlusAction::DeliveryOptions.tag();
            collect(&mut visual, Some(delivery_tag));
            let delivery = visual.debug_bounds(delivery_tag).expect("delivery item");
            visual.simulate_click(delivery.center(), Default::default());
            collect(&mut visual, Some(URGENT_OPTION));
            let menu = visual.debug_bounds(DELIVERY_MENU_TAG).expect("menu");
            assert!(
                contains(window, menu),
                "menu {} leaves the window",
                describe(menu)
            );
            let urgent = visual.debug_bounds(URGENT_OPTION).expect("urgent option");
            visual.simulate_click(urgent.center(), Default::default());
            collect(&mut visual, Some(COMPOSER_URGENT_BANNER_TAG));
            assert!(visual.debug_bounds(DELIVERY_MENU_TAG).is_none());
            let tags: Vec<Tag> = DELIVERY_TAGS
                .iter()
                .filter_map(|path| visual.debug_bounds(path).map(|bounds| (*path, bounds)))
                .collect();
            let found: Vec<String> = violations(&tags, window, &DELIVERY_TAGS)
                .into_iter()
                .map(|(key, message)| format!("delivery@{width}x{height}:{key}: {message}"))
                .collect();
            assert!(found.is_empty(), "{}", found.join("\n"));
            let composer = visual.debug_bounds(COMPOSER_BOX_TAG).expect("composer");
            let banner = visual
                .debug_bounds(COMPOSER_URGENT_BANNER_TAG)
                .expect("banner");
            let label = visual
                .debug_bounds(COMPOSER_IMPORTANCE_LABEL_TAG)
                .expect("label");
            let input = visual.debug_bounds(COMPOSER_INPUT_TAG).expect("input");
            assert!(
                (f32::from(banner.left() - composer.left())).abs() <= TOLERANCE
                    && (f32::from(banner.right() - composer.right())).abs() <= TOLERANCE,
                "banner {} not on the composer edges {}",
                describe(banner),
                describe(composer)
            );
            assert!(
                banner.bottom() <= composer.top(),
                "banner {} over the composer {}",
                describe(banner),
                describe(composer)
            );
            assert!(
                (inset(composer, label, Edge::Left)
                    - inset(composer, input, Edge::Left)
                    - TEXT_INSET)
                    .abs()
                    <= TOLERANCE,
                "label {} not on the text edge of {}",
                describe(label),
                describe(input)
            );
            let close = visual
                .debug_bounds(COMPOSER_URGENT_BANNER_TAG)
                .map(|banner| point(banner.right() - px(18.), banner.center().y))
                .expect("banner");
            visual.simulate_click(close, Default::default());
            collect(&mut visual, None);
            assert!(visual.debug_bounds(COMPOSER_URGENT_BANNER_TAG).is_none());
            assert!(visual.debug_bounds(COMPOSER_IMPORTANCE_LABEL_TAG).is_none());
        }
    }

    #[gpui_kit::test]
    fn the_mention_mark_stands_next_to_a_bubble_as_wide_as_before(cx: &mut TestAppContext) {
        const MENTION_CHAT: &str = "demo-chat-allhands";
        let name = r#"<at id="0">Dana</at>"#;
        let words = "please read this ".repeat(40);
        let cell = "<td>averyveryverylongword</td>";
        let bodies = [
            format!("<p>{name}</p>"),
            format!("<p>{name} {words}</p>"),
            format!("<p>{name}</p><table><tr>{}</tr></table>", cell.repeat(5)),
        ];
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let show = |visual: &mut VisualTestContext, body: &str, mentions_me: bool| {
            visual.update(|_, cx| {
                state.update(cx, |state, cx| {
                    let page = state.store.messages(MENTION_CHAT, None, 1);
                    let mut messages = page.expect("messages");
                    let user = if mentions_me {
                        demo::DEMO_USER_ID
                    } else {
                        "ada"
                    };
                    messages[0].body_html = body.to_owned();
                    messages[0].mentions_json =
                        serde_json::json!([{ "id": 0, "name": "Dana", "user_id": user }])
                            .to_string();
                    state.store.upsert_messages(&messages).expect("stored");
                    let conversation_id = MENTION_CHAT.to_owned();
                    let changed = teams_core::CoreEvent::MessagesChanged { conversation_id };
                    state.apply(crate::backend::BackendEvent::Core(changed), cx);
                    state.select(Selection::Chat(MENTION_CHAT.to_owned()), cx)
                })
            });
            collect(visual, mentions_me.then_some(MENTION_MARK_TAG));
            let bubble = BUBBLE_TAGS
                .iter()
                .find_map(|tag| visual.debug_bounds(tag))
                .expect("bubble");
            (bubble, visual.debug_bounds(MENTION_MARK_TAG))
        };
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            for body in &bodies {
                let (plain, no_mark) = show(&mut visual, body, false);
                assert_eq!(no_mark, None);
                let (bubble, mark) = show(&mut visual, body, true);
                let mark = mark.expect("mark");
                let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
                let at = format!("{width}x{height}: {mark:?} beside {bubble:?}, was {plain:?}");
                assert!(inside_horizontally(timeline, mark), "{at}");
                assert_eq!(f32::from(mark.left() - bubble.right()), 6., "{at}");
                assert!(
                    mark.top() >= bubble.top() && mark.bottom() <= bubble.bottom(),
                    "{at}"
                );
                // In a narrow window the bubble has to share its place with the mark.
                let shares_its_place = width <= 640. && mark.right() == plain.right();
                assert!(
                    bubble.size.width >= plain.size.width || shares_its_place,
                    "{at}"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn a_reply_that_mentions_me_has_the_mark_in_its_post(cx: &mut TestAppContext) {
        let mut visual = open_channel(cx, MENTION_MARK_TAG);
        let card = visual.debug_bounds(POST_CARD_TAG).expect("post");
        let mark = visual.debug_bounds(MENTION_MARK_TAG).expect("mark");
        assert!(inside_horizontally(card, mark), "{mark:?} in {card:?}");
    }

    #[gpui_kit::test]
    fn importance_label_sits_inside_its_bubble_on_the_text_edge(cx: &mut TestAppContext) {
        let (handle, state) = mount_with(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            for chat in IMPORTANCE_CHATS {
                visual.update(|_, cx| {
                    state.update(cx, |state, cx| {
                        state.select(Selection::Chat(chat.to_owned()), cx)
                    })
                });
                collect(&mut visual, Some(TIMELINE_TAG));
                let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
                visual.simulate_event(ScrollWheelEvent {
                    position: timeline.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
                    ..Default::default()
                });
                collect(&mut visual, Some(IMPORTANCE_LABEL_TAG));
                let label = visual.debug_bounds(IMPORTANCE_LABEL_TAG).expect("label");
                let bubble = BUBBLE_TAGS
                    .iter()
                    .filter_map(|tag| visual.debug_bounds(tag))
                    .find(|bubble| contains(*bubble, label))
                    .unwrap_or_else(|| {
                        panic!("{chat}@{width}x{height}: label {label:?} outside every bubble")
                    });
                let left = inset(bubble, label, Edge::Left);
                let top = inset(bubble, label, Edge::Top);
                assert!(
                    (left - IMPORTANCE_LABEL_INSET_X).abs() <= TOLERANCE
                        && (top - bubble_padding_y(false)).abs() <= TOLERANCE,
                    "{chat}@{width}x{height}: label inset left {left} top {top} in {}",
                    describe(bubble)
                );
            }
        }
    }

    #[gpui_kit::test]
    fn agent_proposals_stay_inside_the_main_island(cx: &mut TestAppContext) {
        let (handle, state) = mount_with(cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in SIZES {
            visual.simulate_resize(size(px(width), px(height)));
            let window = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(width), px(height)),
            };
            for (chat, expected_tags) in [
                (PROPOSAL_CHAT, &AGENT_TAGS[..3]),
                (REACTION_CHAT, &AGENT_TAGS[3..]),
            ] {
                visual.update(|_, cx| {
                    state.update(cx, |state, cx| {
                        state.select(Selection::Chat(chat.to_owned()), cx)
                    })
                });
                let tags = collect(&mut visual, Some(expected_tags[0]));
                let mut expected = GUARDED.to_vec();
                expected.extend(expected_tags);
                let found: Vec<String> = violations(&tags, window, &expected)
                    .into_iter()
                    .map(|(key, message)| format!("{chat}@{width}x{height}:{key}: {message}"))
                    .collect();
                assert!(found.is_empty(), "{}", found.join("\n"));
            }
        }
    }

    const SHARE_SOUND_ROW: &str = "popup-menu/item-0/label";
    const SHARE_STANDOUT_ROW: &str = "call-menu/presenter-standout";

    /// Opens the Share menu of a call that uses the portal picker and
    /// returns the call window.
    fn open_share_menu(
        cx: &mut TestAppContext,
        camera_on: bool,
    ) -> (VisualTestContext, Entity<AppState>) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                let mut call = gallery_call();
                call.model
                    .apply(CallUpdate::SharePicker(calling::SharePicker::Portal));
                call.model.camera_on = camera_on;
                state.call = Some(call);
                state.call_share_sound = false;
                state.call_presenter_mode = Default::default();
                cx.notify();
            })
        });
        let mut call_window = call_window_context(&mut visual);
        call_window.update(|_, cx| app.update(cx, |state, cx| state.set_call_share_menu(true, cx)));
        collect(&mut call_window, Some(SHARE_SOUND_ROW));
        (call_window, app)
    }

    fn standout_chosen(window: &mut VisualTestContext, app: &Entity<AppState>) -> bool {
        window.update(|_, cx| app.read(cx).call_presenter_mode == calling::PresenterMode::Standout)
    }

    const SHARE_ENTIRE_SCREEN_ROW: &str = "popup-menu/item-8/label";

    /// How the user answers whether to present in place of somebody else.
    #[derive(Clone, Copy, PartialEq)]
    enum Reply {
        Click(&'static str),
        Enter,
        /// Clicks "present" after somebody else took over, and again on the new question.
        ClickAfterAChange,
    }

    /// Picks "entire screen" while `presenter` shares, answers the question with `answer`, and
    /// returns whether a share started.
    fn share_over(cx: &mut TestAppContext, presenter: Option<&str>, answer: Option<Reply>) -> bool {
        let (mut call_window, app) = open_share_menu(cx, false);
        let (handle, mut control) = call_channel();
        call_window.update(|_, cx| {
            app.update(cx, |state, _| {
                let call = state.call.as_mut().unwrap();
                call.commands = handle.commands.clone();
                call.model
                    .apply(CallUpdate::ScreenShare(presenter.map(str::to_owned)));
            })
        });
        let mut started = || {
            std::iter::from_fn(|| control.try_recv_command())
                .any(|command| matches!(command, calling::CallCommand::StartPortalShare(_)))
        };
        let screen = row(&mut call_window, SHARE_ENTIRE_SCREEN_ROW);
        call_window.simulate_click(screen.center(), Default::default());
        collect(&mut call_window, answer.map(|_| PRESENT_INSTEAD_TAG));
        let asked = call_window.debug_bounds(PRESENT_INSTEAD_TAG).is_some();
        assert_eq!(asked, answer.is_some());
        if let Some(answer) = answer {
            assert!(!started(), "the share started before the answer");
            let click = |window: &mut VisualTestContext, tag| {
                let button = row(window, tag);
                window.simulate_click(button.center(), Default::default());
            };
            match answer {
                Reply::Click(tag) => click(&mut call_window, tag),
                Reply::Enter => call_window.simulate_keystrokes("enter"),
                Reply::ClickAfterAChange => {
                    call_window.update(|_, cx| {
                        app.update(cx, |state, _| {
                            let call = state.call.as_mut().unwrap();
                            call.model
                                .apply(CallUpdate::ScreenShare(Some("8:orgid:unknown-2".into())));
                        })
                    });
                    click(&mut call_window, PRESENT_INSTEAD_TAG);
                    collect(&mut call_window, Some(PRESENT_INSTEAD_TAG));
                    assert!(!started(), "nobody asked about the new presenter");
                    click(&mut call_window, PRESENT_INSTEAD_TAG);
                }
            }
            collect(&mut call_window, None);
            assert!(call_window.debug_bounds(PRESENT_INSTEAD_TAG).is_none());
        }
        started()
    }

    #[gpui_kit::test]
    fn sharing_starts_at_once_while_nobody_presents(cx: &mut TestAppContext) {
        assert!(share_over(cx, None, None));
    }

    #[gpui_kit::test]
    fn sharing_over_a_presenter_starts_after_a_yes(cx: &mut TestAppContext) {
        assert!(share_over(
            cx,
            Some("8:orgid:guard-1"),
            Some(Reply::Click(PRESENT_INSTEAD_TAG))
        ));
    }

    #[gpui_kit::test]
    fn enter_says_yes_to_sharing_over_a_presenter(cx: &mut TestAppContext) {
        assert!(share_over(cx, Some("8:orgid:guard-1"), Some(Reply::Enter)));
    }

    #[gpui_kit::test]
    fn a_new_presenter_is_asked_about_again(cx: &mut TestAppContext) {
        assert!(share_over(
            cx,
            // Not in the roster, so both presenters are called "Someone".
            Some("8:orgid:unknown-1"),
            Some(Reply::ClickAfterAChange)
        ));
    }

    #[gpui_kit::test]
    fn sharing_over_a_presenter_can_be_cancelled(cx: &mut TestAppContext) {
        assert!(!share_over(
            cx,
            Some("8:orgid:guard-1"),
            Some(Reply::Click(PRESENT_CANCEL_TAG))
        ));
    }

    fn row(window: &mut VisualTestContext, path: &'static str) -> Bounds<Pixels> {
        window
            .debug_bounds(path)
            .unwrap_or_else(|| panic!("{path} missing: the share menu closed"))
    }

    /// Opens the share panel of a call whose sources the app lists itself.
    fn open_share_panel(
        cx: &mut TestAppContext,
    ) -> (VisualTestContext, Entity<AppState>, calling::CallControl) {
        let (mut call_window, app) = open_share_menu(cx, true);
        let (handle, control) = call_channel();
        let source = |id, kind, title: &str| calling::ShareSource {
            id,
            kind,
            title: title.into(),
            camera: None,
        };
        call_window.simulate_resize(size(px(1280.), px(800.)));
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                let call = state.call.as_mut().unwrap();
                call.commands = handle.commands.clone();
                call.model
                    .apply(CallUpdate::SharePicker(calling::SharePicker::List));
                call.model.apply(CallUpdate::ShareSources(vec![
                    source(1, calling::ShareKind::Screen, ""),
                    source(2, calling::ShareKind::Window, "Release notes - Docs"),
                    source(3, calling::ShareKind::Window, "Standup board"),
                ]));
                cx.notify();
            })
        });
        collect(&mut call_window, Some(SHARE_CONFIRM_TAG));
        (call_window, app, control)
    }

    fn started_share(control: &mut calling::CallControl) -> Option<u64> {
        std::iter::from_fn(|| control.try_recv_command()).find_map(|command| match command {
            calling::CallCommand::StartShare(source) => Some(source.id),
            _ => None,
        })
    }

    const SHARE_WINDOW_CARD: &str = "call-share-panel/window-2";

    /// As in Teams: a click picks, Share starts. The panel closes then.
    #[gpui_kit::test]
    fn the_share_panel_shares_the_picked_window(cx: &mut TestAppContext) {
        let (mut call_window, app, mut control) = open_share_panel(cx);
        let card = row(&mut call_window, SHARE_WINDOW_CARD);
        call_window.simulate_click(card.center(), Default::default());
        collect(&mut call_window, Some(SHARE_CONFIRM_TAG));
        assert_eq!(started_share(&mut control), None);
        let share = row(&mut call_window, SHARE_CONFIRM_TAG);
        call_window.simulate_click(share.center(), Default::default());
        assert_eq!(started_share(&mut control), Some(2));
        let open = call_window.update(|_, cx| app.read(cx).call.as_ref().unwrap().share_menu_open);
        assert!(!open);
    }

    #[gpui_kit::test]
    fn the_share_panel_works_with_the_keyboard(cx: &mut TestAppContext) {
        let (mut call_window, app, mut control) = open_share_panel(cx);
        call_window.simulate_keystrokes("down right enter");
        assert_eq!(started_share(&mut control), Some(3));
        call_window.update(|_, cx| app.update(cx, |state, cx| state.set_call_share_menu(true, cx)));
        collect(&mut call_window, Some(SHARE_CONFIRM_TAG));
        call_window.simulate_keystrokes("escape");
        let open = call_window.update(|_, cx| app.read(cx).call.as_ref().unwrap().share_menu_open);
        assert!(!open);
        assert_eq!(started_share(&mut control), None);
    }

    /// The own video goes off first, then the page sends the camera as the shared content.
    #[gpui_kit::test]
    fn a_document_in_front_of_the_camera_is_shared(cx: &mut TestAppContext) {
        let (mut call_window, app, mut control) = open_share_panel(cx);
        call_window.update(|_, cx| {
            app.update(cx, |state, _| {
                state.call.as_mut().unwrap().model.camera_on = true;
            })
        });
        let entry = row(&mut call_window, "call-share-panel/content-camera");
        call_window.simulate_click(entry.center(), Default::default());
        collect(&mut call_window, Some(SHARE_CAMERA_CONFIRM_TAG));
        let off = std::iter::from_fn(|| control.try_recv_command())
            .any(|command| command == calling::CallCommand::SetCamera(false));
        assert!(off);
        for (width, height) in [(640., 480.), (900., 600.), (1280., 800.)] {
            call_window.simulate_resize(size(px(width), px(height)));
            collect(&mut call_window, Some(SHARE_CAMERA_CONFIRM_TAG));
            let page = row(&mut call_window, SHARE_CAMERA_TAG);
            assert!(page.left() >= px(0.) && page.right() <= px(width));
            assert!(
                page.top() >= px(0.) && page.bottom() <= px(height),
                "{page:?}"
            );
            let share = row(&mut call_window, SHARE_CAMERA_CONFIRM_TAG);
            assert!(share.bottom() <= page.bottom(), "{width}: {share:?}");
            let picture = row(&mut call_window, SHARE_CAMERA_PICTURE_TAG);
            assert!(picture.size.height >= px(100.), "{width}: {picture:?}");
        }
        for tag in ["calls.share.camera_document", "call-share-camera/rotate"] {
            let control = row(&mut call_window, tag);
            call_window.simulate_click(control.center(), Default::default());
            collect(&mut call_window, Some(SHARE_CAMERA_CONFIRM_TAG));
        }
        let share = row(&mut call_window, SHARE_CAMERA_CONFIRM_TAG);
        call_window.simulate_click(share.center(), Default::default());
        let content =
            std::iter::from_fn(|| control.try_recv_command()).find_map(|command| match command {
                calling::CallCommand::StartShare(source) => source.camera,
                _ => None,
            });
        let content = content.expect("the camera is shared");
        assert_eq!(content.look, calling::ContentLook::Document);
        assert_eq!(content.quarter_turns, 1);
        let open =
            call_window.update(|_, cx| app.read(cx).call.as_ref().unwrap().share_camera_open);
        assert!(!open);
    }

    /// The keys on a mode choose a mode. They neither share nor pick another window.
    #[gpui_kit::test]
    fn the_presenter_modes_in_the_share_panel_need_the_camera_and_keep_the_keys(
        cx: &mut TestAppContext,
    ) {
        use calling::PresenterMode::{ContentOnly, Reporter, SideBySide};
        let (mut call_window, app, mut control) = open_share_panel(cx);
        let camera = |window: &mut VisualTestContext, on: bool| {
            window.update(|_, cx| {
                app.update(cx, |state, cx| {
                    state.call.as_mut().unwrap().model.camera_on = on;
                    cx.notify();
                })
            });
            collect(window, Some(SHARE_CONFIRM_TAG));
        };
        let click = |window: &mut VisualTestContext, tag: &'static str| {
            let tile = row(window, tag);
            window.simulate_click(tile.center(), Default::default());
            collect(window, Some(SHARE_CONFIRM_TAG));
        };
        let chosen = |window: &mut VisualTestContext| {
            window.update(|_, cx| app.read(cx).call_presenter_mode)
        };
        camera(&mut call_window, false);
        click(&mut call_window, "call-presenter-mode/reporter");
        assert_eq!(chosen(&mut call_window), ContentOnly, "no camera");

        camera(&mut call_window, true);
        click(&mut call_window, "call-presenter-mode/reporter");
        assert_eq!(chosen(&mut call_window), Reporter);
        call_window.simulate_keystrokes("left");
        assert_eq!(chosen(&mut call_window), SideBySide);
        call_window.simulate_keystrokes("right right enter");
        assert_eq!(chosen(&mut call_window), Reporter);
        let sent: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
        assert!(sent.contains(&calling::CallCommand::SetPresenterMode(Reporter)));
        assert!(
            !(sent.iter()).any(|sent| matches!(sent, calling::CallCommand::StartShare(_))),
            "Enter on a mode shared"
        );
        call_window.update(|_, cx| {
            assert_eq!(
                crate::call::load_presenter_mode(&app.read(cx).store),
                Reporter
            )
        });

        camera(&mut call_window, false);
        call_window.simulate_keystrokes("escape");
        let open = call_window.update(|_, cx| app.read(cx).call.as_ref().unwrap().share_menu_open);
        assert!(!open, "the panel lost the keys with the camera");
    }

    /// A window that was closed after it was picked must not turn into the screen.
    #[gpui_kit::test]
    fn the_share_panel_shares_nothing_when_the_picked_window_is_gone(cx: &mut TestAppContext) {
        let (mut call_window, app, mut control) = open_share_panel(cx);
        call_window.simulate_keystrokes("down");
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                let call = state.call.as_mut().unwrap();
                let mut sources = call.model.share_sources.clone();
                sources.retain(|source| source.id != 2);
                call.model.apply(CallUpdate::ShareSources(sources));
                cx.notify();
            })
        });
        collect(&mut call_window, Some(SHARE_CONFIRM_TAG));
        call_window.simulate_keystrokes("enter");
        let share = row(&mut call_window, SHARE_CONFIRM_TAG);
        call_window.simulate_click(share.center(), Default::default());
        assert_eq!(started_share(&mut control), None);
    }

    #[gpui_kit::test]
    fn the_share_panel_stays_inside_a_narrow_call_window(cx: &mut TestAppContext) {
        let (mut call_window, _app, _control) = open_share_panel(cx);
        for width in [560., 760., 1280.] {
            call_window.simulate_resize(size(px(width), px(800.)));
            collect(&mut call_window, Some(SHARE_CONFIRM_TAG));
            let panel = row(&mut call_window, SHARE_PANEL_TAG);
            assert!(
                panel.left() >= px(0.) && panel.right() <= px(width),
                "{width}: {panel:?}"
            );
            for tag in [
                SHARE_CONFIRM_TAG,
                SHARE_PREVIEW_TAG,
                SHARE_WINDOW_CARD,
                SHARE_LIST_VIEW_TAG,
                "call-presenter-mode/content_only",
                "call-presenter-mode/reporter",
            ] {
                let part = row(&mut call_window, tag);
                assert!(
                    part.left() >= panel.left() && part.right() <= panel.right(),
                    "{width} {tag}: {part:?} in {panel:?}"
                );
            }
            let card = row(&mut call_window, SHARE_WINDOW_CARD);
            let preview = row(&mut call_window, SHARE_PREVIEW_TAG);
            assert!(
                card.right() < preview.left(),
                "{width}: {card:?} {preview:?}"
            );
        }
    }

    /// The title of a shared window can be as long as a web page wants.
    fn warn_and_share_a_long_title(app: &Entity<AppState>, cx: &mut App) {
        app.update(cx, |state, cx| {
            let model = &mut state.call.as_mut().expect("a call").model;
            model.apply(CallUpdate::LocalShare(Some(calling::ShareSource {
                id: 1,
                kind: calling::ShareKind::Window,
                title: "Quarterly numbers and what they mean ".repeat(12),
                camera: None,
            })));
            model.health.apply(calling::CallHealth {
                level: calling::NetworkLevel::Bad,
                cpu_limited: false,
                sample: Default::default(),
                transport: Default::default(),
                path: calling::MediaPath::Mixer,
            });
            cx.notify();
        });
    }

    fn banner_buttons_stay_inside(call_window: &mut VisualTestContext, case: &str) {
        use crate::views::call_health::{HEALTH_ACTION_TAG, HEALTH_BANNER_TAG, HEALTH_CLOSE_TAG};
        use crate::views::call_view::{SHARING_BANNER_TAG, SHARING_STOP_TAG};
        for (banner, button) in [
            (SHARING_BANNER_TAG, SHARING_STOP_TAG),
            (
                SHARING_BANNER_TAG,
                crate::views::presenter_mode::SHARING_MODE_TAG,
            ),
            (HEALTH_BANNER_TAG, HEALTH_ACTION_TAG),
            (HEALTH_BANNER_TAG, HEALTH_CLOSE_TAG),
        ] {
            let banner = row(call_window, banner);
            let bounds = row(call_window, button);
            assert!(
                banner.contains(&bounds.origin) && banner.contains(&bounds.bottom_right()),
                "{case} {button}: {bounds:?} in {banner:?}"
            );
        }
    }

    #[gpui_kit::test]
    fn the_presenter_mode_changes_from_the_banner_while_sharing(cx: &mut TestAppContext) {
        use crate::views::presenter_mode::SHARING_MODE_TAG;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, _| {
                let mut call = gallery_call();
                call.model.camera_on = true;
                state.call = Some(call);
            });
            warn_and_share_a_long_title(&app, cx);
        });
        let mut call_window = call_window_context(&mut visual);
        call_window.simulate_resize(size(px(1180.), px(800.)));
        let button = row(&mut call_window, SHARING_MODE_TAG);
        call_window.simulate_click(button.center(), Default::default());
        collect(&mut call_window, None);
        let reporter = row(&mut call_window, "call-menu/presenter-reporter");
        call_window.simulate_click(reporter.center(), Default::default());
        collect(&mut call_window, None);
        call_window.update(|_, cx| {
            let state = app.read(cx);
            assert_eq!(state.call_presenter_mode, calling::PresenterMode::Reporter);
            let call = state.call.as_ref().unwrap();
            assert!(call.model.local_share_source.is_some(), "the share ended");
        });
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn the_buttons_of_the_call_banners_fit_the_narrowest_call_window(cx: &mut TestAppContext) {
        use crate::views::call_view::SHARING_STOP_TAG;
        use crate::views::call_window::CALL_WINDOW_MIN_SIZE;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            visual.update(|_, cx| {
                app.update(cx, |state, _| state.call = Some(gallery_call()));
                warn_and_share_a_long_title(&app, cx);
            });
            let mut call_window = call_window_context(&mut visual);
            call_window
                .simulate_resize(size(px(CALL_WINDOW_MIN_SIZE.0), px(CALL_WINDOW_MIN_SIZE.1)));
            collect(&mut call_window, Some(SHARING_STOP_TAG));
            banner_buttons_stay_inside(&mut call_window, locale);
            end_guard_call(&mut visual, &app);
        }
    }

    fn control_bounds(window: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
        window.update(|window, cx| {
            window.render_frame(cx);
            window.find(id).bounds()
        })
    }

    #[gpui_kit::test]
    fn leave_stays_clear_of_the_controls_in_the_narrowest_call_window(cx: &mut TestAppContext) {
        use crate::views::call_window::CALL_WINDOW_MIN_SIZE;
        // The narrowest window has room for these at 200 % and 150 %.
        const ZOOMED: [f32; 2] = [280., 374.];
        // In wide fonts "More" can lose its end at 560 px while somebody shares.
        const CLICKABLE: f32 = 24.;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut found = Vec::new();
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            // Somebody who shares adds "Pop out" to the controls.
            for sharer in [None, Some("8:orgid:guard-1".to_owned())] {
                let mut call = gallery_call();
                call.model.can_end_meeting = true;
                call.model.screen_sharer = sharer.clone();
                call.model
                    .apply(CallUpdate::Cameras(vec![calling::CameraDevice {
                        key: "0".into(),
                        name: "Guard Camera".into(),
                        dshow_alias: None,
                    }]));
                visual.update(|_, cx| app.update(cx, |state, _| state.call = Some(call)));
                let mut call_window = call_window_context(&mut visual);
                let narrow = [CALL_WINDOW_MIN_SIZE.0, 600., 640., 700., 760.];
                for width in ZOOMED.into_iter().chain(narrow) {
                    call_window.simulate_resize(size(px(width), px(CALL_WINDOW_MIN_SIZE.1)));
                    collect(&mut call_window, Some(CALL_LEAVE));
                    let at = format!("{locale} at {width} px, sharer {}", sharer.is_some());
                    found.extend(call_layout_overlaps(&mut call_window, &at));
                    let header = row(&mut call_window, CALL_HEADER);
                    let leave_menu = control_bounds(&mut call_window, "call-leave-menu");
                    if !contains(header, leave_menu) {
                        found.push(format!("{at}: Leave menu {}", describe(leave_menu)));
                    }
                    let controls = row(&mut call_window, CALL_CONTROLS);
                    let more = control_bounds(&mut call_window, "call-more");
                    let more_shown = f32::from(controls.right() - more.left());
                    if width >= CALL_WINDOW_MIN_SIZE.0 && more_shown < CLICKABLE {
                        found.push(format!("{at}: More {}", describe(more)));
                    }
                }
                end_guard_call(&mut visual, &app);
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// The chat can take four fifths of the call, which leaves the banners a narrow column.
    #[gpui_kit::test]
    fn call_banners_beside_a_wide_chat_keep_their_buttons_and_the_stage(cx: &mut TestAppContext) {
        use crate::views::call_view::SHARING_STOP_TAG;
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            let mut call_window =
                call_with_chat_panel(&mut visual, &app, 5000, (1180., 800.), false);
            visual.update(|_, cx| warn_and_share_a_long_title(&app, cx));
            collect(&mut call_window, Some(SHARING_STOP_TAG));
            banner_buttons_stay_inside(&mut call_window, locale);
            let stage = row(&mut call_window, CALL_STAGE);
            assert!(stage.size.height > px(400.), "{locale}: {stage:?}");
            end_guard_call(&mut visual, &app);
        }
    }

    #[gpui_kit::test]
    fn call_banners_with_enough_room_stay_on_one_line(cx: &mut TestAppContext) {
        use crate::views::call_health::HEALTH_BANNER_TAG;
        use crate::views::call_view::{SHARING_BANNER_TAG, SHARING_STOP_TAG};
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app.update(cx, |state, _| state.call = Some(gallery_call()));
            warn_and_share_a_long_title(&app, cx);
        });
        let mut call_window = call_window_context(&mut visual);
        call_window.simulate_resize(size(px(1180.), px(800.)));
        collect(&mut call_window, Some(SHARING_STOP_TAG));
        for banner in [SHARING_BANNER_TAG, HEALTH_BANNER_TAG] {
            let height = row(&mut call_window, banner).size.height;
            assert_eq!(height, px(40.), "{banner}");
        }
        end_guard_call(&mut visual, &app);
    }

    #[gpui_kit::test]
    fn the_call_window_says_that_you_are_spotlighted_and_when_it_ends(cx: &mut TestAppContext) {
        use crate::views::call_banner::{SPOTLIGHT_ENDED_TAG, SPOTLIGHT_STARTED_TAG};
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        // In full screen the line has to show although the toolbar is hidden.
        let idle = crate::call::fullscreen::CHROME_IDLE + Duration::from_secs(5);
        for fullscreen in [false, true] {
            let mut call_window = if fullscreen {
                fullscreen_call(&mut visual, &app, false, idle)
            } else {
                visual.update(|_, cx| app.update(cx, |state, _| state.call = Some(gallery_call())));
                call_window_context(&mut visual)
            };
            let start = Instant::now();
            let mut shown = |own_spotlight, seconds| {
                call_window.update(|_, cx| {
                    app.update(cx, |state, cx| {
                        state.call.as_mut().unwrap().model.own_spotlight = own_spotlight;
                        state.check_meeting_alerts(start + Duration::from_secs(seconds), cx);
                    })
                });
                collect(&mut call_window, None);
                [SPOTLIGHT_STARTED_TAG, SPOTLIGHT_ENDED_TAG]
                    .map(|tag| call_window.debug_bounds(tag).is_some())
            };
            assert_eq!(shown(None, 0), [false, false], "{fullscreen}");
            assert_eq!(shown(Some(1), 1), [true, false], "{fullscreen}");
            assert_eq!(shown(Some(1), 20), [false, false], "{fullscreen}");
            assert_eq!(shown(None, 21), [false, true], "{fullscreen}");
            assert_eq!(shown(None, 40), [false, false], "{fullscreen}");
            end_guard_call(&mut visual, &app);
        }
    }

    #[gpui_kit::test]
    fn the_call_window_says_that_your_role_changed(cx: &mut TestAppContext) {
        use crate::views::call_banner::ROLE_BANNER_TAG;
        use calling::MeetingRole::{Attendee, Presenter};
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        // In full screen the line has to show although the toolbar is hidden.
        let idle = crate::call::fullscreen::CHROME_IDLE + Duration::from_secs(5);
        for fullscreen in [false, true] {
            let mut call_window = if fullscreen {
                fullscreen_call(&mut visual, &app, false, idle)
            } else {
                visual.update(|_, cx| app.update(cx, |state, _| state.call = Some(gallery_call())));
                call_window_context(&mut visual)
            };
            let start = Instant::now();
            let mut shown = |role, lobby, seconds| {
                call_window.update(|_, cx| {
                    app.update(cx, |state, cx| {
                        let model = &mut state.call.as_mut().unwrap().model;
                        (model.own_role, model.lobby) = (Some(role), lobby);
                        state.check_meeting_alerts(start + Duration::from_secs(seconds), cx);
                    })
                });
                collect(&mut call_window, None);
                call_window.debug_bounds(ROLE_BANNER_TAG).is_some()
            };
            assert!(!shown(Attendee, true, 0), "{fullscreen}");
            assert!(!shown(Presenter, false, 1), "{fullscreen}");
            assert!(shown(Attendee, false, 2), "{fullscreen}");
            assert!(!shown(Attendee, false, 20), "{fullscreen}");
            end_guard_call(&mut visual, &app);
        }
    }

    /// The chat beside a call is the narrowest place for the card of a finished meeting.
    #[gpui_kit::test]
    fn view_recap_stays_inside_its_card_in_every_language(cx: &mut TestAppContext) {
        use crate::views::call_notice::{
            RECAP_CARD_TAG, RECAP_SHARE_TAG, RECAP_VIEW_LABEL_TAG, RECAP_VIEW_TAG,
        };
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        for locale in app_base::ui_locale::available_locales() {
            app_base::ui_locale::apply_locale(locale);
            let mut call_window =
                call_with_chat_panel(&mut visual, &app, 320, (1180., 3000.), false);
            collect(&mut call_window, Some(RECAP_VIEW_TAG));
            let card = row(&mut call_window, RECAP_CARD_TAG);
            let button = row(&mut call_window, RECAP_VIEW_TAG);
            assert!(
                button.left() > card.left() && button.right() < card.right(),
                "{locale}: {button:?} in {card:?}"
            );
            let label = row(&mut call_window, RECAP_VIEW_LABEL_TAG);
            assert!(
                label.left() >= button.left() && label.right() <= button.right(),
                "{locale}: {label:?} in {button:?}"
            );
            let share = row(&mut call_window, RECAP_SHARE_TAG);
            assert!(!share.intersects(&button), "{locale}");
            end_guard_call(&mut visual, &app);
        }
    }

    /// A switch in the call's Share menu toggles in place: the menu stays
    /// open, and a second click flips the switch back from the live state.
    #[gpui_kit::test]
    fn share_menu_switches_keep_the_menu_open(cx: &mut TestAppContext) {
        let (mut call_window, app) = open_share_menu(cx, true);
        let sound =
            |window: &mut VisualTestContext| window.update(|_, cx| app.read(cx).call_share_sound);
        for expected in [true, false] {
            let bounds = row(&mut call_window, SHARE_SOUND_ROW);
            call_window.simulate_click(bounds.center(), Default::default());
            collect(&mut call_window, None);
            assert_eq!(sound(&mut call_window), expected);
            assert!(
                call_window.debug_bounds(SHARE_SOUND_ROW).is_some(),
                "clicking a switch closed the share menu"
            );
        }
    }

    /// A click on the switch track itself toggles the row but leaves focus
    /// in the menu: the switch must not take focus and show its ring.
    #[gpui_kit::test]
    fn share_menu_switch_click_keeps_focus_in_the_menu(cx: &mut TestAppContext) {
        let (mut call_window, app) = open_share_menu(cx, true);
        let focused =
            |window: &mut VisualTestContext| window.update(|window, cx| window.focused(cx));
        let before = focused(&mut call_window);
        assert!(before.is_some(), "the open menu holds focus");
        let bounds = row(&mut call_window, SHARE_SOUND_ROW);
        // The switch sits at the right end of the row.
        let track = point(bounds.right() - px(10.), bounds.center().y);
        call_window.simulate_click(track, Default::default());
        collect(&mut call_window, None);
        assert!(call_window.update(|_, cx| app.read(cx).call_share_sound));
        assert!(
            focused(&mut call_window) == before,
            "clicking the switch track moved focus out of the menu"
        );
    }

    /// Standout needs the camera. When the camera goes off
    /// while the menu is open, the row must not toggle, by pointer or by a
    /// hover followed by Enter.
    #[gpui_kit::test]
    fn share_menu_standout_follows_the_live_camera(cx: &mut TestAppContext) {
        let (mut call_window, app) = open_share_menu(cx, true);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model.camera_on = false;
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        let bounds = row(&mut call_window, SHARE_STANDOUT_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        assert!(
            !standout_chosen(&mut call_window, &app),
            "the standout switch toggled with the camera off"
        );
    }

    /// An inactive row is skipped by Enter, even after the pointer hovered it.
    #[gpui_kit::test]
    fn share_menu_enter_skips_a_hovered_inactive_row(cx: &mut TestAppContext) {
        let (mut call_window, app) = open_share_menu(cx, false);
        let bounds = row(&mut call_window, SHARE_STANDOUT_ROW);
        call_window.simulate_mouse_move(bounds.center(), None, Default::default());
        collect(&mut call_window, None);
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        assert!(
            !standout_chosen(&mut call_window, &app),
            "Enter toggled the inactive standout row"
        );
        assert!(
            call_window.debug_bounds(SHARE_SOUND_ROW).is_some(),
            "Enter on an inactive row closed the menu"
        );
    }

    /// The standout row reads the camera live: when the camera comes on
    /// while the menu is open, the row toggles and the menu stays open.
    #[gpui_kit::test]
    fn share_menu_standout_works_once_the_camera_comes_on(cx: &mut TestAppContext) {
        let (mut call_window, app) = open_share_menu(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model.camera_on = true;
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        let bounds = row(&mut call_window, SHARE_STANDOUT_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        assert!(
            standout_chosen(&mut call_window, &app),
            "the standout switch stayed blocked after the camera came on"
        );
        assert!(
            call_window.debug_bounds(SHARE_SOUND_ROW).is_some(),
            "toggling the standout switch closed the share menu"
        );
    }

    const MIC_CONTROLS: &str = "shell/islands/main/call-header/controls/mic";
    const MUSIC_MODE_ROW: &str = "call-menu/call-music-mode";
    const NOISE_ROW: &str = "call-menu/call-noise-suppression";

    /// The row lookups match English labels, so a test keeps its language on English for them.
    fn english_ui() -> app_base::ui_locale::LocaleTestGuard {
        let guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        guard
    }

    fn noise_label() -> String {
        crate::i18n::tr("settings.devices.noise_suppression")
    }

    fn gain_label() -> String {
        crate::i18n::tr("settings.devices.auto_gain")
    }

    /// Opens the microphone menu of a call with music mode off and noise
    /// suppression on, and returns the call window.
    fn open_mic_menu(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
        open_mic_menu_with(cx, false)
    }

    /// Opens the microphone menu of a call with the given music mode and
    /// noise suppression on, and returns the call window.
    fn open_mic_menu_with(
        cx: &mut TestAppContext,
        music_mode: bool,
    ) -> (VisualTestContext, Entity<AppState>) {
        let (mut call_window, app) = mount_mic_call(cx, music_mode);
        let mic = call_window.debug_bounds(MIC_CONTROLS).unwrap();
        // The menu chevron sits at the right end of the mic control.
        let chevron = point(mic.right() - px(8.), mic.center().y);
        call_window.simulate_click(chevron, Default::default());
        collect(&mut call_window, Some(MUSIC_MODE_ROW));
        (call_window, app)
    }

    /// Mounts a call with the given music mode and noise suppression on,
    /// with the microphone menu still closed, and returns the call window.
    fn mount_mic_call(
        cx: &mut TestAppContext,
        music_mode: bool,
    ) -> (VisualTestContext, Entity<AppState>) {
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.call = Some(gallery_call());
                state.call_mic = calling::MicSettings {
                    music_mode,
                    ..calling::MicSettings::default()
                };
                cx.notify();
            })
        });
        let mut call_window = call_window_context(&mut visual);
        collect(&mut call_window, Some(MIC_CONTROLS));
        (call_window, app)
    }

    fn mic_row(window: &mut VisualTestContext, path: &'static str) -> Bounds<Pixels> {
        window
            .debug_bounds(path)
            .unwrap_or_else(|| panic!("{path} missing: the microphone menu closed"))
    }

    /// The Music mode switch in the microphone menu toggles in place: the
    /// menu stays open, and a second click flips it back from the live state.
    #[gpui_kit::test]
    fn mic_menu_music_mode_keeps_the_menu_open(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu(cx);
        let music = |window: &mut VisualTestContext| {
            window.update(|_, cx| app.read(cx).call_mic.music_mode)
        };
        for expected in [true, false] {
            let bounds = mic_row(&mut call_window, MUSIC_MODE_ROW);
            call_window.simulate_click(bounds.center(), Default::default());
            collect(&mut call_window, None);
            assert_eq!(music(&mut call_window), expected);
            assert!(
                call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
                "clicking Music mode closed the microphone menu"
            );
        }
    }

    /// A click on the Music mode switch track toggles the row but leaves
    /// focus in the menu.
    #[gpui_kit::test]
    fn mic_menu_switch_click_keeps_focus_in_the_menu(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu(cx);
        let focused =
            |window: &mut VisualTestContext| window.update(|window, cx| window.focused(cx));
        let before = focused(&mut call_window);
        assert!(before.is_some(), "the open menu holds focus");
        let bounds = mic_row(&mut call_window, MUSIC_MODE_ROW);
        let track = point(bounds.right() - px(10.), bounds.center().y);
        call_window.simulate_click(track, Default::default());
        collect(&mut call_window, None);
        assert!(call_window.update(|_, cx| app.read(cx).call_mic.music_mode));
        assert!(
            focused(&mut call_window) == before,
            "clicking the switch track moved focus out of the menu"
        );
    }

    /// Music mode turns noise suppression off. After the switch goes on in
    /// the open menu, the noise suppression switch must not change.
    #[gpui_kit::test]
    fn mic_menu_noise_switch_follows_live_music_mode(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu(cx);
        let bounds = mic_row(&mut call_window, MUSIC_MODE_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        let bounds = mic_row(&mut call_window, NOISE_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(mic.music_mode);
        assert!(
            mic.noise_suppression,
            "noise suppression changed while music mode was on"
        );
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "a click on the blocked noise switch closed the microphone menu"
        );
        // Hover then Enter on the blocked row: still nothing, menu stays open.
        call_window.simulate_mouse_move(bounds.center(), None, Default::default());
        collect(&mut call_window, None);
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(mic.noise_suppression);
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "Enter on the blocked noise switch closed the microphone menu"
        );
    }

    /// Opened with music mode on, then music mode goes off in the open
    /// menu: the noise switch works again without reopening the menu.
    #[gpui_kit::test]
    fn mic_menu_noise_switch_works_after_music_mode_goes_off(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu_with(cx, true);
        let bounds = mic_row(&mut call_window, MUSIC_MODE_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        assert!(!call_window.update(|_, cx| app.read(cx).call_mic.music_mode));
        let bounds = mic_row(&mut call_window, NOISE_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(
            !mic.noise_suppression,
            "the noise switch stayed blocked after music mode went off"
        );
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "toggling noise suppression closed the microphone menu"
        );
    }

    /// The noise switch toggles by hover and Enter too, in place.
    #[gpui_kit::test]
    fn mic_menu_noise_switch_enter_keeps_the_menu_open(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu(cx);
        let bounds = mic_row(&mut call_window, NOISE_ROW);
        call_window.simulate_mouse_move(bounds.center(), None, Default::default());
        collect(&mut call_window, None);
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(!mic.noise_suppression);
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "Enter on the noise switch closed the microphone menu"
        );
    }

    const MIC_CHEVRON: &str = "call-mic-menu";

    fn focused(window: &mut VisualTestContext) -> Option<FocusHandle> {
        window.update(|window, cx| window.focused(cx))
    }

    /// The `menuitem` node of the open menu with this accessible name. A
    /// switch row is a `menuitemcheckbox`.
    fn menu_item(window: &mut VisualTestContext, label: &str) -> Option<ElementSnapshot> {
        window.update(|window, cx| {
            window.render_frame(cx);
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .find(|item| {
                    matches!(item.role(), Some(Role::MenuItem | Role::MenuItemCheckBox))
                        && item.label() == Some(label)
                })
        })
    }

    /// A disabled row is skipped by Enter, even after the pointer hovered
    /// it: the menu stays open. A listen-only call shows "No microphone
    /// found" as a disabled row.
    #[gpui_kit::test]
    fn mic_menu_enter_skips_a_hovered_disabled_row(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model.listen_only = true;
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        let mic = call_window.debug_bounds(MIC_CONTROLS).unwrap();
        let chevron = point(mic.right() - px(8.), mic.center().y);
        call_window.simulate_click(chevron, Default::default());
        collect(&mut call_window, Some(MUSIC_MODE_ROW));
        let hint = menu_item(
            &mut call_window,
            &crate::i18n::tr("calls.chrome.no_microphone"),
        )
        .expect("the disabled microphone hint row is missing");
        call_window.simulate_mouse_move(hint.bounds().center(), None, Default::default());
        collect(&mut call_window, None);
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "Enter on a disabled row closed the menu"
        );
    }

    /// Switch rows tell assistive technology whether they are on, and
    /// follow the live state while the menu is open.
    #[gpui_kit::test]
    fn share_menu_switch_rows_announce_their_state(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = open_share_menu(cx, true);
        let sound = |window: &mut VisualTestContext| {
            menu_item(window, "Include computer sound")
                .expect("sound row missing")
                .checked()
        };
        assert_eq!(sound(&mut call_window), Some(false));
        let bounds = row(&mut call_window, SHARE_SOUND_ROW);
        call_window.simulate_click(bounds.center(), Default::default());
        collect(&mut call_window, None);
        assert_eq!(
            sound(&mut call_window),
            Some(true),
            "the row still reads off"
        );
        let standout = menu_item(&mut call_window, "Standout").expect("standout row missing");
        assert_eq!(standout.checked(), Some(false));
    }

    /// Without a camera the standout switch reads off, as it shows.
    #[gpui_kit::test]
    fn share_menu_inactive_standout_announces_off(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_share_menu(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.call_presenter_mode = calling::PresenterMode::Standout;
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        let standout = menu_item(&mut call_window, "Standout").expect("standout row missing");
        assert_eq!(standout.checked(), Some(false));
    }

    #[gpui_kit::test]
    fn mic_menu_music_mode_announces_its_state(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = open_mic_menu_with(cx, true);
        let music = menu_item(&mut call_window, "Music mode").expect("Music mode row missing");
        assert_eq!(music.checked(), Some(true));
    }

    fn chevron_focused(window: &mut VisualTestContext) -> bool {
        window.update(|window, cx| {
            window.render_frame(cx);
            window
                .try_find(MIC_CHEVRON)
                .and_then(|chevron| chevron.focused())
                == Some(true)
        })
    }

    /// Tabs to the microphone menu chevron and opens the menu with Space.
    fn open_mic_menu_by_keyboard(window: &mut VisualTestContext) {
        for _ in 0..40 {
            if chevron_focused(window) {
                break;
            }
            window.simulate_keystrokes("tab");
            collect(window, None);
        }
        assert!(
            chevron_focused(window),
            "Tab never reached the menu chevron"
        );
        window.simulate_keystrokes("space");
        collect(window, Some(MUSIC_MODE_ROW));
    }

    /// Moves the menu highlight down with the arrow keys onto `label`.
    fn arrow_to(window: &mut VisualTestContext, label: &str) {
        for _ in 0..20 {
            let item = menu_item(window, label).unwrap_or_else(|| panic!("{label} row missing"));
            if item.selected() == Some(true) {
                return;
            }
            window.simulate_keystrokes("down");
            collect(window, None);
        }
        panic!("the arrow keys never reached {label}");
    }

    /// Every switch row in the call menus is a custom element; its
    /// `menuitem` node must still carry the row's label as accessible name.
    fn assert_switch_rows_named(window: &mut VisualTestContext, labels: &[String]) {
        for label in labels {
            assert!(
                menu_item(window, label).is_some(),
                "the {label} switch row has no accessible name"
            );
        }
    }

    /// Clicks the call control with this element id.
    fn click_control(window: &mut VisualTestContext, id: &'static str) {
        let bounds = window.update(|window, cx| {
            window.render_frame(cx);
            window
                .try_find(id)
                .unwrap_or_else(|| panic!("{id} missing"))
                .bounds()
        });
        window.simulate_click(bounds.center(), Default::default());
        collect(window, None);
    }

    /// A call with its commands kept, and the mic tool clicked.
    fn call_with_clicked_mic(
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        Entity<AppState>,
        tokio::sync::mpsc::UnboundedReceiver<CallCommand>,
    ) {
        let (mut call_window, app) = mount_mic_call(cx, false);
        let (commands, sent) = tokio::sync::mpsc::unbounded_channel();
        call_window.update(|_, cx| {
            app.update(cx, |state, _| {
                state.call.as_mut().unwrap().commands = commands
            });
        });
        let mic_group = call_window
            .debug_bounds("shell/islands/main/call-header/controls/mic")
            .expect("mic control rendered");
        // The mic tool sits left of its menu chevron.
        let mic = point(mic_group.left() + px(20.), mic_group.center().y);
        call_window.simulate_click(mic, Default::default());
        collect(&mut call_window, None);
        (call_window, app, sent)
    }

    fn mute_presses(sent: &mut tokio::sync::mpsc::UnboundedReceiver<CallCommand>) -> usize {
        std::iter::from_fn(|| sent.try_recv().ok())
            .filter(|command| matches!(command, CallCommand::Mute(_)))
            .count()
    }

    fn dispatch_key(window: &mut VisualTestContext, event: impl gpui_kit::InputEvent) {
        let event = event.to_platform_input();
        window.update(|window, cx| {
            window.dispatch_event(event, cx);
        });
        collect(window, None);
    }

    /// As in Teams, Space presses the call control that was clicked last.
    #[gpui_kit::test]
    fn space_presses_the_last_clicked_call_control(cx: &mut TestAppContext) {
        let (mut call_window, _app, mut sent) = call_with_clicked_mic(cx);
        for _ in 0..2 {
            call_window.update(|window, cx| window.press("space", cx));
            collect(&mut call_window, None);
        }
        assert_eq!(
            mute_presses(&mut sent),
            3,
            "one click and two presses of Space"
        );
    }

    /// Ctrl+Space held on a focused mic, with Ctrl let go first, must not flip it.
    #[gpui_kit::test]
    fn a_push_to_talk_hold_does_not_press_the_focused_mic(cx: &mut TestAppContext) {
        let (mut call_window, _app, mut sent) = call_with_clicked_mic(cx);
        let key = |text: &str| gpui_kit::Keystroke::parse(text).unwrap();
        let down = |keystroke, is_held| gpui_kit::KeyDownEvent {
            keystroke,
            is_held,
            prefer_character_input: false,
        };
        dispatch_key(&mut call_window, down(key("ctrl-space"), false));
        dispatch_key(&mut call_window, down(key("space"), true));
        dispatch_key(
            &mut call_window,
            gpui_kit::KeyUpEvent {
                keystroke: key("space"),
            },
        );
        assert_eq!(mute_presses(&mut sent), 1, "only the click toggles");
    }

    /// When the focused mic stops taking focus, the call shortcuts keep working.
    #[gpui_kit::test]
    fn focus_returns_to_the_call_window_when_the_focused_tool_goes(cx: &mut TestAppContext) {
        let (mut call_window, app, _sent) = call_with_clicked_mic(cx);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.call.as_mut().unwrap().model.audio_off = true;
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        collect(&mut call_window, None);
        call_window.simulate_keystrokes("ctrl-shift-k");
        let hand_raised = call_window
            .update(|_, cx| app.read(cx).call.as_ref().unwrap().model.own_hand.is_some());
        assert!(
            hand_raised,
            "Ctrl+Shift+K no longer reaches the call window"
        );
    }

    #[gpui_kit::test]
    fn share_menu_switch_rows_have_accessible_names(cx: &mut TestAppContext) {
        let _english = english_ui();
        // Camera off: all but the first mode are inactive.
        let (mut call_window, _app) = open_share_menu(cx, false);
        assert_switch_rows_named(
            &mut call_window,
            &[
                "Include computer sound".into(),
                "Optimize for playing video".into(),
                "Content only".into(),
                "Standout".into(),
                "Side-by-side".into(),
                "Reporter".into(),
            ],
        );
    }

    #[gpui_kit::test]
    fn mic_menu_switch_rows_have_accessible_names(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = open_mic_menu(cx);
        assert_switch_rows_named(
            &mut call_window,
            &[gain_label(), noise_label(), "Music mode".into()],
        );
    }

    /// The level row has no text, so it carries its own accessible name.
    #[gpui_kit::test]
    fn mic_menu_level_row_has_an_accessible_name(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = open_mic_menu(cx);
        collect(&mut call_window, Some(MIC_LEVEL_TAG));
        let level = menu_item(&mut call_window, "Microphone level")
            .expect("the mic level row has no accessible name");
        let meter = call_window
            .debug_bounds(MIC_LEVEL_TAG)
            .expect("mic level row rendered");
        assert!(
            contains(level.bounds(), meter),
            "the accessible name sits on another row"
        );
    }

    /// A click on the icon mutes, one on the slider sets the volume, and the menu stays open.
    #[gpui_kit::test]
    fn mic_menu_speaker_row_mutes_and_sets_the_volume(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = open_mic_menu(cx);
        collect(&mut call_window, Some(SPEAKER_VOLUME_TAG));
        let row = call_window
            .debug_bounds(SPEAKER_VOLUME_TAG)
            .expect("speaker volume row rendered");
        let level =
            |visual: &mut VisualTestContext| visual.update(|_, cx| app.read(cx).call_speaker());
        let glyph = point(row.left() + px(8.), row.center().y);
        call_window.simulate_click(glyph, Default::default());
        assert_eq!(level(&mut call_window).heard(), 0);
        call_window.simulate_click(glyph, Default::default());
        assert_eq!(level(&mut call_window).heard(), 100);
        call_window.simulate_click(row.center(), Default::default());
        let volume = level(&mut call_window);
        assert!((30..80).contains(&volume.heard()), "{volume:?}");
        call_window.simulate_mouse_move(row.center(), None, Default::default());
        collect(&mut call_window, None);
        let percent = call_window
            .debug_bounds(SPEAKER_PERCENT_TAG)
            .expect("the volume shows above the thumb");
        assert!(percent.bottom() <= row.center().y, "{percent:?} {row:?}");
        assert!(call_window.debug_bounds(SPEAKER_VOLUME_TAG).is_some());
        assert!(menu_item(&mut call_window, "Mute speaker").is_some());
    }

    /// The key mutes with the menu closed, so the call has to say that it is silent.
    #[gpui_kit::test]
    fn a_muted_speaker_shows_a_line_in_the_call(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        collect(&mut call_window, None);
        assert!(call_window.debug_bounds(SPEAKER_BANNER_TAG).is_none());
        for shown in [true, false] {
            call_window.update(|_, cx| app.update(cx, |state, cx| state.toggle_call_speaker(cx)));
            collect(&mut call_window, None);
            assert_eq!(
                call_window.debug_bounds(SPEAKER_BANNER_TAG).is_some(),
                shown
            );
        }
    }

    /// The View menu sits in the More menu as a submenu.
    #[gpui_kit::test]
    fn view_menu_switch_rows_have_accessible_names(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = mount_mic_call(cx, false);
        click_control(&mut call_window, "call-more");
        let view = menu_item(&mut call_window, "View").expect("View row missing");
        call_window.simulate_mouse_move(view.bounds().center(), None, Default::default());
        collect(&mut call_window, None);
        call_window.simulate_click(view.bounds().center(), Default::default());
        collect(&mut call_window, None);
        assert_switch_rows_named(
            &mut call_window,
            &[
                "Hide people without video".into(),
                "Hide me".into(),
                "Hide meeting timer".into(),
                "Chat bubbles".into(),
            ],
        );
    }

    #[gpui_kit::test]
    fn camera_menu_switch_rows_have_accessible_names(cx: &mut TestAppContext) {
        let _english = english_ui();
        use crate::i18n::tr;
        let (mut call_window, app) = mount_mic_call(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model
                        .apply(CallUpdate::Cameras(vec![calling::CameraDevice {
                            key: "0".into(),
                            name: "Guard Camera".into(),
                            dshow_alias: None,
                        }]));
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        click_control(&mut call_window, "call-camera-menu");
        assert_switch_rows_named(
            &mut call_window,
            &[
                tr("calls.chrome.mirror_video"),
                tr("calls.chrome.auto_framing"),
                tr("calls.chrome.adjust_brightness"),
                tr("calls.chrome.soft_focus"),
            ],
        );
    }

    /// More devices than fit, as on a laptop whose camera driver lists every
    /// capture node of its image processor.
    const MANY_DEVICES: u16 = 30;

    fn many_audio_devices(kind: &str) -> Vec<calling::AudioDevice> {
        (0..MANY_DEVICES)
            .map(|index| calling::AudioDevice {
                index,
                guid: format!("guard-{kind}-{index}"),
                name: format!("Guard {kind} {index}"),
            })
            .collect()
    }

    /// Asserts that the open device menu ends inside the call window and that
    /// scrolling it brings `last_row`, the bottom row of the device list, into
    /// view.
    fn assert_device_menu_scrolls_to(call_window: &mut VisualTestContext, last_row: &str) {
        collect(call_window, Some(MENU));
        let menu = call_window
            .debug_bounds(MENU)
            .expect("device menu rendered");
        let viewport = call_window.update(|window, _| window.viewport_size());
        assert!(
            menu.bottom() <= viewport.height,
            "device menu {menu:?} runs past the {viewport:?} call window"
        );
        call_window.simulate_event(ScrollWheelEvent {
            position: menu.center(),
            delta: ScrollDelta::Pixels(point(px(0.), -viewport.height * 4.)),
            ..Default::default()
        });
        collect(call_window, None);
        let row = menu_item(call_window, last_row)
            .unwrap_or_else(|| panic!("{last_row} missing from the device menu"))
            .bounds();
        assert!(
            menu.top() <= row.top() && row.bottom() <= menu.bottom(),
            "{last_row} at {row:?} stays outside the device menu {menu:?} after scrolling"
        );
    }

    #[gpui_kit::test]
    fn camera_menu_with_many_cameras_scrolls_inside_the_call_window(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model.apply(CallUpdate::Cameras(
                        (0..MANY_DEVICES)
                            .map(|index| calling::CameraDevice {
                                key: index.to_string(),
                                name: format!("Guard Camera {index}"),
                                dshow_alias: None,
                            })
                            .collect(),
                    ));
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        click_control(&mut call_window, "call-camera-menu");
        assert_device_menu_scrolls_to(&mut call_window, "Guard Camera 29");
    }

    /// With one camera the whole camera menu, down to its last row, shows
    /// without scrolling in the default call window: the header menu height
    /// cap does not cut off an ordinary menu.
    #[gpui_kit::test]
    fn camera_menu_with_one_camera_shows_every_row(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model
                        .apply(CallUpdate::Cameras(vec![calling::CameraDevice {
                            key: "0".into(),
                            name: "Guard Camera".into(),
                            dshow_alias: None,
                        }]));
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        click_control(&mut call_window, "call-camera-menu");
        collect(&mut call_window, Some(MENU));
        let menu = call_window
            .debug_bounds(MENU)
            .expect("camera menu rendered");
        let lowest = call_window
            .update(|window, cx| {
                window.render_frame(cx);
                gpui_kit::base::test_support::snapshots(window)
                    .into_iter()
                    .filter(|item| {
                        matches!(item.role(), Some(Role::MenuItem | Role::MenuItemCheckBox))
                    })
                    .map(|item| item.bounds())
                    .max_by(|a, b| a.bottom().partial_cmp(&b.bottom()).expect("finite"))
            })
            .expect("camera menu has rows");
        assert!(
            lowest.bottom() <= menu.bottom(),
            "the last camera menu row {lowest:?} is cut off by the menu {menu:?}"
        );
    }

    #[gpui_kit::test]
    fn mic_menu_with_many_devices_scrolls_inside_the_call_window(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        call_window.update(|_, cx| {
            app.update(cx, |state, cx| {
                if let Some(call) = state.call.as_mut() {
                    call.model.apply(CallUpdate::Devices(calling::DeviceLists {
                        inputs: many_audio_devices("Microphone"),
                        outputs: many_audio_devices("Speaker"),
                    }));
                }
                cx.notify();
            })
        });
        collect(&mut call_window, None);
        let mic = call_window
            .debug_bounds(MIC_CONTROLS)
            .expect("mic controls rendered");
        call_window.simulate_click(
            point(mic.right() - px(8.), mic.center().y),
            Default::default(),
        );
        assert_device_menu_scrolls_to(&mut call_window, "Guard Microphone 29");
    }

    /// A blocked noise switch gets no highlight under the pointer and reads
    /// off; once Music mode goes off in the open menu, the same row lights
    /// up again and reads on.
    #[gpui_kit::test]
    fn mic_menu_blocked_noise_switch_has_no_hover_highlight(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, _app) = open_mic_menu_with(cx, true);
        let bounds = mic_row(&mut call_window, NOISE_ROW);
        call_window.simulate_mouse_move(bounds.center(), None, Default::default());
        collect(&mut call_window, None);
        let noise = menu_item(&mut call_window, &noise_label()).expect("noise row missing");
        assert_eq!(
            noise.selected(),
            Some(false),
            "a blocked row lit up on hover"
        );
        assert_eq!(noise.checked(), Some(false), "a blocked switch reads on");
        let music = mic_row(&mut call_window, MUSIC_MODE_ROW);
        call_window.simulate_click(music.center(), Default::default());
        collect(&mut call_window, None);
        call_window.simulate_mouse_move(bounds.center(), None, Default::default());
        collect(&mut call_window, None);
        let noise = menu_item(&mut call_window, &noise_label()).expect("noise row missing");
        assert_eq!(
            noise.selected(),
            Some(true),
            "an active row did not light up"
        );
        assert_eq!(noise.checked(), Some(true));
    }

    /// Keyboard only: Tab to the chevron, Space opens the menu, the arrow
    /// keys reach the noise switch and Enter flips it. The menu stays open
    /// and keeps focus.
    #[gpui_kit::test]
    fn mic_menu_noise_switch_keyboard_toggle(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, false);
        open_mic_menu_by_keyboard(&mut call_window);
        let before = focused(&mut call_window);
        arrow_to(&mut call_window, &noise_label());
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(!mic.noise_suppression);
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "Enter on the noise switch closed the microphone menu"
        );
        assert!(
            focused(&mut call_window) == before,
            "the toggle moved focus out of the menu"
        );
    }

    /// With Music mode on, the arrow keys still reach the blocked noise
    /// switch; Enter on it does nothing and the menu stays.
    #[gpui_kit::test]
    fn mic_menu_keyboard_reaches_a_blocked_noise_switch(cx: &mut TestAppContext) {
        let _english = english_ui();
        let (mut call_window, app) = mount_mic_call(cx, true);
        open_mic_menu_by_keyboard(&mut call_window);
        arrow_to(&mut call_window, &noise_label());
        call_window.simulate_keystrokes("enter");
        collect(&mut call_window, None);
        let mic = call_window.update(|_, cx| app.read(cx).call_mic);
        assert!(mic.noise_suppression);
        assert!(
            call_window.debug_bounds(MUSIC_MODE_ROW).is_some(),
            "Enter on the blocked noise switch closed the microphone menu"
        );
    }

    /// Shows an empty quick view and returns the height of its hint.
    fn empty_quick_view_height(
        visual: &mut VisualTestContext,
        app: &Entity<AppState>,
        view: QuickView,
        window_width: f32,
    ) -> f32 {
        visual.simulate_resize(size(px(window_width), px(800.)));
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.saved.replace(Vec::new());
                state.quick_view = Some(view);
                cx.notify();
            })
        });
        collect(visual, None);
        let hint = visual.debug_bounds(QUICK_VIEW_EMPTY).expect("empty hint");
        f32::from(hint.size.height)
    }

    /// The hint of an empty list goes on in the next line instead of being cut
    /// at both sides.
    #[gpui_kit::test]
    fn the_hint_of_an_empty_quick_view_wraps(cx: &mut TestAppContext) {
        let _lock = crate::i18n::locale_test_lock();
        let _reset = LocaleReset;
        let (handle, app) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        app_base::ui_locale::apply_locale("en");
        let one_line = empty_quick_view_height(&mut visual, &app, QuickView::Drafts, 1920.);
        app_base::ui_locale::apply_locale("de");
        for (view, window_width) in [
            (QuickView::Drafts, 640.),
            (QuickView::Saved, 640.),
            (QuickView::Saved, 1200.),
        ] {
            let height = empty_quick_view_height(&mut visual, &app, view, window_width);
            assert!(
                height > one_line + 10.,
                "{view:?} at {window_width} px stays on one line: {height} px, one line is {one_line} px"
            );
        }
    }

    #[gpui_kit::test]
    fn collapsed_quick_view_shortcut_opens_without_expanding(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.), px(800.)));
        visual.update(|_, cx| {
            state.update(cx, |state, cx| state.toggle_collapsed("quick-views", cx))
        });
        collect(&mut visual, None);
        let shortcut = visual
            .debug_bounds("quick-view/Saved")
            .expect("collapsed Quick views header shows the Saved shortcut");
        visual.simulate_click(shortcut.center(), Default::default());
        let (open_view, still_collapsed) = visual.update(|_, cx| {
            (
                state.read(cx).quick_view,
                state.read(cx).collapsed.contains("quick-views"),
            )
        });
        assert_eq!(open_view, Some(QuickView::Saved));
        assert!(still_collapsed, "the shortcut must not expand Quick views");
    }

    #[gpui_kit::test]
    fn compact_density_aligns_own_and_other_messages_left(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let window_size = size(px(1280.), px(800.));
        visual.simulate_resize(window_size);
        let window = Bounds {
            origin: point(px(0.), px(0.)),
            size: window_size,
        };
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.select(Selection::Chat("demo-chat-priya".to_owned()), cx);
            });
        });
        let bubbles = |visual: &mut VisualTestContext| -> Vec<Bounds<Pixels>> {
            let mut found: Vec<Bounds<Pixels>> = BUBBLE_TAGS
                .iter()
                .filter_map(|tag| visual.debug_bounds(tag))
                .collect();
            found.sort_by(|left, right| f32::from(left.top()).total_cmp(&f32::from(right.top())));
            found
        };

        collect(&mut visual, Some(TIMELINE_TAG));
        let comfy = bubbles(&mut visual);
        assert!(comfy.len() >= 2, "expected own and other bubbles in comfy");
        assert!(
            comfy[0].left() > comfy[1].left(),
            "comfy keeps own message right-aligned: own {:?} other {:?}",
            comfy[0],
            comfy[1]
        );
        visual.simulate_mouse_move(comfy[0].center(), None, Default::default());
        collect(&mut visual, Some(TIMELINE_TAG));
        let comfy_toolbar = visual
            .debug_bounds(MESSAGE_TOOLBAR_TAG)
            .expect("comfy own hover toolbar");
        let comfy_timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            (f32::from(comfy_toolbar.right())
                - (f32::from(comfy[0].right()) - TOOLBAR_RIGHT_INSET))
                .abs()
                <= TOLERANCE
                && comfy_toolbar.left() >= comfy_timeline.left() - px(TOLERANCE)
                && comfy_toolbar.right() <= comfy_timeline.right() + px(TOLERANCE),
            "comfy own toolbar keeps its right edge flush inside timeline: toolbar {:?} bubble {:?} timeline {:?}",
            comfy_toolbar,
            comfy[0],
            comfy_timeline
        );
        let edit = visual
            .debug_bounds(TOOLBAR_EDIT_TAG)
            .expect("own hover toolbar has Edit");
        assert!(
            edit.right() < comfy_toolbar.right() && edit.left() > comfy_toolbar.left(),
            "Edit sits inside the toolbar: edit {edit:?} toolbar {comfy_toolbar:?}"
        );
        // Eight buttons, a divider and padding, however wide the message is.
        assert!(
            (px(250.)..px(290.)).contains(&comfy_toolbar.size.width),
            "toolbar keeps its own width: toolbar {comfy_toolbar:?} bubble {:?}",
            comfy[0]
        );

        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.save_chat_setting(
                    teams_core::ChatSettingChange::MessageDensity(
                        teams_core::MessageDensity::Compact,
                    ),
                    cx,
                );
            });
        });
        collect(&mut visual, Some(TIMELINE_TAG));
        let compact = bubbles(&mut visual);
        assert!(
            compact.len() >= 2,
            "expected own and other bubbles in compact"
        );
        let left_delta = (f32::from(compact[0].left()) - f32::from(compact[1].left())).abs();
        assert!(
            left_delta <= TOLERANCE,
            "compact aligns own and other messages on the same left edge: own {:?} other {:?}",
            compact[0],
            compact[1]
        );
        let timeline = visual.debug_bounds(TIMELINE_TAG).expect("timeline");
        assert!(
            compact[0].right() < comfy[0].right()
                && compact[0].right() < timeline.right() - px(100.),
            "compact moves own bubble from the right edge to the left: comfy {:?} compact {:?} timeline {:?}",
            comfy[0],
            compact[0],
            timeline
        );
        visual.simulate_mouse_move(compact[0].center(), None, Default::default());
        let tags = collect(&mut visual, Some(TIMELINE_TAG));
        let compact_toolbar = visual
            .debug_bounds(MESSAGE_TOOLBAR_TAG)
            .expect("compact own hover toolbar");
        assert!(
            compact_toolbar.left() >= timeline.left() - px(TOLERANCE)
                && compact_toolbar.right() <= timeline.right() + px(TOLERANCE),
            "compact own toolbar stays clamped inside timeline: toolbar {:?} timeline {:?}",
            compact_toolbar,
            timeline
        );
        assert!(
            compact_toolbar.left() >= compact[0].left() - px(TOLERANCE)
                && (f32::from(compact_toolbar.size.width) - f32::from(comfy_toolbar.size.width))
                    .abs()
                    <= TOLERANCE,
            "compact toolbar keeps its width and leaves the avatar free: toolbar {compact_toolbar:?} bubble {:?}",
            compact[0]
        );
        let found: Vec<String> = violations(&tags, window, &GUARDED)
            .into_iter()
            .map(|(key, message)| format!("compact:{key}: {message}"))
            .collect();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    #[gpui_kit::test]
    fn out_of_office_opens_from_status_dialog_and_general_settings(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));

        visual.update(|_, cx| {
            state.update(cx, |state, cx| state.request_status_message(cx));
        });
        collect(&mut visual, Some("status-message-schedule-oof"));
        let schedule_link = visual
            .debug_bounds("status-message-schedule-oof")
            .expect("schedule out of office link in status message dialog");
        visual.simulate_click(schedule_link.center(), Default::default());
        collect(&mut visual, Some("out-of-office-form"));
        assert!(
            visual.debug_bounds("out-of-office-form").is_some(),
            "out of office dialog opened from status message dialog"
        );
        let cancel = visual
            .debug_bounds("out-of-office-cancel")
            .expect("cancel button");
        visual.simulate_click(cancel.center(), Default::default());
        collect(&mut visual, None);
        assert!(visual.debug_bounds("out-of-office-form").is_none());

        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.open_settings(SettingsSection::General, cx)
            });
        });
        collect(&mut visual, Some(SETTINGS_BODY));
        let settings_body = visual.debug_bounds(SETTINGS_BODY).expect("settings body");
        visual.simulate_event(ScrollWheelEvent {
            position: settings_body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
            ..Default::default()
        });
        collect(&mut visual, Some("settings-out-of-office"));
        let settings_button = visual
            .debug_bounds("settings-out-of-office")
            .expect("out of office button in General settings");
        visual.simulate_click(settings_button.center(), Default::default());
        collect(&mut visual, Some("out-of-office-form"));
        assert!(
            visual.debug_bounds("out-of-office-form").is_some(),
            "out of office dialog opened from General settings"
        );
        let toggle = visual
            .debug_bounds("out-of-office-toggle")
            .expect("toggle switch");
        visual.simulate_click(toggle.center(), Default::default());
        collect(&mut visual, None);
        let save = visual
            .debug_bounds("out-of-office-save")
            .expect("save button");
        visual.simulate_click(save.center(), Default::default());
        collect(&mut visual, None);
        assert!(
            visual.debug_bounds("out-of-office-error").is_none(),
            "Save is off while there is no reply to send"
        );
        let toggle = visual
            .debug_bounds("out-of-office-toggle")
            .expect("toggle switch");
        visual.simulate_click(toggle.center(), Default::default());
        collect(&mut visual, None);
        let toggle = visual
            .debug_bounds("out-of-office-toggle")
            .expect("toggle switch");
        visual.simulate_click(toggle.center(), Default::default());
        collect(&mut visual, None);
        visual.simulate_input("Out for vacation");

        let save = visual
            .debug_bounds("out-of-office-save")
            .expect("save button");
        visual.simulate_click(save.center(), Default::default());
        collect(&mut visual, None);
        assert!(visual.debug_bounds("out-of-office-form").is_none());
        let saved = state.read_with(&visual, |state, _| {
            (
                state.out_of_office.clone(),
                state.own_status.out_of_office,
                state.own_status.out_of_office_note.clone(),
            )
        });
        assert!(
            saved
                .0
                .as_ref()
                .is_some_and(|oof| oof.enabled && !oof.scheduled)
        );
        assert!(saved.1);
        assert_eq!(saved.2.as_deref(), Some("Out for vacation"));

        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                let entry = state
                    .profiles
                    .entry(crate::demo::DEMO_USER_ID.to_owned())
                    .or_default();
                entry.fetching = true;
                entry.profile =
                    crate::demo_profiles::profile(crate::demo::DEMO_USER_ID).map(Arc::new);
                state.open_profile_card(crate::demo::DEMO_USER_ID, point(px(600.), px(200.)), cx);
            });
        });
        collect(&mut visual, Some("profile-status"));
        assert!(visual.debug_bounds("profile-status").is_some());
        visual.simulate_keystrokes("escape");
        collect(&mut visual, None);
        assert!(visual.debug_bounds("profile-status").is_none());

        let future_start = chrono::Utc::now() + chrono::Duration::hours(24);
        let future_end = future_start + chrono::Duration::hours(24);
        visual.update(|_, cx| {
            state.update(cx, |state, _| {
                if let Some(oof) = &mut state.out_of_office {
                    oof.start = future_start;
                    oof.end = future_end;
                }
            });
        });
        let settings_button = visual
            .debug_bounds("settings-out-of-office")
            .expect("out of office button still reachable in General settings");
        visual.simulate_click(settings_button.center(), Default::default());
        collect(&mut visual, Some("out-of-office-form"));

        let outside_org = visual
            .debug_bounds("out-of-office-outside-org")
            .expect("outside organization checkbox");
        let scheduled = visual
            .debug_bounds("out-of-office-scheduled")
            .expect("scheduled checkbox");
        assert!(
            outside_org.top() < scheduled.top(),
            "outside organization ({outside_org:?}) must appear above scheduled ({scheduled:?})"
        );
        visual.simulate_click(outside_org.center(), Default::default());
        collect(&mut visual, None);
        let scheduled = visual
            .debug_bounds("out-of-office-scheduled")
            .expect("scheduled checkbox");
        visual.simulate_click(scheduled.center(), Default::default());
        collect(&mut visual, Some("out-of-office-all-outside"));

        visual.simulate_resize(size(px(640.), px(480.)));
        let compact_tags = collect(&mut visual, Some("out-of-office-all-outside"));
        let compact_window = Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(640.), px(480.)),
        };
        let found: Vec<_> = violations(&compact_tags, compact_window, &GUARDED)
            .into_iter()
            .filter(|(key, _)| !key.starts_with("title-bar"))
            .collect();
        assert!(
            found.is_empty(),
            "layout violations at 640x480 with expanded out of office dialog: {found:?}"
        );
        let dialog0 = visual.debug_bounds("dialog-0").expect("dialog bounds");
        assert!(
            dialog0.right() <= compact_window.right() + px(TOLERANCE)
                && dialog0.bottom() <= compact_window.bottom() + px(TOLERANCE),
            "dialog {dialog0:?} overflows 640x480 window {compact_window:?}"
        );

        let save = visual
            .debug_bounds("out-of-office-save")
            .expect("save button");
        visual.simulate_click(save.center(), Default::default());
        collect(&mut visual, None);
        assert!(visual.debug_bounds("out-of-office-form").is_none());
        let scheduled_saved = state.read_with(&visual, |state, _| {
            (
                state.out_of_office.clone(),
                state.own_status.out_of_office,
                state.own_status.out_of_office_note.clone(),
            )
        });
        assert!(scheduled_saved.0.as_ref().is_some_and(|oof| {
            oof.enabled
                && oof.send_outside_org
                && oof.scheduled
                && oof.internal_message == "Out for vacation"
        }));
        assert!(!scheduled_saved.1);
        assert_eq!(scheduled_saved.2, None);
    }

    /// Draws until the start screen is gone, then presses `keys`.
    fn calendar_keys(visual: &mut VisualTestContext, keys: &str) {
        // The start screen takes the clicks that come after the keys.
        collect(visual, None);
        for _ in 0..3 {
            visual.executor().advance_clock(Duration::from_secs(2));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    }

    fn calendar_span(
        state: &Entity<AppState>,
        visual: &mut VisualTestContext,
    ) -> crate::call::week_grid::CalendarSpan {
        visual.update(|_, cx| {
            app_calendar_state::calendar(state, cx)
                .read(cx)
                .calendar_week
                .span
        })
    }

    #[gpui_kit::test]
    fn the_start_dialog_of_an_agent_is_not_behind_the_settings(cx: &mut TestAppContext) {
        use crate::agents::runs::{AgentRunsEvent, StartRequest};
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "escape");
        visual.update(|_, cx| {
            state.update(cx, |state, cx| {
                state.open_settings(SettingsSection::Mcp, cx)
            })
        });
        collect(&mut visual, Some("settings"));
        assert!(visual.debug_bounds("settings").is_some());
        visual.update(|_, cx| {
            let runs = crate::agents::runs_handle(cx).expect("agents");
            let request = StartRequest {
                action_id: "answer-this".into(),
                conversation_id: "demo-chat-release".into(),
                message_id: "m1".into(),
            };
            runs.update(cx, |_, cx| cx.emit(AgentRunsEvent::StartRequested(request)));
        });
        visual.run_until_parked();
        collect(&mut visual, Some("agent-dialog-card"));
        assert!(visual.debug_bounds("agent-dialog-card").is_some());
        assert!(visual.debug_bounds("settings").is_none());
    }

    #[gpui_kit::test]
    fn calendar_keys_work_in_month_view_after_a_click_in_the_week_grid(cx: &mut TestAppContext) {
        use crate::call::week_grid::CalendarSpan;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "ctrl-4");
        calendar_keys(&mut visual, "alt-shift-3");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let grid = visual
            .debug_bounds("shell/islands/calendar/panels")
            .expect("week grid");
        // In the free strip at the right of a day: elsewhere a meeting can lie, depending on the time
        // of day the grid is scrolled to, and a click would open it.
        let day = grid.size.width / 7.;
        click_at(
            &mut visual,
            point(grid.right() - day - px(2.), grid.center().y),
        );
        calendar_keys(&mut visual, "alt-shift-4");
        assert_eq!(calendar_span(&state, &mut visual), CalendarSpan::Month);
        calendar_keys(&mut visual, "alt-shift-1");
        assert_eq!(calendar_span(&state, &mut visual), CalendarSpan::Day);
    }

    #[gpui_kit::test]
    fn calendar_keys_leave_the_view_alone_while_the_date_picker_is_open(cx: &mut TestAppContext) {
        use crate::call::week_grid::CalendarSpan;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "ctrl-4");
        calendar_keys(&mut visual, "alt-shift-3");
        click_control(&mut visual, "calendar-date-title");
        calendar_keys(&mut visual, "ctrl-4");
        calendar_keys(&mut visual, "alt-shift-1");
        assert!(
            visual
                .debug_bounds("shell/islands/calendar/date-picker")
                .is_some()
        );
        assert_eq!(calendar_span(&state, &mut visual), CalendarSpan::Week);
        calendar_keys(&mut visual, "escape");
        calendar_keys(&mut visual, "alt-shift-1");
        assert_eq!(calendar_span(&state, &mut visual), CalendarSpan::Day);
    }

    #[gpui_kit::test]
    fn the_arrows_of_the_date_picker_show_another_month(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "ctrl-4");
        let page_start = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let calendar = app_calendar_state::calendar(&state, cx).read(cx);
                calendar.calendar_week.start.expect("a week")
            })
        };
        let first = crate::call::week_grid::first_of_month(page_start(&mut visual));
        let middle = |months| first + chrono::Months::new(months) + chrono::Days::new(14);
        let shows = |visual: &mut VisualTestContext, day: chrono::NaiveDate| {
            let day = format!("date-picker-{day}");
            visual.debug_bounds(day.leak()).is_some()
        };
        click_control(&mut visual, "calendar-date-title");
        for months in 1..=2 {
            click_control(&mut visual, "date-picker-forward");
            assert!(shows(&mut visual, middle(months)), "{months}");
        }
        let day = format!("date-picker-{}", middle(2));
        let day = visual.debug_bounds(day.leak()).expect("the day");
        click_at(&mut visual, day.center());
        collect(&mut visual, None);
        assert!(
            visual
                .debug_bounds("shell/islands/calendar/date-picker")
                .is_none()
        );
        let start = page_start(&mut visual);
        assert!((middle(2) - start).num_days().abs() < 7, "{start}");

        // Opened again, it starts at the month of the page and not where it was left.
        click_control(&mut visual, "calendar-date-title");
        click_control(&mut visual, "date-picker-back");
        calendar_keys(&mut visual, "escape");
        click_control(&mut visual, "calendar-date-title");
        assert!(shows(&mut visual, middle(2)));

        // The page moves under the open picker, as when a notification opens a meeting.
        visual.update(|_, cx| {
            let calendar = app_calendar_state::calendar(&state, cx);
            calendar.update(cx, |calendar, cx| {
                calendar.show_calendar_date(middle(4), cx)
            })
        });
        visual.run_until_parked();
        collect(&mut visual, None);
        assert!(shows(&mut visual, middle(4)));
    }

    #[gpui_kit::test]
    fn calendar_month_and_mini_month_with_week_numbers_fit_a_narrow_window(
        cx: &mut TestAppContext,
    ) {
        use crate::call::week_grid::CalendarSpan;
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|_, cx| {
            app_calendar_state::calendar(&state, cx).update(cx, |cal, cx| {
                cal.update_calendar_behaviour(|prefs| prefs.show_week_numbers = true, cx)
            });
        });
        calendar_keys(&mut visual, "ctrl-4");
        calendar_keys(&mut visual, "alt-shift-4");
        assert_eq!(calendar_span(&state, &mut visual), CalendarSpan::Month);

        // Narrow window where the calendar pane and mini month are still shown.
        let width = crate::views::calendar_view::COMPACT_HEADER_WIDTH.max(800.);
        visual.simulate_resize(size(px(width), px(640.)));
        visual.run_until_parked();
        let tags = collect(&mut visual, None);
        let found = violations(
            &tags,
            rectangle(0., 0., width, 640.),
            &[
                CALENDAR,
                CALENDAR_HEADER_TAG,
                CALENDAR_PANE_TAG,
                MINI_MONTH_TAG,
            ],
        );
        assert!(
            found.is_empty(),
            "narrow month with week numbers: {found:#?}"
        );
        let month = visual
            .debug_bounds("shell/islands/calendar/month")
            .expect("month grid");
        assert!(
            month.size.width > px(0.) && month.origin.x + month.size.width <= px(width),
            "month grid out of bounds: {month:?}"
        );

        // Minimum window width with the toolbar date picker open.
        visual.simulate_resize(size(px(640.), px(480.)));
        visual.run_until_parked();
        click_control(&mut visual, "calendar-date-title");
        let tags = collect(&mut visual, None);
        let picker = visual
            .debug_bounds("shell/islands/calendar/date-picker")
            .expect("date picker");
        assert!(
            picker.size.width > px(0.) && picker.origin.x + picker.size.width <= px(640.),
            "date picker out of bounds: {picker:?}"
        );
        let found = violations(
            &tags,
            rectangle(0., 0., 640., 480.),
            &[CALENDAR, CALENDAR_HEADER_TAG],
        );
        assert!(
            found.is_empty(),
            "date picker with week numbers: {found:#?}"
        );
    }

    #[gpui_kit::test]
    fn opening_the_calendar_leaves_the_open_downloads_focused(cx: &mut TestAppContext) {
        let (handle, state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "escape");
        visual.dispatch_action(OpenChatsTab);
        visual.run_until_parked();
        open_downloads_popover(&mut visual, &state);
        let in_popover = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Popover"))
            })
        };
        assert!(in_popover(&mut visual), "the open list has the keys");
        visual.simulate_keystrokes("ctrl-4");
        visual.run_until_parked();
        assert!(in_popover(&mut visual));
    }

    #[gpui_kit::test]
    fn opening_the_calendar_leaves_the_search_field_focused(cx: &mut TestAppContext) {
        let (handle, _state) = mount(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        calendar_keys(&mut visual, "ctrl-e");
        calendar_keys(&mut visual, "ctrl-4");
        let in_field = visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            window
                .context_stack()
                .iter()
                .any(|context| context.contains("Input"))
        });
        assert!(in_field);
    }
}

#[test]
fn lines_are_solid() {
    let mut files = Vec::new();
    for root in source_roots() {
        source_files(&root, &mut files);
    }
    let violations: Vec<String> = files
        .iter()
        .filter(|file| !file.ends_with("layout_guard.rs"))
        .flat_map(|file| {
            let source = fs::read_to_string(file).expect("read source file");
            source
                .lines()
                .enumerate()
                .filter(|(_, line)| {
                    line.contains(".border_dashed(") || line.contains(".border_dotted(")
                })
                .map(|(index, line)| {
                    format!(
                        "{}:{}: lines are always solid: {}",
                        file.display(),
                        index + 1,
                        line.trim()
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

const STATE_RING_COLORS: &[&str] = &[
    "if focused",
    "if selected",
    "if speaking",
    "if current",
    "if open",
    "if state.failed",
];
const OUTLINE_ALLOWLIST: &[(&str, &str, &str)] = &[
    (
        "list_cursor.rs",
        "theme::accent()",
        "state signal (the row the keyboard is on), as in Teams",
    ),
    (
        "list_cursor.rs",
        "theme::text()",
        "state signal (the button the keyboard is on), not a resting outline",
    ),
    (
        "views/quick_view_pane.rs",
        "theme::accent()",
        "state signal (the row or button the keyboard is on), as in Teams",
    ),
    (
        "views/group_picture/grid.rs",
        "theme::text()",
        "state signal (the picture the keyboard is on), not a resting outline",
    ),
    (
        "views/shared_tab.rs",
        "theme::text()",
        "state signal (the filter the keyboard is on), not a resting outline",
    ),
    (
        "notify/ring_view.rs",
        "theme::green()",
        "state signal (pulsing ring around the caller while it rings), not a resting outline",
    ),
    (
        "views/message_row.rs",
        "theme::red_soft()",
        "state signal (the message mentions you), as in Teams",
    ),
    (
        "settings/mcp.rs",
        "theme::border_strong()",
        "outlined button, not a surface",
    ),
    (
        "settings_rows.rs",
        "theme::border_strong()",
        "outlined button, not a surface",
    ),
    (
        "views/card_widgets.rs",
        "border)",
        "message content drawn as Teams renders it",
    ),
    (
        "views/card_widgets.rs",
        "theme::border_strong()",
        "message content drawn as Teams renders it",
    ),
    ("views/shared_tab.rs", "theme::accent()", "input field"),
    ("views/card_input.rs", "if error.is_some()", "input field"),
    ("views/format_toolbar.rs", "if refused", "input field"),
    (
        "views/card_code_block.rs",
        "theme::code_header_border()",
        "message content drawn as Teams renders it",
    ),
    (
        "render/elements.rs",
        "theme::code_frame()",
        "message content drawn as Teams renders it",
    ),
    ("views/call_transcript.rs", "theme::border()", "input field"),
    (
        "views/conversation.rs",
        "theme::accent()",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    (
        "views/attachment_tray.rs",
        "theme::accent()",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    (
        "views/card_carousel.rs",
        "theme::border_strong()",
        "message content drawn as Teams renders it",
    ),
    (
        "views/card_table.rs",
        "grid_color",
        "message content drawn as Teams renders it",
    ),
    (
        "views/activity_panel.rs",
        "theme::surface()",
        "cutout ring in the background color, invisible against its surface",
    ),
    (
        "views/avatar.rs",
        "theme::surface()",
        "cutout ring in the background color, invisible against its surface",
    ),
    (
        "views/message_row.rs",
        "theme::border_strong()",
        "deleted message placeholder, Teams look",
    ),
    (
        "views/message_row.rs",
        "theme::red()",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    (
        "views/message_row.rs",
        "if row.delivery",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    (
        "views/new_meeting_dialog.rs",
        "theme::border()",
        "input field",
    ),
    (
        "views/forward_meeting_dialog.rs",
        "theme::border()",
        "input field",
    ),
    (
        "views/call_mini_window.rs",
        "theme::border_strong()",
        "self view over live video, needs an edge on any picture",
    ),
    ("views/transfer_picker.rs", "theme::border()", "input field"),
    (
        "views/call_notice.rs",
        "theme::border_strong()",
        "outlined button, not a surface",
    ),
    (
        "views/sidebar.rs",
        "theme::accent()",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    (
        "views/adaptive_card.rs",
        "container_border(layout.style)",
        "border the bot asked for",
    ),
    (
        "views/adaptive_card.rs",
        "theme::border()",
        "message content drawn as Teams renders it",
    ),
    (
        "views/adaptive_card.rs",
        "border)",
        "message content drawn as Teams renders it",
    ),
    (
        "views/hand_badge.rs",
        "theme::amber()",
        "state signal (raised hand), the yellow outline Teams draws around the tile",
    ),
    (
        "views/share_bar.rs",
        "theme::red()",
        "state signal (speaking, sharing, drag, drop, failed), not a resting outline",
    ),
    ("settings_controls.rs", "if invalid", "input field"),
];

fn outlines(source: &str) -> Vec<(usize, String)> {
    let pattern = Regex::new(r"\.border(_1\(\)|_2\(\)|\(px)").expect("pattern");
    pattern
        .find_iter(source)
        .map(|found| {
            let line_number = source[..found.start()].matches('\n').count() + 1;
            let after = &source[found.end()..];
            let color = after
                .find(".border_color(")
                .filter(|position| *position < 120)
                .map(|position| {
                    let start = &after[position + ".border_color(".len()..];
                    start
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .unwrap_or_default()
                        .to_owned()
                })
                .unwrap_or_default();
            (line_number, color)
        })
        .collect()
}

#[test]
fn outline_matcher_reads_the_border_color() {
    let source = "div()\n    .border_1()\n    .border_color(theme::amber())\n    .border_t_1()\n";
    assert_eq!(outlines(source), [(2, "theme::amber())".to_owned())]);
}

#[test]
fn surfaces_are_soft() {
    let mut matched_allowlist = HashSet::new();
    let mut violations = Vec::new();
    for root in source_roots() {
        let mut files = Vec::new();
        source_files(&root, &mut files);
        for file in files {
            let relative = file
                .strip_prefix(&root)
                .expect("inside src")
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "layout_guard.rs" {
                continue;
            }
            let source = fs::read_to_string(&file).expect("read source file");
            for (line_number, color) in outlines(&source) {
                if STATE_RING_COLORS
                    .iter()
                    .any(|prefix| color.starts_with(prefix))
                {
                    continue;
                }
                match OUTLINE_ALLOWLIST.iter().position(|(allowed_file, prefix, _)| {
                    *allowed_file == relative && color.starts_with(prefix)
                }) {
                    Some(position) => {
                        matched_allowlist.insert(position);
                    }
                    None => violations.push(format!(
                        "{relative}:{line_number}: hard outline on a surface, use a soft fill or shadow (border_color {color})"
                    )),
                }
            }
        }
    }
    let stale = OUTLINE_ALLOWLIST
        .iter()
        .enumerate()
        .filter(|(position, _)| !matched_allowlist.contains(position))
        .map(|(_, (file, prefix, _))| {
            format!("stale outline allowlist entry, remove it: {file} {prefix}")
        });
    let report: Vec<String> = violations.into_iter().chain(stale).collect();
    assert!(report.is_empty(), "{}", report.join("\n"));
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn chain_lines<'a>(lines: &[&'a str], index: usize) -> Vec<&'a str> {
    let indent = indentation(lines[index]);
    let belongs = |line: &&str| line.trim().is_empty() || indentation(line) >= indent;
    let start = lines[..index]
        .iter()
        .rposition(|line| !belongs(line))
        .map_or(0, |position| position + 1);
    let end = lines[index..]
        .iter()
        .position(|line| !belongs(line))
        .map_or(lines.len(), |position| index + position);
    lines[start..end]
        .iter()
        .filter(|line| indentation(line) == indent)
        .copied()
        .collect()
}

fn shrinking_rows(row_height: &Regex, source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    (0..lines.len())
        .filter(|&index| row_height.is_match(lines[index]))
        .filter(|&index| {
            !chain_lines(&lines, index).iter().any(|line| {
                let line = line.trim();
                line.starts_with(".flex_none()") || line.starts_with(".flex_shrink_0()")
            })
        })
        .map(|index| index + 1)
        .collect()
}

fn row_height_pattern() -> Regex {
    Regex::new(r"^\s*\.h\(px\(((\w+_)?(ROW|ENTRY)_HEIGHT|row_height)\)\)").expect("pattern")
}

#[test]
fn matcher_finds_rows_without_flex_none() {
    let source = "fn rows() {\n    h_flex()\n        .h(px(ROW_HEIGHT))\n        .child(\n            div()\n                .flex_none(),\n        );\n    div()\n        .id(1)\n        .h(px(OWN_ROW_HEIGHT))\n        .flex_none();\n}\n";
    assert_eq!(shrinking_rows(&row_height_pattern(), source), [3]);
}

#[test]
fn fixed_height_rows_never_shrink() {
    let row_height = row_height_pattern();
    let mut files = Vec::new();
    for root in source_roots() {
        source_files(&root, &mut files);
    }
    let violations: Vec<String> = files
        .iter()
        .filter(|file| !file.ends_with("layout_guard.rs"))
        .flat_map(|file| {
            let source = fs::read_to_string(file).expect("read source file");
            shrinking_rows(&row_height, &source)
                .into_iter()
                .map(|line| format!("{}:{line}", file.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        violations.is_empty(),
        "a fixed-height row needs .flex_none(), or a max_h scroll list shrinks it to its content: {violations:?}"
    );
}

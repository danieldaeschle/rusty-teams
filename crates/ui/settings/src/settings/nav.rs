use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::settings_section::SettingsSection;
use crate::theme;
use crate::views::widgets::icon;

pub const TEAMS_GROUP: [SettingsSection; 11] = [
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
];
pub const RUSTY_GROUP: [SettingsSection; 2] = [SettingsSection::Agents, SettingsSection::Mcp];
const ITEM_MIN_HEIGHT: f32 = 32.;
const ITEM_PADDING_Y: f32 = 6.;
const ITEM_LINE_HEIGHT: f32 = 20.;
const ITEM_GAP: f32 = 2.;
const ITEM_RADIUS: f32 = 6.;
const ITEM_ICON: f32 = 16.;
const NAV_PADDING_X: f32 = 12.;

const CALENDAR_VIEW_TERMS: [&str; 9] = [
    "settings.calendar.default_view",
    "settings.calendar.work_days",
    "settings.calendar.work_hours",
    "settings.calendar.time_scale",
    "settings.calendar.weekend",
    "settings.calendar.secondary_time_zone",
    "settings.calendar.show_secondary_time_zone",
    "settings.calendar.show_week_numbers",
    "settings.calendar.open_expanded",
];

const CALENDAR_ACCOUNTS_TERMS: [&str; 12] = [
    "settings.calendar.google_title",
    "settings.calendar.google_client_id",
    "settings.calendar.google_client_secret",
    "settings.calendar.google_client_guide_1",
    "settings.calendar.connect_button",
    "settings.calendar.caldav_title",
    "settings.calendar.caldav_connect",
    "settings.calendar.ics_title",
    "settings.calendar.ics_connect",
    "settings.calendar.section_home",
    "settings.calendar.section_write",
    "settings.calendar.outlook_mailbox",
];

fn search_terms(section: SettingsSection) -> Vec<String> {
    match section {
        SettingsSection::General => vec![
            tr("settings.general.auto_start"),
            tr("settings.general.open_in_background"),
            tr("settings.general.reopen_last_view"),
            tr("settings.general.show_in_tray"),
            tr("settings.general.close_to_tray"),
            tr("settings.general.confirm_quit_in_call"),
            tr("settings.general.away_after"),
            tr("settings.general.external_browser"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tr("settings.general.sign_in_browser"),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tr("settings.general.sign_in_user_agent"),
            #[cfg(windows)]
            tr("settings.general.teams_links"),
            tr("settings.general.up_arrow"),
            tr("settings.general.spellcheck"),
            tr("settings.general.spellcheck_languages"),
            tr("settings.general.translation_title"),
            tr("settings.general.translate_into"),
            tr("settings.general.behavior_title"),
            tr("settings.general.never_translate"),
            tr("settings.general.out_of_office"),
            tr("install.auto_updates"),
            tr("install.nightly_updates"),
        ],
        SettingsSection::Accounts => {
            vec![tr("status_menu.add_account"), tr("status_menu.sign_out")]
        }
        SettingsSection::Privacy => vec![
            tr("settings.privacy.manage_vips"),
            tr("settings.chats.read_receipts"),
            tr("settings.privacy.in_reports"),
            tr("settings.privacy.location"),
            tr("settings.caption.blocked_contacts"),
        ],
        SettingsSection::Notifications => vec![
            tr("settings.notifications.weekly_pause"),
            tr("settings.notifications.missed_activity_emails"),
            tr("settings.notifications.chat_messages"),
            tr("settings.notifications.personal_mentions"),
            tr("settings.notifications.everyone_mentions"),
            tr("settings.notifications.accepted_meetings"),
            tr("settings.notifications.open_meetings"),
            tr("settings.notifications.likes_reactions"),
            tr("settings.notifications.teams_channels"),
            tr("settings.notifications.team_mentions"),
            tr("settings.notifications.channel_mentions"),
            tr("settings.notifications.show_preview"),
            #[cfg(target_os = "linux")]
            tr("settings.notifications.use_teams_sound"),
            tr("settings.notifications.notification_sound"),
            tr("settings.notifications.urgent_sound"),
            tr("settings.notifications.position"),
            tr("settings.notifications.stay"),
            tr("settings.notifications.size"),
            tr("settings.notifications.turn_off_all"),
            tr("settings.notifications.in_app_only"),
            tr("settings.notifications.system_notifications"),
            tr("settings.notifications.unread_badge"),
            tr("settings.notifications.flash_taskbar"),
            tr("settings.notifications.hide_in_calls"),
            tr("settings.notifications.send_test"),
        ],
        SettingsSection::Appearance => vec![
            tr("settings.appearance.language.title"),
            tr("settings.appearance.region.title"),
            tr("settings.appearance.clock.title"),
            tr("settings.appearance.first_day.title"),
            tr("settings.appearance.theme"),
            tr("settings.appearance.font"),
            tr("settings.appearance.color_scheme"),
            tr("settings.appearance.sign_language"),
            tr("settings.appearance.interpreters"),
        ],
        SettingsSection::Files => vec![
            tr("settings.files.office"),
            tr("settings.general.ask_where_to_save"),
        ],
        SettingsSection::Chats => vec![
            tr("settings.chats.viewing_chats_channels"),
            tr("settings.chats.combined"),
            tr("settings.chats.separate"),
            tr("settings.chats.customize_view"),
            tr("settings.chats.density"),
            tr("settings.chats.channel_posts"),
            tr("settings.chats.status_icons"),
            tr("settings.chats.message_actions"),
            tr("sidebar.show_message_previews"),
            tr("settings.chats.meeting_section"),
            tr("settings.chats.muted_section"),
            tr("settings.chats.enter_to"),
            tr("conversation.suggested_replies"),
            tr("settings.chats.markdown"),
        ],
        SettingsSection::Calls => vec![
            tr("settings.calls.ringtones"),
            tr("settings.calls.second_call"),
            tr("settings.calls.second_call_busy"),
            tr("settings.calls.second_call_redirect"),
            tr("settings.calls.identify_me_in_captions"),
            tr("settings.calls.identify_me_in_captions_detail"),
        ],
        SettingsSection::Calendar => CALENDAR_VIEW_TERMS.iter().map(|key| tr(key)).collect(),
        SettingsSection::CalendarAccounts => {
            CALENDAR_ACCOUNTS_TERMS.iter().map(|key| tr(key)).collect()
        }
        SettingsSection::Devices => vec![
            tr("calls.prejoin.speaker"),
            tr("calls.prejoin.microphone"),
            tr("settings.devices.second_ringer"),
            tr("settings.devices.auto_gain"),
            tr("settings.devices.noise_suppression"),
            tr("settings.devices.incoming_noise"),
            tr("calls.chrome.music_mode"),
            tr("calls.prejoin.camera"),
            tr("calls.prejoin.background"),
            tr("calls.chrome.soft_focus"),
            tr("settings.devices.soft_focus_strength"),
            tr("calls.chrome.adjust_brightness"),
            tr("calls.chrome.mirror_video"),
            tr("settings.devices.auto_framing"),
            tr("settings.devices.green_screen"),
            tr("status_menu.test_call"),
            tr("settings.devices.report"),
        ]
        .into_iter()
        .chain(cfg!(windows).then(|| tr("settings.devices.headset_buttons")))
        .collect(),
        SettingsSection::Agents => vec!["Claude".to_owned(), tr("settings.nav.agent_runs")],
        SettingsSection::Mcp => vec![
            "Model Context Protocol".to_owned(),
            tr("settings.mcp.conversation_access"),
            tr("settings.mcp.server"),
            tr("settings.mcp.port"),
            tr("settings.mcp.token"),
            tr("settings.mcp.chats"),
            tr("settings.mcp.channels"),
            tr("settings.mcp.write"),
            tr("settings.mcp.review"),
            tr("settings.mcp.local_attachments"),
            tr("settings.mcp.allowed_folders"),
            tr("settings.mcp.organize"),
            tr("settings.mcp.manage"),
            tr("settings.mcp.status"),
            tr("settings.mcp.calls"),
            tr("settings.mcp.runs"),
            tr("settings.mcp.app_settings"),
            tr("settings.mcp.calendar"),
            tr("settings.mcp.meetings"),
            tr("settings.mcp.transcripts"),
        ],
        SettingsSection::Help => vec![
            tr("settings.help.create_bundle"),
            tr("settings.help.open_issue"),
            "GitHub".to_owned(),
            "diagnostics".to_owned(),
            "support".to_owned(),
        ],
        SettingsSection::About => vec![tr("settings.help.version"), tr("settings.about.build")],
    }
}

pub fn matches(section: SettingsSection, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || std::iter::once(label(section))
            .chain(search_terms(section))
            .any(|text| text.to_lowercase().contains(&query))
}

pub fn first_match(query: &str, agents_available: bool) -> Option<SettingsSection> {
    TEAMS_GROUP
        .into_iter()
        .chain(RUSTY_GROUP)
        .chain([SettingsSection::Help, SettingsSection::About])
        .filter(|section| agents_available || *section != SettingsSection::Agents)
        .find(|section| matches(*section, query))
}

pub fn label(section: SettingsSection) -> String {
    match section {
        SettingsSection::General => tr("settings.nav.general"),
        SettingsSection::Accounts => tr("settings.nav.accounts"),
        SettingsSection::Privacy => tr("settings.nav.privacy"),
        SettingsSection::Notifications => tr("settings.nav.notifications"),
        SettingsSection::Appearance => tr("settings.nav.appearance"),
        SettingsSection::Chats => tr("settings.nav.chats"),
        SettingsSection::Files => tr("settings.nav.files"),
        SettingsSection::Calls => tr("settings.nav.calls"),
        SettingsSection::Calendar => tr("settings.nav.calendar"),
        SettingsSection::CalendarAccounts => tr("settings.nav.calendar_accounts"),
        SettingsSection::Devices => tr("settings.nav.devices"),
        SettingsSection::Agents => tr("settings.nav.agents"),
        SettingsSection::Mcp => tr("settings.nav.mcp"),
        SettingsSection::Help => tr("settings.nav.help"),
        SettingsSection::About => tr("settings.nav.about"),
    }
}

fn icon_name(section: SettingsSection) -> IconName {
    match section {
        SettingsSection::General => IconName::SlidersHorizontal,
        SettingsSection::Accounts => IconName::Building2,
        SettingsSection::Privacy => IconName::Shield,
        SettingsSection::Notifications => IconName::Bell,
        SettingsSection::Appearance => IconName::Palette,
        SettingsSection::Chats => IconName::MessageSquare,
        SettingsSection::Files => IconName::File,
        SettingsSection::Calls => IconName::Phone,
        SettingsSection::Calendar => IconName::Calendar,
        SettingsSection::CalendarAccounts => IconName::Calendar,
        SettingsSection::Devices => IconName::Headphones,
        SettingsSection::Agents => IconName::Bot,
        SettingsSection::Mcp => IconName::Plug,
        SettingsSection::Help => IconName::BookOpen,
        SettingsSection::About => IconName::Info,
    }
}

pub fn item_selector(section: SettingsSection) -> String {
    format!("settings/nav/item/{}", element_id(section))
}

pub fn label_selector(section: SettingsSection) -> String {
    format!("{}/label", item_selector(section))
}

fn element_id(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::General => "settings-nav-general",
        SettingsSection::Accounts => "settings-nav-accounts",
        SettingsSection::Privacy => "settings-nav-privacy",
        SettingsSection::Notifications => "settings-nav-notifications",
        SettingsSection::Appearance => "settings-nav-appearance",
        SettingsSection::Chats => "settings-nav-chats",
        SettingsSection::Files => "settings-nav-files",
        SettingsSection::Calls => "settings-nav-calls",
        SettingsSection::Calendar => "settings-nav-calendar",
        SettingsSection::CalendarAccounts => "settings-nav-calendar-accounts",
        SettingsSection::Devices => "settings-nav-devices",
        SettingsSection::Agents => "settings-nav-agents",
        SettingsSection::Mcp => "settings-nav-mcp",
        SettingsSection::Help => "settings-nav-help",
        SettingsSection::About => "settings-nav-about",
    }
}

pub struct NavLayout {
    pub width: f32,
    pub padding_y: f32,
}

pub struct NavSearch<'a> {
    pub input: AnyElement,
    pub query: &'a str,
}

pub fn render_nav(
    active: SettingsSection,
    agents_available: bool,
    layout: NavLayout,
    search: NavSearch<'_>,
    on_select: impl Fn(SettingsSection, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let item = |section: SettingsSection| nav_item(section, section == active, on_select.clone());
    let query = search.query;
    let teams: Vec<Stateful<Div>> = TEAMS_GROUP
        .into_iter()
        .filter(|section| matches(*section, query))
        .map(item)
        .collect();
    let rusty: Vec<Stateful<Div>> = RUSTY_GROUP
        .into_iter()
        .filter(|section| agents_available || *section != SettingsSection::Agents)
        .filter(|section| matches(*section, query))
        .map(item)
        .collect();
    let help_shown = matches(SettingsSection::Help, query);
    let about_shown = matches(SettingsSection::About, query);
    let nothing_found = teams.is_empty() && rusty.is_empty() && !help_shown && !about_shown;
    let group = |items: Vec<Stateful<Div>>| {
        v_flex()
            .w_full()
            .px(px(NAV_PADDING_X))
            .gap(px(ITEM_GAP))
            .children(items)
    };
    v_flex()
        .debug_selector(|| "settings/nav".into())
        .w(px(layout.width))
        .h_full()
        .flex_none()
        .pt(px(layout.padding_y))
        .pb(px(NAV_PADDING_X))
        .gap(px(ITEM_GAP))
        .rounded_l(px(super::dialog::PANEL_RADIUS))
        .bg(theme::surface_raised())
        .child(
            div()
                .mx(px(2. * NAV_PADDING_X))
                .mb(px(18.))
                .text_size(theme::text_title())
                .line_height(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(tr("common.settings")),
        )
        .child(
            div()
                .debug_selector(|| "settings/nav/search".into())
                .w_full()
                .px(px(NAV_PADDING_X))
                .pb(px(10.))
                .child(search.input),
        )
        .child(
            v_flex()
                .id("settings-sections")
                .role(Role::TabList)
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .gap(px(ITEM_GAP))
                .child(
                    v_flex()
                        .id("settings-nav-groups")
                        .w_full()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .gap(px(ITEM_GAP))
                        .child(group(teams))
                        .when(nothing_found, |groups| {
                            groups.child(
                                div()
                                    .px(px(2. * NAV_PADDING_X))
                                    .py(px(ITEM_PADDING_Y))
                                    .text_size(theme::text_label())
                                    .text_color(theme::text_muted())
                                    .child(read_news(
                                        "settings-nav-no-results",
                                        tr("settings.search.no_results"),
                                    )),
                            )
                        })
                        .when(!rusty.is_empty(), |groups| {
                            groups
                                .child(
                                    // No debug_selector: scroll content bounds are unclipped, so a
                                    // tagged divider under settings/nav false-overlaps sticky About.
                                    div()
                                        .w_full()
                                        .h(px(1.))
                                        .flex_none()
                                        .mt(px(10.))
                                        .bg(theme::border_strong()),
                                )
                                .child(
                                    div()
                                        .px(px(2. * NAV_PADDING_X))
                                        .pt(px(12.))
                                        .pb(px(6.))
                                        .text_size(theme::text_small())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::text_muted())
                                        .child(read_text("settings-nav-own", "RUSTY TEAMS")),
                                )
                                .child(group(rusty))
                        }),
                )
                .when(help_shown || about_shown, |nav| {
                    nav.child(
                        v_flex()
                            .w_full()
                            .flex_none()
                            .px(px(NAV_PADDING_X))
                            .pt(px(6.))
                            .gap(px(ITEM_GAP))
                            .when(help_shown, |footer| {
                                footer.child(
                                    item(SettingsSection::Help)
                                        .debug_selector(|| "settings/nav/help".into()),
                                )
                            })
                            .when(about_shown, |footer| {
                                footer.child(
                                    item(SettingsSection::About)
                                        .debug_selector(|| "settings/nav/about".into()),
                                )
                            }),
                    )
                }),
        )
}

fn nav_item(
    section: SettingsSection,
    active: bool,
    on_select: impl Fn(SettingsSection, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label_text = label(section);
    h_flex()
        .id(element_id(section))
        .role(Role::Tab)
        .aria_label(label_text.clone())
        .aria_selected(active)
        .debug_selector(move || item_selector(section))
        .w_full()
        .min_h(px(ITEM_MIN_HEIGHT))
        .flex_none()
        .px(px(12.))
        .py(px(ITEM_PADDING_Y))
        .gap(px(12.))
        .items_center()
        .rounded(px(ITEM_RADIUS))
        .cursor_pointer()
        .text_size(theme::text_body())
        .line_height(px(ITEM_LINE_HEIGHT))
        .when(active, |item| {
            item.bg(theme::popup_hover()).text_color(theme::text())
        })
        .when(!active, |item| {
            item.text_color(theme::text_strong())
                .hover(|item| item.bg(theme::popup()))
        })
        .child(icon(
            icon_name(section),
            ITEM_ICON,
            if active {
                theme::accent_text()
            } else {
                theme::text_muted()
            },
        ))
        .child(
            div()
                .debug_selector(move || label_selector(section))
                .flex_1()
                .min_w_0()
                .child(label_text),
        )
        .on_press(move |_, window, cx| on_select(section, window, cx))
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::apply_locale;

    use super::{SettingsSection, first_match, label, matches, search_terms};

    #[test]
    fn search_finds_sections_by_name_and_by_setting() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        assert!(matches(SettingsSection::Privacy, "read receipts"));
        assert!(matches(SettingsSection::General, "quitting during a call"));
        assert!(matches(SettingsSection::General, "nightly"));
        assert!(matches(SettingsSection::Devices, "MICRO"));
        assert!(matches(SettingsSection::General, "away"));
        assert!(matches(SettingsSection::Calls, "calls"));
        assert!(matches(SettingsSection::Calls, "captions"));
        assert!(matches(SettingsSection::Calls, "hide your name"));
        assert!(matches(SettingsSection::Notifications, "weekly pause"));
        for query in [
            "Team @mentions",
            "Channel @mentions",
            "Personal @mentions",
            "Everyone in chat @mentions",
        ] {
            assert_eq!(
                first_match(query, true),
                Some(SettingsSection::Notifications),
                "{query}",
            );
        }
        assert!(matches(SettingsSection::Calendar, "full view"));
        assert!(matches(SettingsSection::Appearance, "Language"));
        assert!(matches(SettingsSection::General, "Language"));
        assert_eq!(
            matches(SettingsSection::General, "session browser"),
            cfg!(any(target_os = "linux", target_os = "macos"))
        );
        assert!(matches(SettingsSection::General, "translation"));
        assert!(matches(SettingsSection::Notifications, "@mentions"));
        assert!(matches(SettingsSection::Chats, "channel posts"));
        assert!(matches(SettingsSection::Devices, "auto framing"));
        assert!(matches(SettingsSection::Mcp, "transcripts"));
        assert!(matches(SettingsSection::Mcp, "conversation access"));
        assert!(!matches(SettingsSection::Appearance, "receipts"));
        assert!(matches(SettingsSection::Appearance, "  "));
        assert_eq!(first_match("noise", true), Some(SettingsSection::Devices));
        assert_eq!(first_match("claude", false), None);
        assert_eq!(first_match("xyz", true), None);
    }

    fn search_term_keys(section: SettingsSection) -> &'static [&'static str] {
        match section {
            SettingsSection::General => &[
                "settings.general.auto_start",
                "settings.general.open_in_background",
                "settings.general.reopen_last_view",
                "settings.general.show_in_tray",
                "settings.general.close_to_tray",
                "settings.general.confirm_quit_in_call",
                "settings.general.away_after",
                "settings.general.sign_in_browser",
                "settings.general.sign_in_user_agent",
                "settings.general.up_arrow",
                "settings.general.translation_title",
                "settings.general.translate_into",
                "settings.general.behavior_title",
                "settings.general.never_translate",
                "settings.general.out_of_office",
                "install.auto_updates",
                "install.nightly_updates",
            ],
            SettingsSection::Notifications => &[
                "settings.notifications.weekly_pause",
                "settings.notifications.missed_activity_emails",
                "settings.notifications.chat_messages",
                "settings.notifications.personal_mentions",
                "settings.notifications.everyone_mentions",
                "settings.notifications.accepted_meetings",
                "settings.notifications.open_meetings",
                "settings.notifications.likes_reactions",
                "settings.notifications.teams_channels",
                "settings.notifications.team_mentions",
                "settings.notifications.channel_mentions",
                "settings.notifications.show_preview",
                #[cfg(target_os = "linux")]
                "settings.notifications.use_teams_sound",
                "settings.notifications.notification_sound",
                "settings.notifications.urgent_sound",
                "settings.notifications.position",
                "settings.notifications.stay",
                "settings.notifications.size",
                "settings.notifications.turn_off_all",
                "settings.notifications.in_app_only",
                "settings.notifications.system_notifications",
                "settings.notifications.unread_badge",
                "settings.notifications.flash_taskbar",
                "settings.notifications.hide_in_calls",
                "settings.notifications.send_test",
            ],
            SettingsSection::Appearance => &[
                "settings.appearance.language.title",
                "settings.appearance.theme",
                "settings.appearance.color_scheme",
                "settings.appearance.sign_language",
            ],
            SettingsSection::Files => &[
                "settings.files.office",
                "settings.general.ask_where_to_save",
            ],
            SettingsSection::Privacy => &[
                "settings.privacy.manage_vips",
                "settings.chats.read_receipts",
                "settings.privacy.in_reports",
                "settings.privacy.location",
                "settings.caption.blocked_contacts",
            ],
            SettingsSection::Chats => &[
                "settings.chats.density",
                "settings.chats.channel_posts",
                "settings.chats.status_icons",
                "settings.chats.message_actions",
                "sidebar.show_message_previews",
                "settings.chats.meeting_section",
                "settings.chats.muted_section",
                "settings.chats.enter_to",
                "conversation.suggested_replies",
                "settings.chats.markdown",
            ],
            SettingsSection::Devices => &[
                "settings.devices.auto_gain",
                "settings.devices.noise_suppression",
                "settings.devices.incoming_noise",
                "calls.chrome.music_mode",
            ],
            SettingsSection::Calendar => &super::CALENDAR_VIEW_TERMS,
            SettingsSection::CalendarAccounts => &super::CALENDAR_ACCOUNTS_TERMS,
            SettingsSection::Mcp => &[
                "settings.mcp.server",
                "settings.mcp.port",
                "settings.mcp.token",
                "settings.mcp.chats",
                "settings.mcp.channels",
                "settings.mcp.write",
                "settings.mcp.review",
                "settings.mcp.local_attachments",
                "settings.mcp.allowed_folders",
                "settings.mcp.organize",
                "settings.mcp.manage",
                "settings.mcp.status",
                "settings.mcp.calls",
                "settings.mcp.runs",
                "settings.mcp.app_settings",
                "settings.mcp.calendar",
                "settings.mcp.meetings",
                "settings.mcp.transcripts",
            ],
            _ => &[],
        }
    }

    #[test]
    fn every_search_term_names_a_setting_on_its_page() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let calendar_accounts_source = concat!(
            include_str!("calendar.rs"),
            "\n",
            include_str!("caldav_form.rs"),
            "\n",
            include_str!("google_client_form.rs"),
        );
        let general_source = concat!(
            include_str!("general.rs"),
            "\n",
            include_str!("sign_in_browser_form.rs"),
        );
        let privacy_source = concat!(
            include_str!("privacy.rs"),
            "\n",
            include_str!("people_list.rs"),
            "\n",
            include_str!("blocked_contacts.rs"),
        );
        let pages = [
            (SettingsSection::General, general_source),
            (
                SettingsSection::Notifications,
                include_str!("notifications.rs"),
            ),
            (SettingsSection::Appearance, include_str!("appearance.rs")),
            (SettingsSection::Files, include_str!("files.rs")),
            (SettingsSection::Privacy, privacy_source),
            (SettingsSection::Chats, include_str!("chats.rs")),
            (SettingsSection::Devices, include_str!("devices.rs")),
            (SettingsSection::Calendar, include_str!("calendar.rs")),
            (SettingsSection::CalendarAccounts, calendar_accounts_source),
            (SettingsSection::Mcp, include_str!("mcp.rs")),
        ];
        for (section, source) in pages {
            for key in search_term_keys(section) {
                assert!(
                    source.contains(key),
                    "{key} is not wired on {}",
                    label(section)
                );
            }
            let translated: Vec<String> = search_term_keys(section)
                .iter()
                .map(|key| crate::i18n::tr(key))
                .collect();
            let check_literals =
                search_term_keys(section).is_empty() || section == SettingsSection::Devices;
            if check_literals {
                for term in search_terms(section)
                    .into_iter()
                    .filter(|term| !translated.contains(term))
                {
                    // A page may write the text itself or take it from the catalog.
                    let in_catalog = source
                        .split('"')
                        .skip(1)
                        .step_by(2)
                        .any(|key| key.contains('.') && crate::i18n::tr(key) == term);
                    assert!(
                        source.contains(&term) || in_catalog,
                        "{term} is not on {}",
                        label(section)
                    );
                }
            }
        }
    }
}

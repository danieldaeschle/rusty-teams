use std::collections::{HashMap, HashSet};
use std::time::Duration;

use app_ui_kit::spoken::{
    SpokenControl as _, announcement, joined, read_heading, read_news, read_text,
};
use app_ui_kit::suggestions::{SuggestionList, Suggestions as _};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Align, POPUP_PRIORITY, Placement, Positioner};
use gpui_kit::component::ElementExt as _;
use gpui_kit::component::{
    h_flex,
    input::{Backspace, Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::ChatRecord;
use teams_core::substrate_search::{SearchPerson, SearchSession};
use teams_core::{MentionCandidate, PersonCandidate};

use super::avatar::person_avatar;
use super::switcher::clamp_highlight;
use super::widgets::icon;
use crate::active_locale::localized_input;
use crate::app_state::AppState;
use crate::data::{Directory, Person, is_one_on_one, other_members};
use crate::i18n::{tr, tr_with};
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};

/// A screen reader reads what is said after it was told about it.
const CHANGE_KEPT: Duration = Duration::from_secs(5);
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const SUGGESTED_LIMIT: usize = 6;
const RESULT_LIMIT: usize = 8;
const POPUP_WIDTH: f32 = 300.;
const POPUP_ROW_HEIGHT: f32 = 44.;
const FLOATING_LIST_MAX_HEIGHT: f32 = 264.;
pub const PEOPLE_FIELD_TAG: &str = "people-field";
pub const PEOPLE_POPUP_TAG: &str = "people-field/results";
const CHIP_NAME_MAX_WIDTH: f32 = 180.;
/// Side of the button that removes a picked person.
pub const CHIP_REMOVE_SIZE: f32 = 18.;
const FIELD_MIN_HEIGHT: f32 = 36.;
const FIELD_PADDING: f32 = 8.;
/// Below this width the input wraps under "To:" and the chips.
pub const INPUT_MIN_WIDTH: f32 = 160.;
const EMPTY_ICON_SIZE: f32 = 72.;
/// Prefix of a meeting invite that is only an email address, not a directory user.
const EMAIL_INVITE_PREFIX: &str = "email:";
const BOT_PREFIX: &str = "28:";

/// The search did not work, so it says nothing about who exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchFailed;

pub type FoundPeople = Result<Vec<Pick>, SearchFailed>;

/// The people of the organization that `query` finds.
pub fn find_people(app: &Entity<AppState>, query: &str, cx: &App) -> Task<FoundPeople> {
    let state = app.read(cx);
    if state.mode.demo {
        return Task::ready(Ok(crate::demo::mention_candidates("", query, None)
            .into_iter()
            .filter_map(pick_from_candidate)
            .collect()));
    }
    let query = query.to_owned();
    let Some(engine) = state.engine.clone() else {
        let Some(session) = state.personal_session.clone() else {
            return Task::ready(Err(SearchFailed));
        };
        let receiver = runtime::spawn(async move {
            let people = chatsvc::personal::search_people(&session, &query).await;
            let people = people.map_err(|_| SearchFailed)?;
            Ok(people.into_iter().map(pick_from_personal).collect())
        });
        return cx.background_spawn(async move { receiver.await.unwrap_or(Err(SearchFailed)) });
    };
    let receiver = runtime::spawn(async move {
        let users = (engine.search_people(&query).await).map_err(|_| SearchFailed)?;
        let people = users
            .into_iter()
            .filter_map(|user| {
                let organization = engine.known_organization(&user.id);
                pick_from_user(user, organization)
            })
            .collect();
        Ok(people)
    });
    cx.background_spawn(async move { receiver.await.unwrap_or(Err(SearchFailed)) })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub user_id: String,
    pub name: String,
    pub mail: Option<String>,
    /// Other addresses that identify this person, such as a UPN that differs from mail.
    pub aliases: Vec<String>,
    pub organization: Option<String>,
}

/// Debug selector of a picked person's chip.
pub fn chip_selector(index: usize) -> String {
    format!("people-field/chip/{index}")
}

/// Debug selector of the button that removes a picked person.
pub fn chip_remove_selector(index: usize) -> String {
    format!("{}/remove", chip_selector(index))
}

/// A line in place of, or below, the people that were found.
fn note(text: String, color: Hsla) -> impl IntoElement {
    read_news("new-chat-note", text)
        .debug_selector(|| "people-note".into())
        .px(px(6.))
        .py(px(8.))
        .text_size(theme::text_small())
        .text_color(color)
}

pub(super) fn search_failed_note() -> impl IntoElement {
    note(tr("new_chat.search_failed"), theme::red_soft())
}

/// A suggestion list under `field`, as wide as it, on top of the dialog. It moves above the
/// field or up along it where the window has no room below.
pub(super) fn floating_list(
    field: Bounds<Pixels>,
    list: impl IntoElement + Styled + 'static,
) -> impl IntoElement {
    deferred(
        Positioner::side(field)
            .placement(Placement::Bottom)
            .align(Align::Start)
            .offset(px(4.))
            .margin(px(8.))
            .child(list.mt_0().w(field.size.width)),
    )
    .with_priority(POPUP_PRIORITY)
}

/// How a people field lays out in a window narrower than `below_window_width`, where
/// its column is narrower. "To:" and the first chip then share a line: a chip wider than
/// the rest of the line is cut short there.
#[derive(Debug, Clone, Copy)]
pub struct NarrowField {
    pub below_window_width: f32,
    /// The input's minimum width before anyone is picked.
    pub empty_input_min_width: f32,
    /// The input's minimum width beside a picked person.
    pub input_min_width: f32,
}

pub enum NewChatEvent {
    Changed,
    FocusComposer,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnterAction {
    Add,
    Advance,
    Nothing,
}

fn enter_action(query_is_empty: bool, chip_count: usize, has_highlighted: bool) -> EnterAction {
    match (query_is_empty, chip_count, has_highlighted) {
        (true, 1.., _) => EnterAction::Advance,
        (_, _, true) => EnterAction::Add,
        _ => EnterAction::Nothing,
    }
}

/// Someone in the chats, not copied: a large account has thousands of them, and a list shows a few.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KnownPerson<'a> {
    user_id: &'a str,
    name: &'a str,
}

impl KnownPerson<'_> {
    /// `lowercase` is part of the name, in any case.
    fn is_named(&self, lowercase: &str) -> bool {
        self.name.to_lowercase().contains(lowercase)
    }
}

/// Everyone in the chats once, latest chat first, with the name from that chat.
fn known_people<'a>(
    chats: &'a [ChatRecord],
    me: Option<&'a Person>,
    one_on_one_only: bool,
) -> impl Iterator<Item = KnownPerson<'a>> {
    let mut ordered: Vec<&ChatRecord> = chats
        .iter()
        .filter(|chat| !one_on_one_only || is_one_on_one(chat))
        .collect();
    ordered.sort_by_key(|chat| std::cmp::Reverse(chat.last_message_at));
    let mut seen = HashSet::new();
    ordered
        .into_iter()
        .flat_map(move |chat| other_members(chat, me))
        .filter_map(move |member| {
            let user_id = member.user_id.as_deref()?;
            let name = member.display_name.as_str();
            seen.insert(user_id)
                .then_some(KnownPerson { user_id, name })
        })
}

fn pick_from_known(known: KnownPerson<'_>) -> Pick {
    Pick {
        user_id: known.user_id.to_owned(),
        name: known.name.to_owned(),
        mail: None,
        aliases: Vec::new(),
        organization: None,
    }
}

fn not_chosen(pick: &Pick, me: Option<&Person>, chosen: &[Pick]) -> bool {
    me.is_none_or(|me| me.user_id != pick.user_id)
        && chosen.iter().all(|chip| chip.user_id != pick.user_id)
}

fn is_offered(user_id: &str, excluded: &[String], bots: bool) -> bool {
    !excluded.iter().any(|id| id == user_id) && (bots || !user_id.starts_with(BOT_PREFIX))
}

fn without_excluded(picks: Vec<Pick>, excluded: &[String], bots: bool) -> Vec<Pick> {
    picks
        .into_iter()
        .filter(|pick| is_offered(&pick.user_id, excluded, bots))
        .collect()
}

pub fn suggested_people(
    chats: &[ChatRecord],
    me: Option<&Person>,
    chosen: &[Pick],
    limit: usize,
) -> Vec<Pick> {
    known_people(chats, me, true)
        .map(pick_from_known)
        .filter(|pick| not_chosen(pick, me, chosen))
        .take(limit)
        .collect()
}

fn needle_of(query: &str) -> String {
    query.trim().to_lowercase()
}

fn matches_needle(pick: &Pick, needle: &str) -> bool {
    pick.name.to_lowercase().contains(needle)
        || pick
            .mail
            .as_ref()
            .is_some_and(|mail| mail.to_lowercase().contains(needle))
        || pick
            .aliases
            .iter()
            .any(|alias| alias.to_lowercase().contains(needle))
}

pub fn search_results(
    known: impl IntoIterator<Item = Pick>,
    remote: Vec<Pick>,
    query: &str,
    me: Option<&Person>,
    chosen: &[Pick],
    limit: usize,
) -> Vec<Pick> {
    let needle = needle_of(query);
    let mut seen = HashSet::new();
    known
        .into_iter()
        .filter(|pick| matches_needle(pick, &needle))
        .chain(remote)
        .filter(|pick| not_chosen(pick, me, chosen) && seen.insert(pick.user_id.clone()))
        .take(limit)
        .collect()
}

pub fn composer_placeholder(chips: &[Pick], group_name: &str) -> String {
    match chips {
        [chip] => tr_with("composer.message_to", &[("name", chip.name.as_str())]),
        [_, _, ..] if !group_name.trim().is_empty() => {
            tr_with("composer.message_to", &[("name", group_name.trim())])
        }
        _ => tr("composer.placeholder"),
    }
}

fn pick_detail(pick: &Pick) -> String {
    if is_email_invite(pick) {
        return String::new();
    }
    match (&pick.mail, pick.organization.as_deref()) {
        (Some(mail), Some(organization)) if !organization.is_empty() => {
            format!("{mail} · {organization}")
        }
        (Some(mail), _) => mail.clone(),
        (None, Some(organization)) if !organization.is_empty() => organization.to_owned(),
        _ => String::new(),
    }
}

fn is_email_invite(pick: &Pick) -> bool {
    pick.user_id.starts_with(EMAIL_INVITE_PREFIX)
}

fn result_title(pick: &Pick) -> String {
    if is_email_invite(pick) {
        tr_with("new_chat.invite_email", &[("email", pick.name.as_str())])
    } else {
        pick.name.clone()
    }
}

fn result_label(pick: &Pick) -> String {
    joined([result_title(pick), pick_detail(pick)])
}

fn known_mail(pick: &Pick, demo: bool) -> Option<String> {
    pick.mail.clone().or_else(|| {
        demo.then(|| crate::demo::address_for_name(&pick.name))
            .flatten()
    })
}

fn pick_covers_email(pick: &Pick, email: &str, demo: bool) -> bool {
    known_mail(pick, demo).is_some_and(|mail| mail.eq_ignore_ascii_case(email))
        || pick
            .aliases
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(email))
        || pick.name.eq_ignore_ascii_case(email)
        || (demo && crate::demo::user_id_for_address(email) == Some(pick.user_id.as_str()))
}

fn pick_addresses(pick: &Pick) -> impl Iterator<Item = &str> {
    pick.mail
        .as_deref()
        .into_iter()
        .chain(pick.aliases.iter().map(String::as_str))
}

fn picks_share_address(left: &Pick, right: &Pick, demo: bool) -> bool {
    pick_addresses(left).any(|email| pick_covers_email(right, email, demo))
        || pick_addresses(right).any(|email| pick_covers_email(left, email, demo))
}

fn chosen_covers_email(email: &str, chosen: &[Pick], directory: &[Pick], demo: bool) -> bool {
    chosen.iter().any(|chip| {
        known_mail(chip, demo)
            .or_else(|| {
                directory
                    .iter()
                    .find(|hit| hit.user_id == chip.user_id)
                    .and_then(|hit| known_mail(hit, demo))
            })
            .is_some_and(|mail| mail.eq_ignore_ascii_case(email))
    })
}

/// Invite rows need a complete mailbox, not the looser lookup heuristic.
fn is_invite_address(query: &str) -> bool {
    let query = query.trim();
    let Some((local, domain)) = query.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || domain.is_empty()
        || local.contains('@')
        || domain.contains('@')
        || query.contains(char::is_whitespace)
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return false;
    }
    if !local
        .chars()
        .all(|c| c.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(c))
        || !domain.split('.').all(|label| {
            !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
    {
        return false;
    }
    domain.rsplit_once('.').is_some_and(|(host, tld)| {
        !host.is_empty()
            && tld.len() >= 2
            && !tld.starts_with('-')
            && !tld.ends_with('-')
            && tld.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
}

fn fill_pick_from_lookup(pick: &mut Pick, remote: &[Pick], demo: bool) {
    if let Some(found) = remote.iter().find(|found| found.user_id == pick.user_id) {
        pick.mail = found.mail.clone();
        pick.aliases = found.aliases.clone();
    } else if !is_email_invite(pick) && !demo {
        // Remembered rows can still be chosen, but their last-seen mail is not
        // confirmed. Leave mail empty so the meeting launcher looks the person up.
        pick.mail = None;
        pick.aliases.clear();
    }
    if pick.mail.is_none() {
        pick.mail = known_mail(pick, demo);
    }
}

fn remembered_exact_match(pick: &Pick, remote: &[Pick]) -> Pick {
    if let Some(found) = remote.iter().find(|found| found.user_id == pick.user_id) {
        found.clone()
    } else {
        Pick {
            mail: None,
            aliases: Vec::new(),
            ..pick.clone()
        }
    }
}

fn chip_already_chosen(
    chips: &[Pick],
    pick: &Pick,
    remote: &[Pick],
    seen: &HashMap<String, Pick>,
    demo: bool,
    invite_by_email: bool,
) -> bool {
    if invite_by_email
        && is_email_invite(pick)
        && let Some(email) = pick.mail.as_deref()
    {
        return chosen_covers_email(email, chips, remote, demo);
    }
    let demo_hit = demo
        .then(|| {
            pick.mail
                .as_deref()
                .or(Some(pick.name.as_str()))
                .and_then(demo_pick_for_address)
        })
        .flatten();
    chips.iter().any(|chip| {
        chip.user_id == pick.user_id
            || (invite_by_email
                && (picks_share_address(chip, pick, demo)
                    || remote.iter().any(|found| {
                        found.user_id == chip.user_id && picks_share_address(found, pick, demo)
                    })
                    || seen
                        .get(&chip.user_id)
                        .is_some_and(|found| picks_share_address(found, pick, demo))
                    || seen
                        .get(&pick.user_id)
                        .is_some_and(|found| picks_share_address(found, chip, demo))
                    || demo_hit
                        .as_ref()
                        .is_some_and(|found| found.user_id == chip.user_id)))
    })
}

fn demo_pick_for_address(address: &str) -> Option<Pick> {
    let user_id = crate::demo::user_id_for_address(address)?;
    crate::demo::mention_candidates("", "", None)
        .into_iter()
        .find_map(|candidate| {
            let pick = pick_from_candidate(candidate)?;
            (pick.user_id == user_id).then_some(pick)
        })
}

fn avatar_user_id(pick: &Pick) -> Option<&str> {
    (!is_email_invite(pick)).then_some(pick.user_id.as_str())
}

/// Teams offers "Invite [email]" when the meeting field holds a full address that
/// no directory hit already covers.
pub fn email_invite_pick(
    query: &str,
    results: &[Pick],
    chosen: &[Pick],
    directory: &[Pick],
    demo: bool,
) -> Option<Pick> {
    let email = query.trim();
    if !is_invite_address(email) {
        return None;
    }
    if results
        .iter()
        .any(|pick| known_mail(pick, demo).is_some_and(|mail| mail.eq_ignore_ascii_case(email)))
        || chosen_covers_email(email, chosen, directory, demo)
    {
        return None;
    }
    email_pick(email)
}

/// Somebody to invite by address alone, `None` when it is not one.
pub fn email_pick(email: &str) -> Option<Pick> {
    is_invite_address(email).then(|| Pick {
        user_id: format!("{EMAIL_INVITE_PREFIX}{email}"),
        name: email.to_owned(),
        mail: Some(email.to_owned()),
        aliases: Vec::new(),
        organization: None,
    })
}

fn extra_addresses(primary: Option<&str>, others: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut aliases = Vec::new();
    for address in others {
        if address.is_empty() {
            continue;
        }
        if primary.is_some_and(|mail| mail.eq_ignore_ascii_case(&address)) {
            continue;
        }
        if aliases
            .iter()
            .any(|known: &String| known.eq_ignore_ascii_case(&address))
        {
            continue;
        }
        aliases.push(address);
    }
    aliases
}

fn pick_from_user(user: graph::User, organization: Option<String>) -> Option<Pick> {
    let mail = user.mail.clone().or(user.user_principal_name.clone());
    let name = user.display_name.or_else(|| mail.clone())?;
    let aliases = extra_addresses(
        mail.as_deref(),
        user.mail.into_iter().chain(user.user_principal_name),
    );
    Some(Pick {
        user_id: user.id,
        name,
        mail,
        aliases,
        organization,
    })
}

fn pick_from_personal(person: chatsvc::personal::PersonalPerson) -> Pick {
    Pick {
        user_id: person.user_id,
        name: person.display_name,
        mail: person.email,
        aliases: person.aliases,
        organization: person.organization,
    }
}

fn pick_from_search_person(person: &SearchPerson) -> Option<Pick> {
    let user_id = person.user_id.clone()?;
    let mail = person
        .email_addresses
        .first()
        .cloned()
        .or_else(|| person.user_principal_name.clone());
    let name = if person.display_name.is_empty() {
        mail.clone()?
    } else {
        person.display_name.clone()
    };
    let organization = person.company_name.clone().filter(|name| !name.is_empty());
    let aliases = extra_addresses(
        mail.as_deref(),
        person
            .email_addresses
            .iter()
            .cloned()
            .chain(person.user_principal_name.clone()),
    );
    Some(Pick {
        user_id,
        name,
        mail,
        aliases,
        organization,
    })
}

fn merge_pick_addresses(kept: &mut Pick, extra: &Pick) {
    if kept.mail.is_none() {
        kept.mail = extra.mail.clone();
    }
    let extras = extra
        .mail
        .iter()
        .cloned()
        .chain(extra.aliases.iter().cloned())
        .chain(kept.aliases.iter().cloned());
    kept.aliases = extra_addresses(kept.mail.as_deref(), extras);
}

pub fn merge_remote(suggestions: Vec<Pick>, directory: Vec<Pick>) -> Vec<Pick> {
    let mut merged: Vec<Pick> = Vec::new();
    let mut index = HashMap::new();
    for pick in suggestions.into_iter().chain(directory) {
        if let Some(&at) = index.get(&pick.user_id) {
            merge_pick_addresses(&mut merged[at], &pick);
        } else {
            index.insert(pick.user_id.clone(), merged.len());
            merged.push(pick);
        }
    }
    merged
}

fn pick_from_candidate(candidate: MentionCandidate) -> Option<Pick> {
    match candidate {
        MentionCandidate::Person(person) => Some(pick_from_person(person)),
        _ => None,
    }
}

fn pick_from_person(person: PersonCandidate) -> Pick {
    Pick {
        user_id: person.user_id,
        name: person.display_name,
        mail: person.mail,
        aliases: Vec::new(),
        organization: None,
    }
}

/// Who was picked or taken out last. The focus stays in the text, so a screen reader is told.
#[derive(Default)]
struct LastChange {
    /// The same words can be said twice, as another announcement.
    count: usize,
    words: String,
}

impl LastChange {
    fn announcement(&self) -> Option<impl IntoElement> {
        (!self.words.is_empty())
            .then(|| announcement(("people-field-change", self.count), self.words.clone()))
    }
}

pub struct NewChatDraft {
    app: Entity<AppState>,
    query: Entity<InputState>,
    name: Entity<InputState>,
    chips: Vec<Pick>,
    excluded: Vec<String>,
    bots: bool,
    form_field: bool,
    to_label: bool,
    floating: bool,
    /// Its people are being saved: nobody can be added or removed.
    locked: bool,
    results_scroll: ScrollHandle,
    /// Where the field was drawn, for the floating list.
    bounds: Bounds<Pixels>,
    allow_email_invite: bool,
    narrow: Option<NarrowField>,
    remote: Vec<Pick>,
    /// Directory rows already seen in this field, so a later query still knows their mail.
    seen: HashMap<String, Pick>,
    highlighted: usize,
    popup_open: bool,
    last_change: LastChange,
    searching: bool,
    search_failed: bool,
    /// True after a directory lookup that can match mail or UPN. Suggestions alone do not count.
    directory_ok: bool,
    search_session: SearchSession,
    generation: u64,
    search: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewChatEvent> for NewChatDraft {}

impl NewChatDraft {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = localized_input(|| tr("new_chat.to_placeholder"), window, cx);
        let name = localized_input(|| tr("new_chat.group_name_placeholder"), window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&query, window, Self::on_query_event),
            cx.subscribe_in(&name, window, Self::on_name_event),
        ];
        NewChatDraft {
            app,
            query,
            name,
            chips: Vec::new(),
            excluded: Vec::new(),
            bots: true,
            form_field: false,
            to_label: true,
            floating: false,
            locked: false,
            results_scroll: ScrollHandle::new(),
            bounds: Bounds::default(),
            allow_email_invite: false,
            narrow: None,
            remote: Vec::new(),
            seen: HashMap::new(),
            highlighted: 0,
            popup_open: true,
            last_change: LastChange::default(),
            searching: false,
            search_failed: false,
            directory_ok: false,
            search_session: SearchSession::new(),
            generation: 0,
            search: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn compact(mut self) -> Self {
        self.form_field = true;
        self.popup_open = false;
        self
    }

    /// The list lies over the form instead of pushing it down, and closes on a click outside
    /// and after each pick.
    pub fn floating(mut self) -> Self {
        self.floating = true;
        self
    }

    /// Meeting fields accept a full email that is not in the directory, as Teams does.
    pub fn invite_by_email(mut self) -> Self {
        self.allow_email_invite = true;
        self
    }

    /// For a field whose column is narrower in a small window.
    pub fn narrow(mut self, narrow: NarrowField) -> Self {
        self.narrow = Some(narrow);
        self
    }

    /// For a field that picks people without writing to them.
    pub fn without_to_label(mut self) -> Self {
        self.to_label = false;
        self
    }

    /// For a field that takes no bots, such as the members of a team.
    pub fn people_only(mut self) -> Self {
        self.bots = false;
        self
    }

    pub fn excluding(mut self, user_ids: Vec<String>) -> Self {
        self.excluded = user_ids;
        self
    }

    pub fn set_excluded(&mut self, user_ids: Vec<String>, cx: &mut Context<Self>) {
        self.excluded = user_ids;
        cx.notify();
    }

    pub fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.locked = locked;
        cx.notify();
    }

    pub fn chips(&self) -> &[Pick] {
        &self.chips
    }

    pub fn set_chips(&mut self, chips: Vec<Pick>, cx: &mut Context<Self>) {
        self.chips = chips;
        self.highlighted = 0;
        cx.emit(NewChatEvent::Changed);
        cx.notify();
    }

    pub fn group_name(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_owned()
    }

    pub fn set_group_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chips.clear();
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.on_query_changed(cx);
    }

    /// Starts with this search, as if it had been typed.
    pub fn search_for(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.on_query_changed(cx);
    }

    pub fn focus_query(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.query.focus_handle(cx).is_focused(window)
            || self.name.focus_handle(cx).is_focused(window)
    }

    pub fn escape(&mut self, cx: &mut Context<Self>) {
        if self.popup_visible(cx) {
            self.popup_open = false;
            cx.notify();
        } else {
            cx.emit(NewChatEvent::Close);
        }
    }

    fn query_text(&self, cx: &App) -> String {
        self.query.read(cx).value().trim().to_owned()
    }

    fn results(&self, cx: &App) -> Vec<Pick> {
        let state = self.app.read(cx);
        let me = state.directory.me.as_ref();
        let query = self.query_text(cx);
        if query.is_empty() {
            let suggested = suggested_people(
                &state.sidebar.chats,
                me,
                &self.chips,
                SUGGESTED_LIMIT + self.excluded.len(),
            );
            let mut suggested = without_excluded(suggested, &self.excluded, self.bots);
            suggested.truncate(SUGGESTED_LIMIT);
            return suggested;
        }
        let demo = state.mode.demo;
        let mut remote = self.remote.clone();
        if demo
            && let Some(pick) = demo_pick_for_address(&query)
            && !remote.iter().any(|found| found.user_id == pick.user_id)
        {
            remote.insert(0, pick);
        }
        let known = || {
            known_people(&state.sidebar.chats, me, false)
                .filter(|known| is_offered(known.user_id, &self.excluded, self.bots))
        };
        let needle = needle_of(&query);
        let remote = without_excluded(remote, &self.excluded, self.bots);
        let mut found = search_results(
            // `search_results` checks the name again: this only keeps the others from being copied.
            known()
                .filter(|known| known.is_named(&needle))
                .map(pick_from_known),
            remote.clone(),
            &query,
            me,
            &self.chips,
            RESULT_LIMIT,
        );
        let email_query = teams_core::native::is_email_address(&query);
        let fresh_invite_lookup =
            self.allow_email_invite && !self.searching && self.directory_ok && !self.search_failed;
        if email_query && fresh_invite_lookup {
            let exact = |pick: &Pick| pick_covers_email(pick, &query, demo);
            found.retain(|pick| {
                !exact(pick)
                    || remote
                        .iter()
                        .any(|hit| hit.user_id == pick.user_id && exact(hit))
            });
        }
        if email_query && !fresh_invite_lookup {
            let remembered = without_excluded(
                self.seen.values().cloned().collect(),
                &self.excluded,
                self.bots,
            );
            // Outside the demo a person in the chats has no address, only a name that can be one.
            if let Some(exact) = known()
                .filter(|known| demo || known.name.eq_ignore_ascii_case(&query))
                .map(pick_from_known)
                .chain(remote.iter().cloned())
                .chain(remembered)
                .find(|pick| {
                    pick_covers_email(pick, &query, demo) && not_chosen(pick, me, &self.chips)
                })
                && !found.iter().any(|pick| pick.user_id == exact.user_id)
            {
                found.insert(0, remembered_exact_match(&exact, &remote));
                found.truncate(RESULT_LIMIT);
            }
        }
        if fresh_invite_lookup {
            let deliverable: Vec<_> = found
                .iter()
                .cloned()
                .map(|mut pick| {
                    fill_pick_from_lookup(&mut pick, &remote, demo);
                    pick
                })
                .collect();
            if let Some(invite) =
                email_invite_pick(&query, &deliverable, &self.chips, &remote, demo)
            {
                found.insert(0, invite);
                found.truncate(RESULT_LIMIT);
            }
        }
        found
    }

    fn popup_visible(&self, cx: &App) -> bool {
        self.popup_open && (!self.query_text(cx).is_empty() || !self.results(cx).is_empty())
    }

    fn on_query_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.on_query_changed(cx),
            InputEvent::Focus => {
                self.popup_open = true;
                cx.notify();
            }
            InputEvent::Blur => {
                self.popup_open = false;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {}
        }
    }

    fn on_name_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => cx.emit(NewChatEvent::Changed),
            InputEvent::PressEnter { .. } => cx.emit(NewChatEvent::FocusComposer),
            InputEvent::Focus | InputEvent::Blur => {}
        }
        cx.notify();
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        self.popup_open = true;
        self.highlighted = 0;
        self.results_scroll.scroll_to_item(0);
        self.generation += 1;
        self.search = None;
        self.searching = false;
        self.search_failed = false;
        self.directory_ok = false;
        self.remote.clear();
        let query = self.query_text(cx);
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        if !query.is_empty() {
            if demo {
                self.directory_ok = true;
                self.remote = crate::demo::mention_candidates("", &query, None)
                    .into_iter()
                    .filter_map(pick_from_candidate)
                    .collect();
                if let Some(pick) = demo_pick_for_address(&query) {
                    self.remember(std::slice::from_ref(&pick));
                }
                self.remember(&self.remote.clone());
                self.fill_chip_addresses(demo);
            } else if let Some(engine) = engine {
                self.searching = true;
                let generation = self.generation;
                let search_session = self.search_session.clone();
                self.search = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                    let receiver = runtime::spawn(async move {
                        let (directory, suggestions) = tokio::join!(
                            engine.search_people(&query),
                            engine
                                .server_suggestions_without_email_lookup(&search_session, &query,),
                        );
                        let suggestions = suggestions
                            .map(|suggestions| suggestions.people)
                            .unwrap_or_default();
                        let directory = directory.map(|users| {
                            users
                                .into_iter()
                                .map(|user| {
                                    let organization = engine.known_organization(&user.id);
                                    (user, organization)
                                })
                                .collect::<Vec<_>>()
                        });
                        (directory, suggestions)
                    });
                    let result = receiver.await;
                    this.update(cx, |this, cx| this.apply_search(generation, result, cx))
                        .ok();
                }));
            } else if let Some(session) = self.app.read(cx).personal_session.clone() {
                // Personal path: middle-tier searchUsers (no Graph engine).
                self.searching = true;
                let generation = self.generation;
                self.search = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                    let receiver = runtime::spawn(async move {
                        chatsvc::personal::search_people(&session, &query).await
                    });
                    let result = receiver.await;
                    this.update(cx, |this, cx| {
                        this.apply_personal_search(generation, result, cx)
                    })
                    .ok();
                }));
            }
        }
        cx.notify();
    }

    fn apply_search(
        &mut self,
        generation: u64,
        result: Result<
            (
                teams_core::Result<Vec<(graph::User, Option<String>)>>,
                Vec<SearchPerson>,
            ),
            tokio::sync::oneshot::error::RecvError,
        >,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.searching = false;
        let held = self
            .results(cx)
            .into_iter()
            .nth(self.highlighted)
            .map(|pick| pick.user_id);
        match result {
            Ok((Ok(users), suggestions)) => {
                self.search_failed = false;
                self.directory_ok = true;
                self.remote = merge_remote(
                    suggestions
                        .iter()
                        .filter_map(pick_from_search_person)
                        .collect(),
                    users
                        .into_iter()
                        .filter_map(|(user, organization)| pick_from_user(user, organization))
                        .collect(),
                );
                self.remember(&self.remote.clone());
                self.fill_chip_addresses(false);
            }
            Ok((Err(_), suggestions)) if !suggestions.is_empty() => {
                self.search_failed = false;
                self.directory_ok = false;
                self.remote = suggestions
                    .iter()
                    .filter_map(pick_from_search_person)
                    .collect();
                self.remember(&self.remote.clone());
                self.fill_chip_addresses(false);
            }
            _ => {
                self.search_failed = true;
                self.directory_ok = false;
            }
        }
        self.highlighted = held
            .and_then(|user_id| {
                self.results(cx)
                    .iter()
                    .position(|pick| pick.user_id == user_id)
            })
            .unwrap_or(0);
        cx.notify();
    }

    fn apply_personal_search(
        &mut self,
        generation: u64,
        result: Result<
            chatsvc::Result<Vec<chatsvc::personal::PersonalPerson>>,
            tokio::sync::oneshot::error::RecvError,
        >,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.searching = false;
        let held = self
            .results(cx)
            .into_iter()
            .nth(self.highlighted)
            .map(|pick| pick.user_id);
        match result {
            Ok(Ok(people)) => {
                self.search_failed = false;
                self.directory_ok = true;
                self.remote = people.into_iter().map(pick_from_personal).collect();
                self.remember(&self.remote.clone());
                self.fill_chip_addresses(false);
            }
            _ => {
                self.search_failed = true;
                self.directory_ok = false;
            }
        }
        self.highlighted = held
            .and_then(|user_id| {
                self.results(cx)
                    .iter()
                    .position(|pick| pick.user_id == user_id)
            })
            .unwrap_or(0);
        cx.notify();
    }

    fn remember(&mut self, picks: &[Pick]) {
        for pick in picks {
            if is_email_invite(pick) {
                continue;
            }
            self.seen
                .entry(pick.user_id.clone())
                .and_modify(|kept| merge_pick_addresses(kept, pick))
                .or_insert_with(|| pick.clone());
        }
    }

    fn fill_chip_addresses(&mut self, demo: bool) {
        for chip in &mut self.chips {
            if is_email_invite(chip) {
                continue;
            }
            fill_pick_from_lookup(chip, &self.remote, demo);
        }
    }

    fn add(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        let demo = self.app.read(cx).mode.demo;
        let mut pick = pick;
        fill_pick_from_lookup(&mut pick, &self.remote, demo);
        self.remember(std::slice::from_ref(&pick));
        let taken = chip_already_chosen(
            &self.chips,
            &pick,
            &self.remote,
            &self.seen,
            demo,
            self.allow_email_invite,
        );
        if !taken {
            let words = tr_with("new_chat.picked", &[("name", &pick.name)]);
            self.say_change(words, cx);
            self.chips.push(pick);
        }
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.on_query_changed(cx);
        if self.floating {
            self.popup_open = false;
        }
        cx.emit(NewChatEvent::Changed);
    }

    fn say_change(&mut self, words: String, cx: &mut Context<Self>) {
        self.last_change.count += 1;
        self.last_change.words = words;
        let said = self.last_change.count;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_KEPT).await;
            this.update(cx, |this, cx| {
                if this.last_change.count == said {
                    this.last_change.words.clear();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.chips.len() && !self.locked {
            let removed = self.chips.remove(index);
            let words = tr_with("new_chat.unpicked", &[("name", &removed.name)]);
            self.say_change(words, cx);
            self.highlighted = 0;
            cx.emit(NewChatEvent::Changed);
            cx.notify();
        }
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let length = self.results(cx).len();
        self.highlighted = clamp_highlight(self.highlighted, delta, length);
        self.results_scroll.scroll_to_item(self.highlighted);
        cx.notify();
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let highlighted = self
            .popup_open
            .then(|| self.results(cx).into_iter().nth(self.highlighted))
            .flatten();
        let action = enter_action(
            self.query_text(cx).is_empty(),
            self.chips.len(),
            highlighted.is_some(),
        );
        match (action, highlighted) {
            (EnterAction::Add, Some(pick)) => self.add(pick, window, cx),
            (EnterAction::Advance, _) if self.chips.len() >= 2 && !self.form_field => {
                self.popup_open = false;
                self.name.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }
            (EnterAction::Advance, _) => {
                self.popup_open = false;
                cx.emit(NewChatEvent::FocusComposer);
                cx.notify();
            }
            _ => {}
        }
    }

    fn backspace(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.query_text(cx).is_empty() || self.chips.is_empty() {
            return false;
        }
        self.remove(self.chips.len() - 1, cx);
        true
    }

    fn render_chip(&self, index: usize, chip: &Pick, cx: &mut Context<Self>) -> impl IntoElement {
        let directory = &self.app.read(cx).directory;
        h_flex()
            .id(ElementId::Name(format!("new-chat-chip-{index}").into()))
            .debug_selector(move || chip_selector(index))
            .group_named(chip.name.clone())
            .h(px(26.))
            // A long name is cut short in a field narrower than the chip.
            .max_w_full()
            .min_w_0()
            .pl(px(3.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(13.))
            .bg(theme::surface_raised())
            .child(person_avatar(
                directory,
                avatar_user_id(chip),
                &chip.name,
                20.,
            ))
            .child(
                div()
                    .max_w(px(CHIP_NAME_MAX_WIDTH))
                    .truncate()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(chip.name.clone()),
            )
            .child(
                div()
                    .id(ElementId::Name(
                        format!("new-chat-chip-remove-{index}").into(),
                    ))
                    .debug_selector(move || chip_remove_selector(index))
                    .button_named(tr_with("team_page.remove", &[("name", &chip.name)]))
                    .size(px(CHIP_REMOVE_SIZE))
                    // In a chip cut short only the name gives way.
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::Close, 12., theme::text_muted()))
                    .map(|button| match self.locked {
                        true => button.on_press_nothing(),
                        false => button
                            .on_press(cx.listener(move |this, _, _, cx| this.remove(index, cx))),
                    }),
            )
    }

    fn render_popup(
        &self,
        results: Vec<Pick>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let query = self.query_text(cx);
        if !self.popup_open || (query.is_empty() && results.is_empty()) {
            return None;
        }
        let directory = &self.app.read(cx).directory;
        let label = if query.is_empty() {
            tr("new_chat.suggested")
        } else {
            tr("new_chat.people")
        };
        let results_empty = results.is_empty();
        let row_for_enter = self.row_for_enter(&results, window, cx);
        let suggestions = SuggestionList {
            name: label.clone(),
            count: results.len(),
            highlighted: row_for_enter,
            spoken: row_for_enter.map_or_else(String::new, |row| result_label(&results[row])),
        };
        let rows = results.into_iter().enumerate().map(|(index, pick)| {
            let detail = pick_detail(&pick);
            let title = result_title(&pick);
            let chosen = pick.clone();
            h_flex()
                .id(ElementId::Name(format!("new-chat-result-{index}").into()))
                .debug_selector(move || format!("{PEOPLE_POPUP_TAG}/{index}"))
                .px(px(6.))
                .h(px(POPUP_ROW_HEIGHT))
                .flex_none()
                .gap(px(8.))
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .when(index == self.highlighted, |row| {
                    row.bg(theme::popup_hover())
                })
                .hover(|row| row.bg(theme::popup_hover()))
                .suggestion_row(result_label(&pick), index, row_for_enter == Some(index))
                .child(person_avatar(
                    directory,
                    avatar_user_id(&pick),
                    &pick.name,
                    28.,
                ))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_label())
                                .text_color(theme::text())
                                .child(title),
                        )
                        .when(!detail.is_empty(), |column| {
                            column.child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_caption())
                                    .text_color(theme::text_muted())
                                    .child(detail),
                            )
                        }),
                )
                .on_press(cx.listener(move |this, _, window, cx| {
                    this.add(chosen.clone(), window, cx);
                }))
        });
        let panel = v_flex()
            .id("new-chat-popup")
            .debug_selector(|| PEOPLE_POPUP_TAG.into())
            .mt(px(4.))
            .p(px(6.))
            .rounded(px(10.))
            .flyout_surface()
            .occlude()
            .when(!results_empty, |popup| {
                popup.suggestion_list(suggestions).child(
                    div()
                        .px(px(6.))
                        .pb(px(4.))
                        .text_size(theme::text_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_muted())
                        .child(label),
                )
            })
            .child(
                v_flex()
                    .id("new-chat-results")
                    .when(self.floating, |list| {
                        list.max_h(px(FLOATING_LIST_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .track_scroll(&self.results_scroll)
                    })
                    .children(rows),
            )
            .when(self.search_failed, |popup| {
                popup.child(search_failed_note())
            })
            .when(self.searching && results_empty, |popup| {
                popup.child(note(tr("new_chat.searching"), theme::text_muted()))
            })
            .when(
                !self.searching && !self.search_failed && results_empty,
                |popup| {
                    popup.child(note(
                        tr_with("new_chat.no_people", &[("query", &query)]),
                        theme::text_muted(),
                    ))
                },
            );
        if self.floating {
            let panel = panel
                // Empty parts of the dialog take no focus, so the input does not blur there.
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.popup_open = false;
                    cx.notify();
                }));
            return Some(floating_list(self.bounds, panel).into_any_element());
        }
        if self.form_field {
            return Some(panel.w_full().into_any_element());
        }
        Some(
            deferred(
                panel
                    .absolute()
                    .top(relative(1.))
                    .left(px(20.))
                    .w(px(POPUP_WIDTH)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The row that Enter adds. After a pick Enter moves on, whatever row is highlighted.
    fn row_for_enter(&self, results: &[Pick], window: &Window, cx: &App) -> Option<usize> {
        let is_known = self.highlighted < results.len();
        let action = enter_action(self.query_text(cx).is_empty(), self.chips.len(), is_known);
        let adds = action == EnterAction::Add && self.query.focus_handle(cx).is_focused(window);
        adds.then_some(self.highlighted)
    }

    fn render_bar(
        &self,
        popup: Option<AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut chips = self
            .chips
            .iter()
            .enumerate()
            .map(|(index, chip)| self.render_chip(index, chip, cx).into_any_element())
            .collect::<Vec<_>>()
            .into_iter();
        let window_width = f32::from(window.viewport_size().width);
        let narrow = self
            .narrow
            .filter(|narrow| window_width < narrow.below_window_width);
        let input_min_width = match narrow {
            Some(narrow) if self.chips.is_empty() => narrow.empty_input_min_width,
            Some(narrow) => narrow.input_min_width,
            None => INPUT_MIN_WIDTH,
        };
        let label = div()
            .text_size(theme::text_body())
            .text_color(theme::text_muted())
            .child(tr("new_chat.to_label"));
        let lead = if !self.to_label {
            gpui_kit::Empty.into_any_element()
        } else if narrow.is_some() {
            // One item of the wrapping row, so the chip is cut short beside "To:" and
            // takes no line of its own.
            h_flex()
                .max_w_full()
                .gap(px(8.))
                .items_center()
                .child(label.flex_none())
                .children(chips.next())
                .into_any_element()
        } else {
            label.into_any_element()
        };
        h_flex()
            .relative()
            .w_full()
            .min_h(px(if self.form_field {
                FIELD_MIN_HEIGHT
            } else {
                60.
            }))
            .flex_none()
            .px(px(if self.form_field { FIELD_PADDING } else { 20. }))
            .py(px(if self.form_field { 4. } else { 8. }))
            .gap(px(8.))
            .flex_wrap()
            .items_center()
            .child(lead)
            .children(chips)
            .children(self.last_change.announcement())
            .child(
                div()
                    .flex_1()
                    .min_w(px(input_min_width))
                    .when(self.floating, |input| {
                        // The input may still have the focus from before the list closed.
                        // Runs after the list's own outside click, which comes first.
                        input.on_any_mouse_down(cx.listener(|this, _, _, cx| {
                            this.popup_open = true;
                            cx.notify();
                        }))
                    })
                    .child(Input::new(&self.query).appearance(false).bordered(false)),
            )
            .children(popup)
    }

    fn render_name_row(&self, window: &Window, cx: &App) -> Option<impl IntoElement> {
        if self.chips.len() < 2 || self.form_field {
            return None;
        }
        let focused = self.name.focus_handle(cx).is_focused(window);
        Some(
            h_flex()
                .w_full()
                .flex_none()
                .px(px(20.))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .child(
                    div()
                        .text_size(theme::text_body())
                        .text_color(theme::text_muted())
                        .child(tr("new_chat.name")),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(32.))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .rounded(px(8.))
                        .bg(theme::surface_raised())
                        .border_1()
                        .border_color(if focused {
                            theme::accent()
                        } else {
                            transparent_black()
                        })
                        .child(
                            div()
                                .w_full()
                                .child(Input::new(&self.name).appearance(false).bordered(false)),
                        ),
                ),
        )
    }

    pub fn render_empty(&self, directory: &Directory, group_name: &str) -> AnyElement {
        let column = v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.));
        match self.chips.as_slice() {
            [] => column
                .child(
                    div()
                        .size(px(EMPTY_ICON_SIZE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme::surface_raised())
                        .child(icon(IconName::MessageSquare, 32., theme::accent_text())),
                )
                .child(
                    read_heading("new-chat-title", tr("new_chat.starting_title"))
                        .pt(px(8.))
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text()),
                )
                .child(
                    read_text("new-chat-hint", tr("new_chat.starting_hint"))
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
                .into_any_element(),
            [chip] => column
                .child(person_avatar(
                    directory,
                    Some(&chip.user_id),
                    &chip.name,
                    56.,
                ))
                .child(
                    div()
                        .text_size(theme::text_heading())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(chip.name.clone()),
                )
                .child(
                    read_text("new-chat-hint", tr("new_chat.no_messages"))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted()),
                )
                .into_any_element(),
            chips => {
                let title = group_name.trim();
                column
                    .when(!title.is_empty(), |column| {
                        column.child(
                            div()
                                .text_size(theme::text_heading())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(title.to_owned()),
                        )
                    })
                    .child(
                        read_text(
                            "new-chat-hint",
                            tr_with("new_chat.new_group", &[("count", &chips.len().to_string())]),
                        )
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for NewChatDraft {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let results = self.results(cx);
        let faces: Vec<String> = self
            .chips
            .iter()
            .chain(&results)
            .filter(|pick| !is_email_invite(pick))
            .map(|pick| pick.user_id.clone())
            .collect();
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| state.request_avatars(faces, cx));
        });
        let popup = self.render_popup(results, window, cx);
        // In a form the list has its own place below the field.
        let (popup_in_bar, popup_below) = if self.form_field {
            (None, popup)
        } else {
            (popup, None)
        };
        v_flex()
            .relative()
            .debug_selector(|| PEOPLE_FIELD_TAG.into())
            .on_prepaint({
                let field = cx.entity();
                move |bounds, _, cx| field.update(cx, |field, _| field.bounds = bounds)
            })
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                // Otherwise Escape closes the whole dialog and loses the form.
                if this.floating && this.popup_visible(cx) {
                    this.popup_open = false;
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .w_full()
            .flex_none()
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.query.focus_handle(cx).is_focused(window) && this.popup_visible(cx) {
                    this.move_highlight(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.query.focus_handle(cx).is_focused(window) && this.popup_visible(cx) {
                    this.move_highlight(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.query.focus_handle(cx).is_focused(window) {
                    this.accept(window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                if this.query.focus_handle(cx).is_focused(window) && this.backspace(cx) {
                    cx.stop_propagation();
                }
            }))
            .child(self.render_bar(popup_in_bar, window, cx))
            .children(popup_below)
            .children(self.render_name_row(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use store::{ChatRecord, MemberRecord};

    use std::collections::HashMap;

    use super::{
        EnterAction, Pick, chip_already_chosen, composer_placeholder, email_invite_pick,
        enter_action, fill_pick_from_lookup, known_people, merge_remote, pick_detail,
        remembered_exact_match, result_title, search_results, suggested_people,
    };
    use crate::data::{Person, existing_group, existing_one_on_one};

    fn me() -> Person {
        Person {
            user_id: "me".into(),
            display_name: "Me".into(),
        }
    }

    fn pick(user_id: &str, name: &str, mail: Option<&str>) -> Pick {
        Pick {
            user_id: user_id.into(),
            name: name.into(),
            mail: mail.map(str::to_owned),
            aliases: Vec::new(),
            organization: None,
        }
    }

    fn chat(id: &str, kind: &str, members: &[(&str, &str)], day: u32) -> ChatRecord {
        ChatRecord {
            id: id.into(),
            kind: kind.into(),
            members: members
                .iter()
                .map(|(user_id, name)| MemberRecord {
                    user_id: Some((*user_id).into()),
                    display_name: (*name).into(),
                })
                .collect(),
            last_message_at: Some(Utc.with_ymd_and_hms(2026, 1, day, 9, 0, 0).unwrap()),
            ..Default::default()
        }
    }

    fn chats() -> Vec<ChatRecord> {
        vec![
            chat("old", "oneOnOne", &[("me", "Me"), ("ann", "Ann")], 1),
            chat("new", "oneOnOne", &[("me", "Me"), ("bob", "Bob")], 5),
            chat(
                "group",
                "group",
                &[("me", "Me"), ("cid", "Cid"), ("ann", "Ann")],
                9,
            ),
        ]
    }

    #[test]
    fn suggestions_are_recent_one_on_one_partners() {
        let found = suggested_people(&chats(), Some(&me()), &[], 6);
        let ids: Vec<&str> = found.iter().map(|pick| pick.user_id.as_str()).collect();
        assert_eq!(ids, ["bob", "ann"]);
    }

    #[test]
    fn suggestions_skip_chosen_people_and_respect_the_limit() {
        let chosen = [pick("bob", "Bob", None)];
        let found = suggested_people(&chats(), Some(&me()), &chosen, 6);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].user_id, "ann");
        assert_eq!(suggested_people(&chats(), Some(&me()), &[], 1).len(), 1);
    }

    #[test]
    fn search_puts_local_matches_first_and_dedupes() {
        let known = vec![pick("ann", "Ann Local", None), pick("cid", "Cid", None)];
        let remote = vec![
            pick("ann", "Ann Remote", Some("ann@example.com")),
            pick("anna", "Anna", Some("anna@example.com")),
            pick("me", "Me Anna", None),
        ];
        let found = search_results(known, remote, "ann", Some(&me()), &[], 8);
        let ids: Vec<&str> = found.iter().map(|pick| pick.user_id.as_str()).collect();
        assert_eq!(ids, ["ann", "anna"]);
        assert_eq!(found[0].name, "Ann Local");
    }

    #[test]
    fn a_person_goes_by_the_name_of_their_latest_chat() {
        let chats = [
            chat("19:old", "group", &[("me", "Me"), ("ann", "Ann Old")], 1),
            chat("19:new", "group", &[("me", "Me"), ("ann", "Ann New")], 9),
        ];
        let me = me();
        let found: Vec<(&str, &str)> = known_people(&chats, Some(&me), false)
            .map(|known| (known.user_id, known.name))
            .collect();
        assert_eq!(found, [("ann", "Ann New")]);
    }

    #[test]
    fn search_excludes_chosen_people_and_caps_the_list() {
        let remote: Vec<Pick> = (0..12)
            .map(|index| pick(&format!("u{index}"), &format!("User {index}"), None))
            .collect();
        let chosen = [pick("u0", "User 0", None)];
        let found = search_results(Vec::new(), remote, "user", None, &chosen, 8);
        assert_eq!(found.len(), 8);
        assert!(found.iter().all(|pick| pick.user_id != "u0"));
    }

    #[test]
    fn suggestion_people_lead_and_keep_their_organization() {
        let suggestions = vec![Pick {
            organization: Some("Other AG".into()),
            ..pick("ada", "Ada", Some("ada@other.example"))
        }];
        let directory = vec![pick("ada", "Ada Directory", Some("ada@other.example"))];
        let merged = merge_remote(suggestions, directory);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "Ada");
        assert_eq!(pick_detail(&merged[0]), "ada@other.example · Other AG");
    }

    #[test]
    fn merge_keeps_a_directory_upn_when_the_suggestion_has_only_mail() {
        let suggestions = vec![pick("ada", "Ada", Some("ada@other.example"))];
        let mut directory = pick("ada", "Ada Directory", Some("ada@other.example"));
        directory.aliases = vec!["ada@upn.example".into()];
        let merged = merge_remote(suggestions, vec![directory]);
        assert_eq!(merged.len(), 1);
        assert!(email_invite_pick("ada@upn.example", &merged, &[], &merged, false).is_some());
    }

    #[test]
    fn local_search_matches_the_mail_address() {
        let known = vec![pick("ann", "Ann", Some("a.nowak@example.com"))];
        let found = search_results(known, Vec::new(), "nowak", None, &[], 8);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn a_full_unknown_email_can_be_invited() {
        let invite = email_invite_pick(" Guest@Example.com ", &[], &[], &[], false).unwrap();
        assert_eq!(invite.mail.as_deref(), Some("Guest@Example.com"));
        assert_eq!(invite.name, "Guest@Example.com");
        assert_eq!(pick_detail(&invite), "");
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        assert_eq!(result_title(&invite), "Invite Guest@Example.com");
    }

    #[test]
    fn an_email_already_in_the_results_or_chips_is_not_offered_again() {
        let known = [pick("ann", "Ann", Some("ann@example.com"))];
        assert!(email_invite_pick("ann@example.com", &known, &[], &known, false).is_none());
        assert!(email_invite_pick("ANN@example.com", &[], &known, &[], false).is_none());
        assert!(email_invite_pick("not-an-email", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("ann@", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("guest@@example.com", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("guest@.com", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("a@.", &[], &[], &[], false).is_none());
        assert!(email_invite_pick(".guest@example.com", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("bad<name@example.com", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("guest@-example.com", &[], &[], &[], false).is_none());
        assert!(email_invite_pick("guest@example.com", &[], &[], &[], false).is_some());
        assert!(email_invite_pick("guest@example.xn--p1ai", &[], &[], &[], false).is_some());
        let mara = [pick("demo-mara", "Mara Lindqvist", None)];
        assert!(email_invite_pick("mara.lindqvist@example.com", &[], &mara, &[], true).is_none());
        assert!(email_invite_pick("mara.lindqvist@example.com", &[], &mara, &[], false).is_some());
        let live_chip = [pick("live-ann", "Ann", None)];
        let directory = [pick("live-ann", "Ann", Some("ann@corp.example"))];
        assert!(
            email_invite_pick("ann@corp.example", &[], &live_chip, &directory, false).is_none()
        );
        let mut upn = pick("ann", "Ann", Some("ann@corp.example"));
        upn.aliases = vec!["ann@upn.example".into()];
        let invite = email_invite_pick("ann@upn.example", &[upn.clone()], &[], &[upn], false);
        assert_eq!(invite.unwrap().mail.as_deref(), Some("ann@upn.example"));
    }

    fn remembered_source() -> Pick {
        pick("live-ann", "Ann", Some("old@corp.example"))
    }

    #[test]
    fn a_chosen_contact_alias_does_not_hide_an_explicit_mailbox() {
        let mut contact = pick("ann", "Ann", Some("ann@corp.example"));
        contact.aliases.push("ann@external.example".into());
        let chips = [contact.clone()];
        let invite =
            email_invite_pick("ann@external.example", &[], &chips, &[contact], false).unwrap();
        assert!(!chip_already_chosen(
            &chips,
            &invite,
            &[],
            &HashMap::new(),
            false,
            true,
        ));
        let duplicate = email_invite_pick("ANN@CORP.EXAMPLE", &[], &[], &[], false).unwrap();
        assert!(chip_already_chosen(
            &chips,
            &duplicate,
            &[],
            &HashMap::new(),
            false,
            true,
        ));
    }

    #[test]
    fn a_lookup_fills_mail_only_from_the_current_result() {
        let mut chip = pick("live-ann", "Ann", None);
        fill_pick_from_lookup(&mut chip, &[], false);
        assert_eq!(chip.mail, None);
        fill_pick_from_lookup(
            &mut chip,
            &[pick("live-ann", "Ann", Some("ann@corp.example"))],
            false,
        );
        assert_eq!(chip.mail.as_deref(), Some("ann@corp.example"));
        let mut remembered = pick("live-ann", "Ann", Some("old@corp.example"));
        fill_pick_from_lookup(&mut remembered, &[], false);
        assert_eq!(remembered.mail, None);
        let stripped = remembered_exact_match(&remembered_source(), &[]);
        assert_eq!(stripped.user_id, "live-ann");
        assert_eq!(stripped.mail, None);
        let current = remembered_exact_match(
            &remembered_source(),
            &[pick("live-ann", "Ann", Some("ann@corp.example"))],
        );
        assert_eq!(current.mail.as_deref(), Some("ann@corp.example"));
    }

    #[test]
    fn directory_fields_keep_two_people_who_share_an_address() {
        let chips = [pick("guest", "Guest", Some("shared@corp.example"))];
        let member = pick("member", "Member", Some("shared@corp.example"));
        assert!(!chip_already_chosen(
            &chips,
            &member,
            &[],
            &HashMap::new(),
            false,
            false
        ));
        assert!(chip_already_chosen(
            &chips,
            &member,
            &[],
            &HashMap::new(),
            false,
            true
        ));
    }

    #[test]
    fn existing_chat_is_found_only_for_one_on_one() {
        let chats = chats();
        let found = existing_one_on_one(&chats, Some(&me()), "ann").map(|chat| chat.id.as_str());
        assert_eq!(found, Some("old"));
        assert!(existing_one_on_one(&chats, Some(&me()), "cid").is_none());
    }

    #[test]
    fn a_group_is_found_by_exactly_its_people() {
        let people = [("me", "Me"), ("ann", "Ann"), ("cid", "Cid")];
        let mut chats = chats();
        chats.push(chat("later", "group", &people, 12));
        chats.push(chat("meeting", "meeting", &people, 20));
        chats.push(chat("with a stranger", "group", &people, 30));
        chats.last_mut().unwrap().members[2].user_id = None;
        let found = |ids: &[&str]| existing_group(&chats, Some(&me()), ids).map(|chat| &*chat.id);
        assert_eq!(found(&["cid", "ann"]), Some("later"));
        assert_eq!(found(&["ann", "bob"]), None);
        assert_eq!(found(&["ann", "bob", "cid"]), None);
    }

    #[test]
    fn placeholder_follows_the_recipients() {
        let one = [pick("ann", "Ann", None)];
        let two = [pick("ann", "Ann", None), pick("bob", "Bob", None)];
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        assert_eq!(composer_placeholder(&[], ""), "Type a message");
        assert_eq!(composer_placeholder(&one, "ignored"), "Message Ann");
        assert_eq!(composer_placeholder(&two, " "), "Type a message");
        assert_eq!(composer_placeholder(&two, " Crew "), "Message Crew");
    }

    #[test]
    fn excluded_people_are_filtered_out() {
        let picks = vec![pick("ann", "Ann", None), pick("bob", "Bob", None)];
        let kept = super::without_excluded(picks, &["ann".to_owned()], true);
        assert_eq!(kept, [pick("bob", "Bob", None)]);
        let remembered = super::without_excluded(
            vec![
                pick("ann", "Ann", Some("ann@corp.example")),
                pick("cara", "Cara", Some("cara@corp.example")),
            ],
            &["ann".to_owned()],
            true,
        );
        assert_eq!(
            remembered,
            [pick("cara", "Cara", Some("cara@corp.example"))]
        );
    }

    #[test]
    fn a_field_for_people_only_offers_no_bots() {
        let picks = || vec![pick("28:echo", "Echo", None), pick("bob", "Bob", None)];
        assert_eq!(super::without_excluded(picks(), &[], true), picks());
        let people = super::without_excluded(picks(), &[], false);
        assert_eq!(people, [pick("bob", "Bob", None)]);
    }

    #[test]
    fn enter_adds_the_highlight_or_moves_on() {
        assert_eq!(enter_action(false, 0, true), EnterAction::Add);
        assert_eq!(enter_action(true, 0, true), EnterAction::Add);
        assert_eq!(enter_action(true, 1, true), EnterAction::Advance);
        assert_eq!(enter_action(false, 2, false), EnterAction::Nothing);
        assert_eq!(enter_action(true, 0, false), EnterAction::Nothing);
    }

    mod keys {
        use std::sync::Arc;

        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, WindowOptions,
            point, px,
        };
        use store::Store;

        use super::super::{NewChatDraft, PEOPLE_FIELD_TAG};
        use crate::app_state::{AppState, Mode};

        fn open(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<NewChatDraft>) {
            open_with(cx, false)
        }

        fn open_with(
            cx: &mut TestAppContext,
            invite_by_email: bool,
        ) -> (gpui_kit::AnyWindowHandle, Entity<NewChatDraft>) {
            cx.update(gpui_kit::init);
            let store = Arc::new(Store::open_in_memory().unwrap());
            crate::demo::seed(&store);
            let mode = Mode {
                demo: true,
                read_only: false,
                demo_sync: None,
                ..Default::default()
            };
            cx.update(|cx| {
                let app = cx.new(|_| {
                    let mut state = AppState::new(store, mode);
                    crate::demo::seed_directory(&mut state);
                    state
                });
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let draft = NewChatDraft::new(app, window, cx);
                        if invite_by_email {
                            draft.invite_by_email()
                        } else {
                            draft
                        }
                    })
                })
                .unwrap()
            })
        }

        #[gpui_kit::test]
        fn a_search_in_the_chats_keeps_names_exclusions_and_exact_emails(cx: &mut TestAppContext) {
            let (handle, draft) = open(cx);
            let app = draft.read_with(cx, |draft, _| draft.app.clone());
            app.update(cx, |state, _| {
                state.mode.demo = false;
                state.sidebar.chats = vec![
                    super::chat("19:a", "group", &[("me", "Me"), ("ann", "Ann Old")], 1),
                    super::chat("19:b", "group", &[("me", "Me"), ("ann", "Ann New")], 9),
                    super::chat("19:c", "group", &[("me", "Me"), ("28:bot", "Ann Bot")], 8),
                    super::chat("19:d", "group", &[("me", "Me"), ("bea", "Ann Bea")], 7),
                    super::chat("19:e", "oneOnOne", &[("me", "Me"), ("cy", "cy@x.test")], 6),
                ];
                state.directory.me = Some(super::me());
            });
            cx.update_window(handle, |_, window, cx| {
                let mut found = |query: &str, remote: Vec<super::Pick>, cx: &mut gpui_kit::App| {
                    draft.update(cx, |draft, cx| {
                        draft.search_for(query, window, cx);
                        draft.remote = remote;
                        let found = draft.results(cx).into_iter();
                        found
                            .map(|pick| (pick.user_id, pick.name))
                            .collect::<Vec<_>>()
                    })
                };
                let person = |id: &str, name: &str| (id.to_owned(), name.to_owned());
                let (ann, bea) = (person("ann", "Ann New"), person("bea", "Ann Bea"));
                let bot = person("28:bot", "Ann Bot");
                assert_eq!(found(" ANN ", vec![], cx), [ann.clone(), bot, bea.clone()]);
                // The name of an older chat finds nobody, but the directory still can.
                assert_eq!(found("old", vec![], cx), []);
                let remote = vec![super::pick("ann", "Ann Old", None)];
                assert_eq!(found("old", remote, cx), [person("ann", "Ann Old")]);
                assert_eq!(found("CY@x.test", vec![], cx), [person("cy", "cy@x.test")]);
                let chats = app.read(cx).sidebar.chats.clone();
                app.update(cx, |state, _| {
                    for index in 0..9u32 {
                        let (id, name) = (format!("other{index}"), format!("{index}cy@x.test"));
                        let members = [("me", "Me"), (id.as_str(), name.as_str())];
                        let newer = super::chat(&format!("19:{id}"), "group", &members, 20 + index);
                        state.sidebar.chats.push(newer);
                    }
                });
                let exact = found("CY@x.test", vec![], cx);
                assert_eq!(exact.len(), super::super::RESULT_LIMIT);
                assert_eq!(exact[0], person("cy", "cy@x.test"), "past the limit");
                app.update(cx, |state, _| state.sidebar.chats = chats);
                draft.update(cx, |draft, _| {
                    draft.bots = false;
                    draft.excluded = vec!["bea".into()];
                });
                assert_eq!(found("ann", vec![], cx), [ann]);
                draft.update(cx, |draft, _| {
                    draft.chips = vec![super::pick("ann", "Ann", None)]
                });
                assert_eq!(found("ann", vec![], cx), []);
            })
            .unwrap();
        }

        #[gpui_kit::test]
        fn a_floating_list_closes_outside_and_after_a_pick(cx: &mut TestAppContext) {
            let (handle, draft) = open(cx);
            draft.update(cx, |draft, cx| {
                draft.form_field = true;
                draft.floating = true;
                draft.popup_open = false;
                cx.notify();
            });
            let mut visual = VisualTestContext::from_window(handle, cx);
            let mut click = |tag: &'static str, below: f32| {
                let bounds = visual.debug_bounds(tag).expect(tag);
                let target = point(bounds.center().x, bounds.center().y + px(below));
                visual.simulate_click(target, Modifiers::default());
                visual.run_until_parked();
                draft.read_with(&visual, |draft, _| (draft.popup_open, draft.chips.len()))
            };
            assert_eq!(click(PEOPLE_FIELD_TAG, 0.), (true, 0));
            // Below the list, where nothing takes the focus.
            assert_eq!(click(PEOPLE_FIELD_TAG, 450.), (false, 0));
            assert_eq!(click(PEOPLE_FIELD_TAG, 0.), (true, 0));
            assert_eq!(click("people-field/results/0", 0.), (false, 1));
            assert_eq!(click(PEOPLE_FIELD_TAG, 0.), (true, 1));
            visual.simulate_keystrokes("escape");
            draft.read_with(cx, |draft, _| assert!(!draft.popup_open));
        }

        #[gpui_kit::test]
        fn both_placeholders_follow_the_language(cx: &mut TestAppContext) {
            use app_base::ui_locale::{LocalePreference, tr};

            let _guard = crate::i18n::locale_test_lock();
            let (_, draft) = open(cx);
            let mut shown_in = |language| {
                cx.update(|cx| {
                    let store = draft.read(cx).app.read(cx).store.clone();
                    crate::active_locale::set_preference(
                        LocalePreference::Fixed(language),
                        &store,
                        cx,
                    );
                });
                cx.update(|cx| {
                    let draft = draft.read(cx);
                    let shown = [&draft.query, &draft.name]
                        .map(|input| input.read(cx).presentation().placeholder().to_string());
                    let translated = ["new_chat.to_placeholder", "new_chat.group_name_placeholder"];
                    assert_eq!(shown, translated.map(tr));
                    shown
                })
            };
            assert_ne!(shown_in("de"), shown_in("en"));
        }

        #[gpui_kit::test]
        fn enter_adds_a_chip_and_backspace_removes_it(cx: &mut TestAppContext) {
            let (handle, draft) = open(cx);
            let names = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("mara", cx);
                    window.render_frame(cx);
                    window.press("enter", cx);
                    window.render_frame(cx);
                    let added: Vec<String> = draft
                        .read(cx)
                        .chips()
                        .iter()
                        .map(|chip| chip.name.clone())
                        .collect();
                    window.press("backspace", cx);
                    window.render_frame(cx);
                    (added, draft.read(cx).chips().len())
                })
                .unwrap();
            assert_eq!(names.0, ["Mara Lindqvist"]);
            assert_eq!(names.1, 0);
        }

        #[gpui_kit::test]
        fn a_meeting_field_adds_an_unknown_email(cx: &mut TestAppContext) {
            let (handle, draft) = open_with(cx, true);
            let chips = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("guest@example.com", cx);
                    draft.update(cx, |draft, cx| draft.on_query_changed(cx));
                    window.render_frame(cx);
                    window.press("enter", cx);
                    window.render_frame(cx);
                    draft
                        .read(cx)
                        .chips()
                        .iter()
                        .map(|chip| (chip.name.clone(), chip.mail.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert_eq!(
                chips,
                [("guest@example.com".into(), Some("guest@example.com".into()))]
            );
        }

        #[gpui_kit::test]
        fn a_meeting_field_picks_a_known_demo_address(cx: &mut TestAppContext) {
            let (handle, draft) = open_with(cx, true);
            let chips = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("mara.lindqvist@example.com", cx);
                    draft.update(cx, |draft, cx| draft.on_query_changed(cx));
                    window.render_frame(cx);
                    window.press("enter", cx);
                    window.render_frame(cx);
                    draft
                        .read(cx)
                        .chips()
                        .iter()
                        .map(|chip| (chip.user_id.clone(), chip.name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert_eq!(chips, [("demo-mara".into(), "Mara Lindqvist".into())]);
        }

        #[gpui_kit::test]
        fn a_meeting_field_hides_invite_when_directory_lookup_failed(cx: &mut TestAppContext) {
            let _guard = crate::i18n::locale_test_lock();
            app_base::ui_locale::apply_locale("en");
            let (handle, draft) = open_with(cx, true);
            let titles = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("guest@example.com", cx);
                    draft.update(cx, |draft, cx| {
                        draft.on_query_changed(cx);
                        draft.directory_ok = false;
                        draft.search_failed = false;
                        cx.notify();
                    });
                    window.render_frame(cx);
                    draft
                        .read(cx)
                        .results(cx)
                        .iter()
                        .map(super::super::result_title)
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert!(
                titles.iter().all(|title| !title.starts_with("Invite ")),
                "{titles:?}"
            );
        }

        #[gpui_kit::test]
        fn a_meeting_field_hides_invite_when_search_failed(cx: &mut TestAppContext) {
            let _guard = crate::i18n::locale_test_lock();
            app_base::ui_locale::apply_locale("en");
            let (handle, draft) = open_with(cx, true);
            let titles = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("guest@example.com", cx);
                    draft.update(cx, |draft, cx| {
                        draft.on_query_changed(cx);
                        draft.search_failed = true;
                        cx.notify();
                    });
                    window.render_frame(cx);
                    draft
                        .read(cx)
                        .results(cx)
                        .iter()
                        .map(super::super::result_title)
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert!(
                titles.iter().all(|title| !title.starts_with("Invite ")),
                "{titles:?}"
            );
        }

        #[gpui_kit::test]
        fn a_meeting_field_hides_invite_while_searching(cx: &mut TestAppContext) {
            let _guard = crate::i18n::locale_test_lock();
            app_base::ui_locale::apply_locale("en");
            let (handle, draft) = open_with(cx, true);
            let titles = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("guest@example.com", cx);
                    draft.update(cx, |draft, cx| {
                        draft.on_query_changed(cx);
                        draft.searching = true;
                        cx.notify();
                    });
                    window.render_frame(cx);
                    draft
                        .read(cx)
                        .results(cx)
                        .iter()
                        .map(super::super::result_title)
                        .collect::<Vec<_>>()
                })
                .unwrap();
            assert!(
                titles.iter().all(|title| !title.starts_with("Invite ")),
                "{titles:?}"
            );
        }

        #[gpui_kit::test]
        fn a_meeting_field_fills_mail_on_a_preloaded_chip(cx: &mut TestAppContext) {
            let (handle, draft) = open_with(cx, true);
            let mail = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| {
                        draft.set_chips(
                            vec![super::super::Pick {
                                user_id: "demo-mara".into(),
                                name: "Mara Lindqvist".into(),
                                mail: None,
                                aliases: Vec::new(),
                                organization: None,
                            }],
                            cx,
                        );
                        draft.focus_query(window, cx);
                    });
                    window.render_frame(cx);
                    window.input("mara.lindqvist@example.com", cx);
                    draft.update(cx, |draft, cx| draft.on_query_changed(cx));
                    window.render_frame(cx);
                    draft.read(cx).chips()[0].mail.clone()
                })
                .unwrap();
            assert_eq!(mail.as_deref(), Some("mara.lindqvist@example.com"));
        }

        #[gpui_kit::test]
        fn a_new_chat_does_not_add_an_unknown_email(cx: &mut TestAppContext) {
            let (handle, draft) = open_with(cx, false);
            let count = cx
                .update_window(handle, |_, window, cx| {
                    draft.update(cx, |draft, cx| draft.focus_query(window, cx));
                    window.render_frame(cx);
                    window.input("guest@example.com", cx);
                    window.render_frame(cx);
                    window.press("enter", cx);
                    window.render_frame(cx);
                    draft.read(cx).chips().len()
                })
                .unwrap();
            assert_eq!(count, 0);
        }
    }
}

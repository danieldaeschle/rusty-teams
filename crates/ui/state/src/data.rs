use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{Image, ImageFormat, RenderImage};
use store::{ChatRecord, MessageImportance, Store, is_bot_id};

use teams_core::{
    Activity, Availability, ChatSectionSettings, FolderChange, FolderSort, is_notes_chat,
};
use tokio::sync::oneshot;

use crate::avatar_image::AvatarPhoto;
use crate::backend::Engine;
use crate::runtime;
use app_base::diagnostics::SessionDiagnostics;

const FAVORITES_KIND_MARKER: &str = "favorite";
const RECENT_KIND_MARKER: &str = "recent";
const MEETING_KIND_MARKER: &str = "meeting";
const MUTED_KIND_MARKER: &str = "muted";
const PRESENCE_MAX_AGE: Duration = Duration::from_secs(60);
const PUSHED_PRESENCE_MAX_AGE: Duration = Duration::from_secs(5 * 60);
/// How long a failed read waits for the next one. Shorter than the refresh timer's period.
const PRESENCE_RETRY_AGE: Duration = Duration::from_secs(30);
const MEMBER_FACE_LIMIT: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Favorites,
    UserCreated,
    Recent,
    Meeting,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderInfo {
    pub id: String,
    pub name: String,
    pub kind: FolderKind,
    pub expanded: Option<bool>,
    /// Section menu > Sort. Only Favorites and custom sections offer it.
    pub sort: FolderSort,
    /// Section menu > View: only the unread chats are listed.
    pub unread_only: bool,
    pub conversation_ids: Vec<String>,
    pub emoji: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceKind {
    Available,
    AvailableOutOfOffice,
    Busy,
    BusyOutOfOffice,
    DoNotDisturb,
    DoNotDisturbOutOfOffice,
    Away,
    OutOfOffice,
    Offline,
    Unknown,
}

impl PresenceKind {
    pub fn label(self) -> String {
        match self {
            PresenceKind::Available => app_base::ui_locale::tr("status.available"),
            PresenceKind::AvailableOutOfOffice => {
                beside_out_of_office(&app_base::ui_locale::tr("status.available"))
            }
            PresenceKind::Busy => app_base::ui_locale::tr("status.busy"),
            PresenceKind::BusyOutOfOffice => {
                beside_out_of_office(&app_base::ui_locale::tr("status.busy"))
            }
            PresenceKind::DoNotDisturb => app_base::ui_locale::tr("status.do_not_disturb"),
            PresenceKind::DoNotDisturbOutOfOffice => {
                beside_out_of_office(&app_base::ui_locale::tr("status.do_not_disturb"))
            }
            PresenceKind::Away => app_base::ui_locale::tr("status.away"),
            PresenceKind::OutOfOffice => app_base::ui_locale::tr("state.presence.out_of_office"),
            PresenceKind::Offline => app_base::ui_locale::tr("status.offline"),
            PresenceKind::Unknown => String::new(),
        }
    }

    pub fn is_out_of_office(self) -> bool {
        matches!(
            self,
            PresenceKind::OutOfOffice
                | PresenceKind::AvailableOutOfOffice
                | PresenceKind::BusyOutOfOffice
                | PresenceKind::DoNotDisturbOutOfOffice
        )
    }

    /// Teams shows the live availability next to the out-of-office marker while the person is
    /// active. Away and offline keep the plain purple out-of-office status.
    pub fn with_out_of_office(self, out_of_office: bool) -> PresenceKind {
        match self {
            kind if !out_of_office => kind,
            PresenceKind::Available | PresenceKind::AvailableOutOfOffice => {
                PresenceKind::AvailableOutOfOffice
            }
            PresenceKind::Busy | PresenceKind::BusyOutOfOffice => PresenceKind::BusyOutOfOffice,
            PresenceKind::DoNotDisturb | PresenceKind::DoNotDisturbOutOfOffice => {
                PresenceKind::DoNotDisturbOutOfOffice
            }
            PresenceKind::OutOfOffice
            | PresenceKind::Away
            | PresenceKind::Offline
            | PresenceKind::Unknown => PresenceKind::OutOfOffice,
        }
    }

    pub fn without_out_of_office(self) -> Option<PresenceKind> {
        match self {
            PresenceKind::AvailableOutOfOffice => Some(PresenceKind::Available),
            PresenceKind::BusyOutOfOffice => Some(PresenceKind::Busy),
            PresenceKind::DoNotDisturbOutOfOffice => Some(PresenceKind::DoNotDisturb),
            PresenceKind::OutOfOffice => None,
            other if !other.is_out_of_office() => Some(other),
            _ => None,
        }
    }

    pub fn is_available(self) -> bool {
        matches!(
            self,
            PresenceKind::Available | PresenceKind::AvailableOutOfOffice
        )
    }

    fn code(self) -> &'static str {
        match self {
            PresenceKind::Available => "Available",
            PresenceKind::AvailableOutOfOffice => "AvailableOutOfOffice",
            PresenceKind::Busy => "Busy",
            PresenceKind::BusyOutOfOffice => "BusyOutOfOffice",
            PresenceKind::DoNotDisturb => "DoNotDisturb",
            PresenceKind::DoNotDisturbOutOfOffice => "DoNotDisturbOutOfOffice",
            PresenceKind::Away => "Away",
            PresenceKind::OutOfOffice => "OutOfOffice",
            PresenceKind::Offline => "Offline",
            PresenceKind::Unknown => "Unknown",
        }
    }

    fn from_code(code: &str) -> PresenceKind {
        match code {
            "Available" => PresenceKind::Available,
            "AvailableOutOfOffice" => PresenceKind::AvailableOutOfOffice,
            "Busy" => PresenceKind::Busy,
            "BusyOutOfOffice" => PresenceKind::BusyOutOfOffice,
            "DoNotDisturb" => PresenceKind::DoNotDisturb,
            "DoNotDisturbOutOfOffice" => PresenceKind::DoNotDisturbOutOfOffice,
            "Away" => PresenceKind::Away,
            "OutOfOffice" => PresenceKind::OutOfOffice,
            "Offline" => PresenceKind::Offline,
            _ => PresenceKind::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Live(PresenceKind),
    Cached(PresenceKind),
    Loading,
}

impl Presence {
    pub fn kind(self) -> PresenceKind {
        match self {
            Presence::Live(kind) | Presence::Cached(kind) => kind,
            Presence::Loading => PresenceKind::Unknown,
        }
    }
}

#[derive(Clone)]
pub enum AvatarState {
    Pending,
    Missing,
    Ready(Arc<AvatarPhoto>),
    Icon(Arc<Image>),
}

#[derive(Debug, Clone)]
pub struct ImageEntry {
    pub path: PathBuf,
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropEdge {
    Above,
    Below,
}

#[derive(Default)]
pub struct Directory {
    pub me: Option<Person>,
    pub folders: Vec<FolderInfo>,
    pub section_settings: ChatSectionSettings,
    pub pinned_channels: Vec<String>,
    pub unread_counts: HashMap<String, u32>,
    pub unread_importance: HashMap<String, MessageImportance>,
    pub avatars: HashMap<String, AvatarState>,
    pub presence: HashMap<String, (PresenceKind, Instant)>,
    pub activity: HashMap<String, Activity>,
    pub off_work: HashSet<String>,
    pub hide_offline_badge: HashSet<String>,
    pub device_types: HashMap<String, String>,
    pub last_active: HashMap<String, String>,
    pub presence_cached: HashMap<String, PresenceKind>,
    pub presence_requested: HashMap<String, Instant>,
    /// Contacts whose last read failed; what is shown for them is not fresh, whatever its time.
    pub presence_retry: HashSet<String>,
    pub presence_pending: HashSet<String>,
    pub images: HashMap<String, ImageEntry>,
    pub loops: crate::loop_content::LoopContents,
    pub images_requested: HashSet<String>,
    pub(crate) image_prefetch: Option<String>,
    /// Pictures fetched for a toast that nobody looks at yet, see [`Directory::start_quiet_image`].
    pub(crate) quiet_images: HashSet<String>,
    pub images_failed: HashMap<String, Instant>,
    pub avatars_failed: HashMap<String, Instant>,
    /// When each avatar was last asked for: a shown one is checked again after a day.
    pub(crate) avatars_asked: HashMap<String, Instant>,
    /// Avatars that need a backend fetch once the engine or personal session connects.
    pub avatars_waiting_refresh: HashSet<String>,
    pub(crate) avatar_generation: u64,
    pub(crate) avatar_applied_generation: HashMap<String, u64>,
    pub(crate) retired_avatar_textures: Vec<Arc<RenderImage>>,
    /// People of other organizations, with their organization's name when known.
    pub external: HashMap<String, Option<String>>,
    /// People with a guest account in the organization.
    pub guests: HashSet<String>,
    /// The account itself is a personal one, so other personal accounts are not external.
    pub personal_account: bool,
    /// Directory lookups of email addresses (lowercase), such as a calendar event's people.
    pub address_ids: HashMap<String, AddressLookup>,
}

const IMAGE_RETRY_AFTER: Duration = Duration::from_secs(60);
const AVATAR_CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Maximum decoded avatar photos kept in memory (with their GPU textures) before evicting
/// least-recently-painted entries; evicted avatars reload from local SQLite if shown again.
const MAX_CACHED_AVATARS: usize = 256;
/// A photo asked for this recently stays, or a message with more people than fit would load the
/// dropped ones again and again.
const AVATAR_KEPT_FOR: Duration = Duration::from_secs(5 * 60);
/// Maximum contacts kept in the periodic background presence-refresh set, as many as one request
/// takes (followed contacts are tracked separately). Somebody who is still on screen must not drop
/// out: pushed changes are read for this set only.
const MAX_TRACKED_PRESENCE: usize = chatsvc::presence::MAX_PRESENCE_IDS;
/// An address nobody had, or whose lookup failed, is asked for again after this long.
const ADDRESS_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// Where the directory lookup of one email address stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressLookup {
    Pending,
    Found(String),
    /// Nobody has the address, or the lookup failed, at this time.
    Missing(Instant),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonTag {
    External,
    Guest,
    /// Joined without an account: the name is whatever the person typed.
    Unverified,
}

impl PersonTag {
    fn label(self) -> &'static str {
        match self {
            PersonTag::External => "conversation.header.external",
            PersonTag::Guest => "calls.people.guest",
            PersonTag::Unverified => "calls.people.unverified",
        }
    }
}

impl Directory {
    pub fn is_external(&self, user_id: &str) -> bool {
        self.external.contains_key(user_id)
    }

    /// Teams' "(External)", "(Guest)" or "(Unverified)" after a name in a meeting.
    pub fn person_tag(&self, mri: &str) -> Option<PersonTag> {
        const UNVERIFIED: [&str; 3] = ["8:teamsvisitor:", "8:acs:", "8:gcch-acs:"];
        const PERSONAL_ACCOUNT: &str = "8:live:";
        const WORK_ACCOUNT: &str = "8:orgid:";
        if UNVERIFIED.iter().any(|prefix| mri.starts_with(prefix)) {
            return Some(PersonTag::Unverified);
        }
        if mri.starts_with("8:guest:") {
            return Some(PersonTag::Guest);
        }
        if mri.starts_with(PERSONAL_ACCOUNT) {
            return (!self.personal_account).then_some(PersonTag::External);
        }
        let user_id = mri.strip_prefix(WORK_ACCOUNT)?;
        if self.is_external(user_id) {
            Some(PersonTag::External)
        } else {
            self.guests.contains(user_id).then_some(PersonTag::Guest)
        }
    }

    /// `name`, cut to `limit` characters, with the tag of the person, which is never cut.
    pub fn tagged_name(&self, mri: &str, name: &str, limit: usize) -> String {
        let name = crate::notice::truncated(name, limit);
        match self.person_tag(mri) {
            Some(tag) => format!("{name} ({})", app_base::ui_locale::tr(tag.label())),
            None => name,
        }
    }

    /// [`Self::tagged_name`], with Teams' "(Edited)" after a name the person chose for the meeting.
    pub fn meeting_name(&self, mri: &str, name: &str, renamed: bool, limit: usize) -> String {
        if !renamed {
            return self.tagged_name(mri, name, limit);
        }
        let name = crate::notice::truncated(name, limit);
        let edited = app_base::ui_locale::tr("calls.people.edited");
        self.tagged_name(mri, &format!("{name} ({edited})"), usize::MAX)
    }

    pub fn avatar(&self, user_id: &str) -> Option<&AvatarState> {
        self.avatars.get(user_id)
    }

    pub fn image(&self, key: &str) -> Option<&ImageEntry> {
        self.images.get(key)
    }

    pub fn image_failed(&self, key: &str) -> bool {
        self.images_failed.contains_key(key) && !self.images.contains_key(key)
    }

    pub fn mark_image_failed(&mut self, key: &str) {
        self.images_failed.insert(key.to_owned(), Instant::now());
        self.images_requested.remove(key);
    }

    /// Whether a toast may fetch `key` on its own: only when nobody has it, fetches it or is waiting
    /// out a failure, so the quiet fetch never joins, and never shares the outcome of, a chat's.
    pub fn start_quiet_image(&mut self, key: &str) -> bool {
        !self.images.contains_key(key)
            && !self.image_in_cooldown(key)
            && !self.images_requested.contains(key)
            && self.image_prefetch.as_deref() != Some(key)
            && self.quiet_images.insert(key.to_owned())
    }

    /// Ends a toast's fetch with the stored file, if any. A chat that asked meanwhile waited on it:
    /// it gets the picture, or may ask again at once, with no cooldown. `true` when it changed.
    pub fn finish_quiet_image(&mut self, key: &str, path: Option<&Path>) -> bool {
        if !self.quiet_images.remove(key) {
            return false;
        }
        match path {
            Some(path) => {
                self.set_image(key, path);
                true
            }
            None => self.images_requested.remove(key),
        }
    }

    pub fn set_image(&mut self, key: &str, path: &Path) {
        let size = image::image_dimensions(path).ok();
        self.images.insert(
            key.to_owned(),
            ImageEntry {
                path: path.to_path_buf(),
                size,
            },
        );
    }

    pub fn image_in_cooldown(&self, key: &str) -> bool {
        self.images_failed
            .get(key)
            .is_some_and(|failed| failed.elapsed() < IMAGE_RETRY_AFTER)
    }

    pub fn next_image_prefetch(
        &mut self,
        images: &mut impl Iterator<Item = teams_core::ImageRef>,
        cached: impl Fn(&teams_core::ImageRef) -> bool,
    ) -> Option<teams_core::ImageRef> {
        if self.image_prefetch.is_some() {
            return None;
        }
        let image = images.find(|image| {
            !self.images_requested.contains(&image.url)
                && !self.image_in_cooldown(&image.url)
                && !cached(image)
        })?;
        self.image_prefetch = Some(image.url.clone());
        Some(image)
    }

    /// Only a view that joined this fetch should see a failure or load the cached result.
    pub fn finish_image_prefetch(&mut self, key: &str, succeeded: bool) -> bool {
        self.image_prefetch = None;
        let wanted = !self.images.contains_key(key) && self.images_requested.remove(key);
        if wanted && !succeeded {
            self.mark_image_failed(key);
        }
        wanted
    }

    pub fn needs_image(&self, key: &str) -> bool {
        !self.images.contains_key(key)
            && !self.image_in_cooldown(key)
            && !self.images_requested.contains(key)
    }

    pub fn needs_avatar(&self, user_id: &str) -> bool {
        let failed_recently = self
            .avatars_failed
            .get(user_id)
            .is_some_and(|failed| failed.elapsed() < IMAGE_RETRY_AFTER);
        let settled = match self.avatars.get(user_id) {
            None => false,
            Some(AvatarState::Pending) => true,
            Some(_) => self
                .avatars_asked
                .get(user_id)
                .is_none_or(|asked| asked.elapsed() < AVATAR_CHECK_EVERY),
        };
        !settled && !failed_recently
    }

    pub fn images_to_request(&mut self, keys: impl IntoIterator<Item = String>) -> Vec<String> {
        keys.into_iter()
            .filter(|key| {
                !self.images.contains_key(key)
                    && !self.image_in_cooldown(key)
                    && self.images_requested.insert(key.clone())
                    && self.image_prefetch.as_ref() != Some(key)
            })
            .collect()
    }

    pub fn missing_avatars(&self, user_ids: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut seen = HashSet::new();
        user_ids
            .into_iter()
            .filter(|user_id| self.needs_avatar(user_id) && seen.insert(user_id.clone()))
            .collect()
    }

    /// The user id found for `address`, if the directory has someone with it.
    pub fn user_id_for_address(&self, address: &str) -> Option<&str> {
        match self.address_ids.get(&address.trim().to_lowercase())? {
            AddressLookup::Found(user_id) => Some(user_id),
            AddressLookup::Pending | AddressLookup::Missing(_) => None,
        }
    }

    /// The addresses to look up now, lowercase and without repeats: never looked up, or missing for
    /// a while. Marks them as being looked up.
    pub fn addresses_to_resolve(
        &mut self,
        addresses: impl IntoIterator<Item = String>,
    ) -> Vec<String> {
        addresses
            .into_iter()
            .map(|address| address.trim().to_lowercase())
            .filter(|address| address.contains('@'))
            .filter(|address| {
                let due = match self.address_ids.get(address) {
                    None => true,
                    Some(AddressLookup::Missing(at)) => at.elapsed() >= ADDRESS_RETRY_AFTER,
                    Some(AddressLookup::Pending | AddressLookup::Found(_)) => false,
                };
                if due {
                    self.address_ids
                        .insert(address.clone(), AddressLookup::Pending);
                }
                due
            })
            .collect()
    }

    pub fn mark_avatar_failed(&mut self, user_id: &str) {
        if matches!(self.avatars.get(user_id), Some(AvatarState::Pending)) {
            self.avatars.remove(user_id);
            self.avatars_failed
                .insert(user_id.to_owned(), Instant::now());
        }
    }

    pub fn mark_avatars_pending(&mut self, user_ids: &[String]) {
        for user_id in user_ids {
            self.avatars_asked.insert(user_id.clone(), Instant::now());
            self.avatars
                .entry(user_id.clone())
                .or_insert(AvatarState::Pending);
        }
    }

    pub fn set_avatar(&mut self, user_id: &str, state: AvatarState) {
        if let Some(AvatarState::Ready(previous)) = self.avatars.insert(user_id.to_owned(), state) {
            let same = matches!(
                self.avatars.get(user_id),
                Some(AvatarState::Ready(current)) if Arc::ptr_eq(&previous, current)
            );
            if !same {
                self.retired_avatar_textures
                    .extend(previous.take_textures());
            }
        }
        self.evict_excess_avatars(user_id);
    }

    pub fn drain_retired_avatar_textures(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.retired_avatar_textures)
    }

    fn evict_excess_avatars(&mut self, keep_user_id: &str) {
        let ready_count = self
            .avatars
            .values()
            .filter(|state| matches!(state, AvatarState::Ready(_)))
            .count();
        if ready_count <= MAX_CACHED_AVATARS {
            return;
        }
        let me_id = self.me.as_ref().map(|me| me.user_id.as_str());
        let mut candidates: Vec<(u64, String)> = self
            .avatars
            .iter()
            .filter_map(|(id, state)| {
                let AvatarState::Ready(photo) = state else {
                    return None;
                };
                let recent = (self.avatars_asked.get(id))
                    .is_some_and(|asked| asked.elapsed() < AVATAR_KEPT_FOR);
                if recent || id == keep_user_id || me_id == Some(id.as_str()) {
                    return None;
                }
                Some((photo.last_used(), id.clone()))
            })
            .collect();
        let excess = ready_count - MAX_CACHED_AVATARS;
        candidates.sort_unstable_by_key(|(last_used, _)| *last_used);
        for (_, evicted_id) in candidates.into_iter().take(excess) {
            if let Some(AvatarState::Ready(photo)) = self.avatars.remove(&evicted_id) {
                self.retired_avatar_textures.extend(photo.take_textures());
            }
            self.avatars_asked.remove(&evicted_id);
        }
    }

    pub fn next_avatar_generation(&mut self) -> u64 {
        self.avatar_generation = self.avatar_generation.wrapping_add(1);
        self.avatar_generation
    }

    pub fn set_avatar_if_newer(
        &mut self,
        user_id: &str,
        state: AvatarState,
        generation: u64,
    ) -> bool {
        if self
            .avatar_applied_generation
            .get(user_id)
            .is_some_and(|applied| *applied >= generation)
        {
            return false;
        }
        self.avatar_applied_generation
            .insert(user_id.to_owned(), generation);
        self.set_avatar(user_id, state);
        true
    }

    pub fn pending_avatars(&self) -> Vec<String> {
        self.avatars
            .iter()
            .filter(|(_, state)| matches!(state, AvatarState::Pending))
            .map(|(user_id, _)| user_id.clone())
            .collect()
    }

    pub fn queue_avatars_for_refresh(&mut self, user_ids: impl IntoIterator<Item = String>) {
        self.avatars_waiting_refresh.extend(user_ids);
    }

    pub fn take_avatars_waiting_refresh(&mut self) -> Vec<String> {
        self.avatars_waiting_refresh.drain().collect()
    }

    pub fn presence_of(&self, user_id: &str) -> Presence {
        if let Some((kind, _)) = self.presence.get(user_id) {
            return Presence::Live(*kind);
        }
        match self.presence_cached.get(user_id) {
            Some(kind) => Presence::Cached(*kind),
            None if self.presence_pending.contains(user_id) => Presence::Loading,
            None => Presence::Live(PresenceKind::Unknown),
        }
    }

    pub fn badge_presence_of(&self, user_id: &str) -> Presence {
        let presence = self.presence_of(user_id);
        self.mask_offline_badge(user_id, presence)
    }

    pub fn mask_offline_badge(&self, user_id: &str, presence: Presence) -> Presence {
        if presence.kind() == PresenceKind::Offline && self.hide_offline_badge.contains(user_id) {
            Presence::Live(PresenceKind::Unknown)
        } else {
            presence
        }
    }

    pub fn set_activity(&mut self, user_id: &str, activity: Option<Activity>) -> bool {
        match activity {
            Some(activity) => self.activity.insert(user_id.to_owned(), activity) != Some(activity),
            None => self.activity.remove(user_id).is_some(),
        }
    }

    pub fn set_presence_detail(
        &mut self,
        user_id: &str,
        off_work: bool,
        last_active_at: Option<String>,
    ) -> bool {
        let off_changed = if off_work {
            self.off_work.insert(user_id.to_owned())
        } else {
            self.off_work.remove(user_id)
        };
        let last_changed = match last_active_at {
            Some(timestamp) => {
                self.last_active
                    .insert(user_id.to_owned(), timestamp.clone())
                    .as_deref()
                    != Some(timestamp.as_str())
            }
            None => self.last_active.remove(user_id).is_some(),
        };
        off_changed || last_changed
    }

    pub fn set_hide_offline_badge(&mut self, user_id: &str, hide: bool) -> bool {
        if hide {
            self.hide_offline_badge.insert(user_id.to_owned())
        } else {
            self.hide_offline_badge.remove(user_id)
        }
    }

    pub fn set_device_type(&mut self, user_id: &str, device_type: Option<String>) -> bool {
        match device_type {
            Some(device_type) if !device_type.is_empty() => {
                self.device_types
                    .insert(user_id.to_owned(), device_type.clone())
                    .as_deref()
                    != Some(device_type.as_str())
            }
            _ => self.device_types.remove(user_id).is_some(),
        }
    }

    pub fn device_type(&self, user_id: &str) -> Option<&str> {
        self.device_types.get(user_id).map(String::as_str)
    }

    pub fn status_label(&self, user_id: &str, presence: Presence) -> String {
        let kind = presence.kind();
        let base = match self.activity.get(user_id) {
            Some(activity) if matches!(presence, Presence::Live(_)) => {
                if *activity == Activity::OutOfOffice {
                    kind.label()
                } else if kind.is_out_of_office() && kind != PresenceKind::OutOfOffice {
                    activity_out_of_office_label(*activity)
                } else {
                    activity_label(*activity)
                }
            }
            _ => kind.label(),
        };
        let last_seen = self
            .last_active
            .get(user_id)
            .filter(|_| !kind.is_available())
            .and_then(|at| last_seen_label(at));
        match last_seen {
            Some(last_seen) if base.is_empty() => last_seen,
            Some(last_seen) => format!("{base} · {last_seen}"),
            None => base,
        }
    }

    pub fn load_cached_presence(&mut self, store: &Store) {
        self.presence_cached = store
            .presences()
            .unwrap_or_default()
            .into_iter()
            .map(|(user_id, code)| (user_id, PresenceKind::from_code(&code)))
            .collect();
    }

    pub fn save_presence(&self, store: &Store, user_ids: &[String]) {
        let rows: Vec<(String, String)> = user_ids
            .iter()
            .filter_map(|user_id| {
                let (kind, _) = self.presence.get(user_id)?;
                Some((user_id.clone(), kind.code().to_owned()))
            })
            .collect();
        if !rows.is_empty() {
            let _ = store.upsert_presences(&rows, chrono::Utc::now());
        }
    }

    pub fn mark_presence_pending(&mut self, user_ids: &[String]) {
        self.presence_pending.extend(user_ids.iter().cloned());
    }

    pub fn settle_presence(&mut self, user_ids: &[String]) -> bool {
        let mut loading_cleared = false;
        for user_id in user_ids {
            loading_cleared |= self.presence_pending.remove(user_id)
                && !self.presence.contains_key(user_id)
                && !self.presence_cached.contains_key(user_id);
        }
        loading_cleared
    }

    pub fn waiting_presence_ids(&self) -> Vec<String> {
        self.presence_pending.iter().cloned().collect()
    }

    pub fn set_presence(&mut self, user_id: &str, kind: PresenceKind) -> bool {
        self.presence_retry.remove(user_id);
        self.presence
            .insert(user_id.to_owned(), (kind, Instant::now()))
            .is_none_or(|(previous, _)| previous != kind)
    }

    /// Updates presence kind without advancing an existing observation timestamp (used after
    /// failed reads so stale cached engine values are not marked fresh).
    pub fn set_presence_keeping_time(&mut self, user_id: &str, kind: PresenceKind) -> bool {
        let observed = self
            .presence
            .get(user_id)
            .map_or_else(Instant::now, |(_, at)| *at);
        self.presence
            .insert(user_id.to_owned(), (kind, observed))
            .is_none_or(|(previous, _)| previous != kind)
    }

    pub fn needs_presence(&self, user_id: &str, now: Instant, pushed: bool) -> bool {
        let max_age = if pushed {
            PUSHED_PRESENCE_MAX_AGE
        } else {
            PRESENCE_MAX_AGE
        };
        if self.presence_retry.contains(user_id) {
            return self
                .presence_requested
                .get(user_id)
                .is_none_or(|at| now.duration_since(*at) >= PRESENCE_RETRY_AGE);
        }
        let fresh = |at: &Instant| now.duration_since(*at) < max_age;
        let known_fresh = self.presence.get(user_id).is_some_and(|(_, at)| fresh(at));
        let asked_fresh = self.presence_requested.get(user_id).is_some_and(fresh);
        !known_fresh && !asked_fresh
    }

    pub fn presence_pending(&self, user_id: &str) -> bool {
        self.presence_pending.contains(user_id)
    }

    pub fn stale_presence(
        &self,
        user_ids: impl IntoIterator<Item = String>,
        now: Instant,
        pushed: bool,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        user_ids
            .into_iter()
            .filter(|user_id| {
                self.needs_presence(user_id, now, pushed) && seen.insert(user_id.clone())
            })
            .collect()
    }

    pub fn requested_presence_ids(&self) -> Vec<String> {
        self.presence_requested.keys().cloned().collect()
    }

    pub fn mark_presence_requested(&mut self, user_ids: &[String], now: Instant) {
        for user_id in user_ids {
            self.presence_requested.insert(user_id.clone(), now);
            self.presence_retry.remove(user_id);
        }
        self.evict_excess_presence(user_ids);
    }

    /// A large batch goes over the limit while it is read; this brings it back.
    pub fn trim_requested_presence(&mut self) {
        self.evict_excess_presence(&[]);
    }

    fn evict_excess_presence(&mut self, keep_user_ids: &[String]) {
        if self.presence_requested.len() <= MAX_TRACKED_PRESENCE {
            return;
        }
        let me_id = self.me.as_ref().map(|me| me.user_id.as_str());
        let mut candidates: Vec<(Instant, String)> = self
            .presence_requested
            .iter()
            .filter(|(id, _)| {
                !self.presence_pending.contains(id.as_str())
                    && me_id != Some(id.as_str())
                    && !keep_user_ids.iter().any(|fresh| fresh == id.as_str())
            })
            .map(|(id, at)| (*at, id.clone()))
            .collect();
        let excess = self.presence_requested.len() - MAX_TRACKED_PRESENCE;
        candidates.sort_unstable_by_key(|(at, _)| *at);
        for (_, evicted_id) in candidates.into_iter().take(excess) {
            self.presence_requested.remove(&evicted_id);
            self.presence_retry.remove(&evicted_id);
        }
    }

    /// The read asked for at `asked` failed. A contact asked for again since is that read's.
    pub fn presence_read_failed(&mut self, user_ids: &[String], asked: Instant) {
        for user_id in user_ids {
            if self.presence_requested.get(user_id) == Some(&asked) {
                self.presence_retry.insert(user_id.clone());
            }
        }
    }

    pub fn favorites(&self) -> Option<&FolderInfo> {
        self.folders
            .iter()
            .find(|folder| folder.kind == FolderKind::Favorites)
    }

    pub fn folder_of(&self, conversation_id: &str) -> Option<&FolderInfo> {
        self.folders.iter().find(|folder| {
            folder
                .conversation_ids
                .iter()
                .any(|id| id == conversation_id)
        })
    }

    pub fn assign(&mut self, conversation_id: &str, folder_id: Option<&str>) {
        self.place(conversation_id, folder_id, None);
    }

    pub fn place(&mut self, conversation_id: &str, folder_id: Option<&str>, index: Option<usize>) {
        for folder in &mut self.folders {
            folder.conversation_ids.retain(|id| id != conversation_id);
        }
        if let Some(folder) =
            folder_id.and_then(|id| self.folders.iter_mut().find(|folder| folder.id == id))
        {
            let position = index.map_or(folder.conversation_ids.len(), |index| {
                index.min(folder.conversation_ids.len())
            });
            folder
                .conversation_ids
                .insert(position, conversation_id.to_owned());
        }
    }

    /// The `move_targets` a conversation can go to: all but the folder that holds it now.
    pub fn move_targets_for(&self, conversation_id: &str) -> Vec<(String, String)> {
        let current = self
            .folder_of(conversation_id)
            .map(|folder| folder.id.clone());
        self.move_targets()
            .into_iter()
            .filter(|(folder_id, _)| current.as_ref() != Some(folder_id))
            .collect()
    }

    /// The index a dropped chat takes beside `target_id`, counted without the dropped chat.
    pub fn drop_slot(
        &self,
        folder_id: &str,
        conversation_id: &str,
        target_id: &str,
        edge: DropEdge,
    ) -> Option<usize> {
        let target_slot = self
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)?
            .conversation_ids
            .iter()
            .filter(|id| *id != conversation_id)
            .position(|id| id == target_id)?;
        Some(match edge {
            DropEdge::Above => target_slot,
            DropEdge::Below => target_slot + 1,
        })
    }

    /// The side a drop lands on when no line was shown: below when dragged down, above when up.
    pub fn edge_from_drag_direction(
        &self,
        folder_id: &str,
        conversation_id: &str,
        target_id: &str,
    ) -> DropEdge {
        let slot = |id: &str| self.slot_of(folder_id, id);
        match (slot(conversation_id), slot(target_id)) {
            (Some(dragged_slot), Some(target_slot)) if dragged_slot < target_slot => {
                DropEdge::Below
            }
            _ => DropEdge::Above,
        }
    }

    fn slot_of(&self, folder_id: &str, conversation_id: &str) -> Option<usize> {
        self.folders
            .iter()
            .find(|folder| folder.id == folder_id)?
            .conversation_ids
            .iter()
            .position(|id| id == conversation_id)
    }

    pub fn move_targets(&self) -> Vec<(String, String)> {
        let favorites = self.favorites().map(|folder| {
            let name = crate::sidebar_model::favorites_name(&folder.name);
            (folder.id.clone(), name)
        });
        favorites
            .into_iter()
            .chain(
                self.folders
                    .iter()
                    .filter(|folder| {
                        folder.kind == FolderKind::UserCreated && !is_pending_folder(&folder.id)
                    })
                    .map(|folder| (folder.id.clone(), folder.name.clone())),
            )
            .collect()
    }

    pub fn apply_folder_change(&mut self, change: &FolderChange, created_id: &str) {
        let position =
            |folders: &[FolderInfo], id: &str| folders.iter().position(|folder| folder.id == id);
        match change {
            FolderChange::Create { name, emoji } => {
                let index = position(&self.folders, created_id).unwrap_or_else(|| {
                    self.folders
                        .iter()
                        .position(|folder| folder.kind == FolderKind::Recent)
                        .unwrap_or(0)
                });
                self.folders.retain(|folder| folder.id != created_id);
                self.folders.insert(
                    index.min(self.folders.len()),
                    FolderInfo {
                        id: created_id.to_owned(),
                        name: name.clone(),
                        kind: FolderKind::UserCreated,
                        expanded: None,
                        sort: FolderSort::Custom,
                        unread_only: false,
                        conversation_ids: Vec::new(),
                        emoji: emoji
                            .as_deref()
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned),
                    },
                );
            }
            FolderChange::Rename {
                folder_id,
                name,
                emoji,
            } => {
                if let Some(index) = position(&self.folders, folder_id) {
                    if let Some(name) = name {
                        self.folders[index].name = name.clone();
                    }
                    if let Some(emoji) = emoji {
                        self.folders[index].emoji = emoji
                            .as_deref()
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned);
                    }
                }
            }
            FolderChange::Delete { folder_id } => {
                self.folders.retain(|folder| folder.id != *folder_id)
            }
            FolderChange::Move {
                folder_id,
                target_folder_id,
            } => {
                if let (Some(source), Some(target)) = (
                    position(&self.folders, folder_id),
                    position(&self.folders, target_folder_id),
                ) {
                    let moved = self.folders.remove(source);
                    self.folders.insert(target, moved);
                }
            }
            FolderChange::Sort { folder_id, sort } => {
                if let Some(index) = position(&self.folders, folder_id) {
                    self.folders[index].sort = *sort;
                }
            }
            FolderChange::View {
                folder_id,
                unread_only,
            } => {
                if let Some(index) = position(&self.folders, folder_id) {
                    self.folders[index].unread_only = *unread_only;
                }
            }
        }
    }
}

pub const PENDING_FOLDER_PREFIX: &str = "pending-section:";

/// The empty Favorites shown before the first folder read; it is not a folder on the server.
pub const FAVORITES_PLACEHOLDER_ID: &str = "favorites";

pub fn is_pending_folder(folder_id: &str) -> bool {
    folder_id.starts_with(PENDING_FOLDER_PREFIX)
}

pub fn image_format(content_type: &str) -> ImageFormat {
    let lowered = content_type.to_ascii_lowercase();
    if lowered.contains("png") {
        ImageFormat::Png
    } else if lowered.contains("webp") {
        ImageFormat::Webp
    } else if lowered.contains("gif") {
        ImageFormat::Gif
    } else if lowered.contains("svg") {
        ImageFormat::Svg
    } else {
        ImageFormat::Jpeg
    }
}

pub fn is_one_on_one(chat: &ChatRecord) -> bool {
    chat.kind.eq_ignore_ascii_case("oneOnOne")
}

fn other_members<'a>(
    chat: &'a ChatRecord,
    me: Option<&'a Person>,
) -> impl Iterator<Item = &'a store::MemberRecord> {
    let notes = is_notes_chat(&chat.id);
    chat.members.iter().filter(move |member| {
        notes
            || match (&member.user_id, me) {
                (Some(user_id), Some(me)) => *user_id != me.user_id,
                _ => true,
            }
    })
}

pub fn first_other_user_id<'a>(chat: &'a ChatRecord, me: Option<&'a Person>) -> Option<&'a str> {
    other_members(chat, me).find_map(|member| member.user_id.as_deref())
}

pub fn others(chat: &ChatRecord, me: Option<&Person>) -> Vec<(Option<String>, String)> {
    other_members(chat, me)
        .map(|member| (member.user_id.clone(), member.display_name.clone()))
        .collect()
}

pub fn one_on_one_bot(chat: &ChatRecord, me: Option<&Person>) -> Option<(Option<String>, String)> {
    if !is_one_on_one(chat) {
        return None;
    }
    let mut iter = other_members(chat, me);
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let user_id = first.user_id.as_deref().filter(|id| is_bot_id(id))?;
    Some((Some(user_id.to_owned()), first.display_name.clone()))
}

pub fn existing_one_on_one<'chats>(
    chats: &'chats [ChatRecord],
    me: Option<&Person>,
    user_id: &str,
) -> Option<&'chats ChatRecord> {
    chats.iter().find(|chat| {
        is_one_on_one(chat)
            && other_members(chat, me).any(|member| member.user_id.as_deref() == Some(user_id))
    })
}

/// The group chat with exactly these people, the latest one first.
pub fn existing_group<'chats>(
    chats: &'chats [ChatRecord],
    me: Option<&Person>,
    user_ids: &[&str],
) -> Option<&'chats ChatRecord> {
    let wanted: HashSet<&str> = user_ids.iter().copied().collect();
    chats
        .iter()
        .filter(|chat| chat.kind.eq_ignore_ascii_case("group"))
        .filter(|chat| {
            let people: Option<HashSet<&str>> = other_members(chat, me)
                .chain(&chat.bots)
                .map(|member| member.user_id.as_deref())
                .collect();
            people.is_some_and(|people| people == wanted)
        })
        .max_by_key(|chat| chat.last_message_at)
}

pub fn face_members(chat: &ChatRecord, me: Option<&Person>) -> Vec<(Option<String>, String)> {
    other_members(chat, me)
        .take(MEMBER_FACE_LIMIT)
        .map(|member| (member.user_id.clone(), member.display_name.clone()))
        .collect()
}

pub fn me(store: &Store) -> Option<Person> {
    let user_id = store.meta("me_user_id").ok().flatten()?;
    let display_name = store
        .meta("me_display_name")
        .ok()
        .flatten()
        .unwrap_or_default();
    Some(Person {
        user_id,
        display_name,
    })
}

fn folder_kind(kind: &str) -> FolderKind {
    let lowered = kind.to_ascii_lowercase();
    if lowered.contains(FAVORITES_KIND_MARKER) {
        FolderKind::Favorites
    } else if lowered.contains(RECENT_KIND_MARKER) {
        FolderKind::Recent
    } else if lowered.contains(MEETING_KIND_MARKER) {
        FolderKind::Meeting
    } else if lowered.contains(MUTED_KIND_MARKER) {
        FolderKind::Muted
    } else {
        FolderKind::UserCreated
    }
}

/// The stored folders. Before the first folder read, an empty Favorites folder.
pub fn folders(store: &Store) -> Vec<FolderInfo> {
    let stored: Vec<FolderInfo> = store
        .folders()
        .unwrap_or_default()
        .into_iter()
        .map(|record| FolderInfo {
            kind: folder_kind(&record.kind),
            expanded: Some(record.expanded),
            sort: FolderSort::of(record.sort_type.as_deref()),
            unread_only: record.unread_only,
            id: record.id,
            name: record.name,
            conversation_ids: record.conversation_ids,
            emoji: record.emoji,
        })
        .collect();
    if !stored.is_empty() {
        return stored;
    }
    vec![FolderInfo {
        id: FAVORITES_PLACEHOLDER_ID.to_owned(),
        name: String::new(),
        kind: FolderKind::Favorites,
        expanded: None,
        sort: FolderSort::Custom,
        unread_only: false,
        conversation_ids: Vec::new(),
        emoji: None,
    }]
}

/// The glyph to show for a section's Teams emoji metadata id, when one resolves.
pub fn section_icon(emoji: Option<&str>) -> Option<&'static str> {
    let resolved = app_ui_kit::emoticons::resolve(Some(emoji?), "")?;
    Some(resolved.emoticon.unicode)
}

pub fn pinned_channels(store: &Store) -> Vec<String> {
    store.pinned_channel_ids().unwrap_or_default()
}

pub fn avatar_state_from_record(record: store::AvatarRecord, user_id: &str) -> AvatarState {
    match record.bytes {
        Some(bytes) if !bytes.is_empty() => {
            avatar_state_from(&record.content_type, bytes, is_bot_id(user_id))
        }
        _ => AvatarState::Missing,
    }
}

pub fn avatar_state_from(content_type: &str, bytes: Vec<u8>, is_bot: bool) -> AvatarState {
    if image_format(content_type) == ImageFormat::Svg {
        if is_bot {
            return AvatarState::Icon(Arc::new(Image::from_bytes(ImageFormat::Svg, bytes)));
        }
        return AvatarState::Missing;
    }
    match AvatarPhoto::from_bytes(bytes) {
        Some(photo) => AvatarState::Ready(Arc::new(photo)),
        None => AvatarState::Missing,
    }
}

pub fn unread_count(directory: &Directory, chat: &ChatRecord) -> Option<u32> {
    directory.unread_counts.get(&chat.id).copied()
}

pub fn unread_counts(engine: &Engine, chats: &[ChatRecord]) -> HashMap<String, u32> {
    engine.unread_counts(chats)
}

pub fn unread_importance_of(directory: &Directory, chat: &ChatRecord) -> MessageImportance {
    directory
        .unread_importance
        .get(&chat.id)
        .copied()
        .unwrap_or_default()
}

pub fn unread_importance(
    engine: &Engine,
    chats: &[ChatRecord],
) -> HashMap<String, MessageImportance> {
    let mut importance = engine.unread_importance(chats);
    importance.retain(|_, importance| importance.is_marked());
    importance
}

/// "Last seen 14:02", or the date before today.
fn last_seen_label(at: &str) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(at).ok()?.to_utc();
    let today = chrono::Local::now().date_naive();
    let when = crate::format::list_time_label(at, today, crate::format::Zone::Local);
    (at <= chrono::Utc::now())
        .then(|| app_base::ui_locale::tr_with("state.presence.last_seen", &[("time", &when)]))
}

pub fn presence_kind_of(availability: Availability) -> PresenceKind {
    match availability {
        Availability::Available => PresenceKind::Available,
        Availability::Busy => PresenceKind::Busy,
        Availability::DoNotDisturb => PresenceKind::DoNotDisturb,
        Availability::Away => PresenceKind::Away,
        Availability::Offline => PresenceKind::Offline,
        Availability::Unknown => PresenceKind::Unknown,
    }
}

pub fn shown_presence(
    availability: Availability,
    activity: Option<Activity>,
    out_of_office: bool,
) -> PresenceKind {
    let kind = presence_kind_of(availability);
    let out_of_office = out_of_office || activity == Some(Activity::OutOfOffice);
    kind.with_out_of_office(out_of_office)
}

pub fn activity_label(activity: Activity) -> String {
    match activity {
        Activity::InACall => app_base::ui_locale::tr("state.presence.in_call"),
        Activity::InAConferenceCall | Activity::InAMeeting => {
            app_base::ui_locale::tr("state.presence.in_meeting")
        }
        Activity::Presenting => app_base::ui_locale::tr("state.presence.presenting"),
        Activity::OutOfOffice => app_base::ui_locale::tr("state.presence.out_of_office"),
    }
}

/// "Available, Out of office", as Teams writes it.
fn beside_out_of_office(label: &str) -> String {
    let out_of_office = app_base::ui_locale::tr("state.presence.out_of_office");
    format!("{label}, {out_of_office}")
}

pub fn activity_out_of_office_label(activity: Activity) -> String {
    match activity {
        Activity::OutOfOffice => activity_label(activity),
        other => beside_out_of_office(&activity_label(other)),
    }
}

pub fn presence_activity(engine: &Engine, user_id: &str) -> Option<Activity> {
    engine
        .presence(user_id)
        .and_then(|presence| presence.activity)
        .filter(|activity| *activity != Activity::OutOfOffice)
}

pub fn presence_kind(engine: &Engine, user_id: &str) -> Option<PresenceKind> {
    engine.presence(user_id).map(|presence| {
        shown_presence(
            presence.availability,
            presence.activity,
            presence.out_of_office,
        )
    })
}

pub fn in_call(engine: &Engine, user_id: &str) -> bool {
    engine
        .presence(user_id)
        .is_some_and(|presence| presence.in_call())
}

pub type Done = oneshot::Receiver<Result<(), String>>;

fn run<F>(future: F) -> Done
where
    F: std::future::Future<Output = teams_core::Result<()>> + Send + 'static,
{
    runtime::spawn(async move { future.await.map_err(|error| error.to_string()) })
}

pub fn fetch_image(engine: &Arc<Engine>, image: teams_core::ImageRef) -> Done {
    let engine = engine.clone();
    run(async move { engine.fetch_image(&image).await.map(|_| ()) })
}

/// A card image as the engine fetches it: keyed by its URL.
pub fn card_image(url: &str) -> teams_core::ImageRef {
    teams_core::ImageRef {
        id: format!("card-{url}"),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    }
}

/// Public https card images: the engine fetches them through Teams, so their size is known and the
/// row is measured again once they are in (a picture without a height would otherwise keep the strip's).
pub fn public_card_images(
    cards: &[teams_core::AdaptiveCard],
) -> impl Iterator<Item = teams_core::ImageRef> + '_ {
    cards
        .iter()
        .flat_map(teams_core::AdaptiveCard::image_urls)
        .filter(|url| url.starts_with("https://") && !teams_core::is_account_image_url(url))
        .map(card_image)
}

/// Card images behind the Teams URL proxy or AMS: they need the account's token, so the engine fetches them.
pub fn account_card_images(
    cards: &[teams_core::AdaptiveCard],
) -> impl Iterator<Item = teams_core::ImageRef> + '_ {
    cards
        .iter()
        .flat_map(teams_core::AdaptiveCard::image_urls)
        .filter(|url| teams_core::is_account_image_url(url))
        .map(card_image)
}

/// A public picture fetched through the Teams proxy, so its size is known before it is drawn.
pub fn fetch_public_image(engine: &Arc<Engine>, image: teams_core::ImageRef) -> Done {
    let engine = engine.clone();
    run(async move { engine.fetch_public_image(&image).await.map(|_| ()) })
}

/// A public Teams emoticon image for the demo, saved in the user's cache folder; `None` when it cannot
/// be fetched (offline).
pub async fn download_demo_emoticon(url: String) -> Option<std::path::PathBuf> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .ok()?;
    let bytes = client
        .get(&url)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .await
        .ok()?;
    let stem = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    // The user's own cache folder, not the shared temp folder another user could plant files in.
    let folder = store::account::process()
        .dirs()?
        .cache_dir()
        .join("demo-emoticons");
    std::fs::create_dir_all(&folder).ok()?;
    let path = folder.join(format!("{stem:016x}.png"));
    // Written aside and renamed, so a second demo never reads a half-written file.
    let partial = folder.join(format!("{stem:016x}.{}.part", std::process::id()));
    std::fs::write(&partial, &bytes).ok()?;
    std::fs::rename(&partial, &path).ok()?;
    Some(path)
}

pub fn fetch_avatars(engine: &Arc<Engine>, user_ids: Vec<String>) -> Done {
    let engine = engine.clone();
    run(async move { engine.fetch_avatars(&user_ids).await })
}

pub fn refresh_presence(
    engine: &Arc<Engine>,
    user_ids: Vec<String>,
    log: SessionDiagnostics,
) -> Done {
    let engine = engine.clone();
    run(async move {
        let outcome = engine.refresh_presence(&user_ids).await;
        // without this line a failed read just leaves the old status standing, nobody sees it
        if let Err(error) = &outcome {
            log.record(format!(
                "presence: read of {} people failed: {error}",
                user_ids.len()
            ));
        }
        outcome
    })
}

pub fn watch_presence(engine: &Arc<Engine>, user_ids: Vec<String>) -> Done {
    let engine = engine.clone();
    run(async move { engine.watch_presence(&user_ids).await })
}

pub fn move_to_folder(
    engine: &Arc<Engine>,
    conversation_id: &str,
    folder_id: &str,
    index: Option<usize>,
) -> Done {
    let (engine, conversation_id, folder_id) = (
        engine.clone(),
        conversation_id.to_owned(),
        folder_id.to_owned(),
    );
    run(async move {
        engine
            .move_to_folder(&conversation_id, &folder_id, index)
            .await
    })
}

pub fn remove_from_folder(engine: &Arc<Engine>, conversation_id: &str, folder_id: &str) -> Done {
    let (engine, conversation_id, folder_id) = (
        engine.clone(),
        conversation_id.to_owned(),
        folder_id.to_owned(),
    );
    run(async move {
        engine
            .remove_from_folder(&conversation_id, &folder_id)
            .await
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_in_a_meeting_says_who_is_not_from_the_organization() {
        let mut directory = Directory::default();
        directory.external.insert("ann".into(), None);
        directory.guests.insert("ben".into());
        let tag = |directory: &Directory, mri: &str| directory.person_tag(mri);
        assert_eq!(tag(&directory, "8:orgid:ann"), Some(PersonTag::External));
        assert_eq!(tag(&directory, "8:orgid:ben"), Some(PersonTag::Guest));
        assert_eq!(tag(&directory, "8:orgid:cleo"), None);
        assert_eq!(tag(&directory, "8:live:dan"), Some(PersonTag::External));
        assert_eq!(
            tag(&directory, "8:teamsvisitor:1"),
            Some(PersonTag::Unverified)
        );
        directory.personal_account = true;
        assert_eq!(tag(&directory, "8:live:dan"), None);
    }

    #[test]
    fn a_toast_fetch_never_puts_the_chat_on_cooldown() {
        let mut directory = Directory::default();
        directory.images_requested.insert("visible".to_owned());
        assert!(!directory.start_quiet_image("visible"));
        directory.image_prefetch = Some("prefetch".to_owned());
        assert!(!directory.start_quiet_image("prefetch"));
        assert!(!directory.images_requested.contains("prefetch"));

        // The chat asks while the toast fetches: after a failure it may ask again at once.
        assert!(directory.start_quiet_image("emoji"));
        assert!(!directory.start_quiet_image("emoji"));
        assert_eq!(directory.images_to_request(["emoji".to_owned()]), ["emoji"]);
        assert!(directory.finish_quiet_image("emoji", None));
        assert!(!directory.image_failed("emoji"));
        assert_eq!(directory.images_to_request(["emoji".to_owned()]), ["emoji"]);

        // A failure nobody waited for changes nothing; a stored file reaches the toast.
        assert!(directory.start_quiet_image("unseen"));
        assert!(!directory.finish_quiet_image("unseen", None));
        assert!(directory.start_quiet_image("unseen"));
        assert!(directory.finish_quiet_image("unseen", Some(Path::new("/missing.png"))));
        assert!(directory.image("unseen").is_some());
    }

    #[test]
    fn public_https_card_images_are_requested_apart_from_account_ones() {
        let proxied = "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3A%2F%2Fforms.example.com%2Fbar.png&v=1";
        let card = teams_core::AdaptiveCard::parse(
            &serde_json::json!({"body": [
                {"type": "Image", "url": proxied},
                {"type": "Image", "url": "https://img.example/public.png"},
                {"type": "Image", "url": "http://img.example/plain.png"},
                {"type": "Image", "url": "data:image/png;base64,AAAA"}
            ]})
            .to_string(),
        )
        .unwrap();
        let requested: Vec<String> = public_card_images(&[card]).map(|image| image.url).collect();
        assert_eq!(requested, ["https://img.example/public.png"]);
    }

    #[test]
    fn only_card_images_behind_the_proxy_or_ams_are_requested() {
        let proxied = "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3A%2F%2Fforms.example.com%2Fbar.png&v=1";
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-example/views/imgo";
        let card = teams_core::AdaptiveCard::parse(
            &serde_json::json!({"body": [
                {"type": "Image", "url": proxied},
                {"type": "Image", "url": "https://img.example/public.png"},
                {"type": "Container", "items": [{"type": "Image", "url": ams}]}
            ]})
            .to_string(),
        )
        .unwrap();
        let requested: Vec<String> = account_card_images(&[card])
            .map(|image| image.url)
            .collect();
        assert_eq!(requested, [proxied, ams]);
    }

    #[test]
    fn an_address_is_looked_up_once_whatever_its_case() {
        let mut directory = Directory::default();
        let wanted = directory.addresses_to_resolve([
            " Mara@Example.com".to_owned(),
            "mara@example.com".to_owned(),
            "no address".to_owned(),
        ]);
        assert_eq!(wanted, vec!["mara@example.com".to_owned()]);
        assert!(
            directory
                .addresses_to_resolve(["MARA@example.com".to_owned()])
                .is_empty()
        );
        assert_eq!(directory.user_id_for_address("mara@example.com"), None);

        directory.address_ids.insert(
            "mara@example.com".to_owned(),
            AddressLookup::Found("8:orgid:mara".to_owned()),
        );
        assert_eq!(
            directory.user_id_for_address("Mara@Example.com "),
            Some("8:orgid:mara")
        );
    }

    #[test]
    fn a_missing_address_is_asked_for_again_only_after_a_while() {
        let mut directory = Directory::default();
        directory.address_ids.insert(
            "new@example.com".to_owned(),
            AddressLookup::Missing(Instant::now()),
        );
        directory.address_ids.insert(
            "old@example.com".to_owned(),
            AddressLookup::Missing(Instant::now() - ADDRESS_RETRY_AFTER),
        );
        let wanted = directory
            .addresses_to_resolve(["new@example.com".to_owned(), "old@example.com".to_owned()]);
        assert_eq!(wanted, vec!["old@example.com".to_owned()]);
        assert_eq!(
            directory.address_ids.get("old@example.com"),
            Some(&AddressLookup::Pending)
        );
    }

    #[test]
    fn out_of_office_combines_with_the_live_availability_like_teams() {
        assert_eq!(
            shown_presence(Availability::Available, None, true),
            PresenceKind::AvailableOutOfOffice
        );
        assert_eq!(
            shown_presence(Availability::Busy, Some(Activity::InACall), true),
            PresenceKind::BusyOutOfOffice
        );
        assert_eq!(
            shown_presence(Availability::DoNotDisturb, Some(Activity::Presenting), true),
            PresenceKind::DoNotDisturbOutOfOffice
        );
        assert_eq!(
            shown_presence(Availability::Away, None, true),
            PresenceKind::OutOfOffice
        );
        assert_eq!(
            shown_presence(Availability::Offline, Some(Activity::OutOfOffice), false),
            PresenceKind::OutOfOffice
        );
        assert_eq!(
            shown_presence(Availability::Available, Some(Activity::InAMeeting), false),
            PresenceKind::Available
        );
    }

    #[test]
    fn activity_wording_replaces_availability_only_for_live_presence() {
        let cases = [
            (Activity::InACall, "In a call"),
            (Activity::InAConferenceCall, "In a meeting"),
            (Activity::InAMeeting, "In a meeting"),
            (Activity::Presenting, "Presenting"),
        ];
        for (activity, label) in cases {
            let mut directory = Directory::default();
            directory.set_activity("ada", Some(activity));
            let live = Presence::Live(PresenceKind::Busy);
            assert_eq!(directory.status_label("ada", live), label);
            assert_eq!(
                directory.status_label("ada", Presence::Cached(PresenceKind::Busy)),
                "Busy"
            );
            assert_eq!(directory.status_label("bob", live), "Busy");
            assert!(directory.set_activity("ada", None));
            assert_eq!(directory.status_label("ada", live), "Busy");
        }
    }

    #[test]
    fn out_of_office_labels_combine_with_the_activity_when_live() {
        let cases = [
            (
                PresenceKind::AvailableOutOfOffice,
                None,
                "Available, Out of office",
            ),
            (
                PresenceKind::BusyOutOfOffice,
                Some(Activity::InACall),
                "In a call, Out of office",
            ),
            (
                PresenceKind::BusyOutOfOffice,
                Some(Activity::InAMeeting),
                "In a meeting, Out of office",
            ),
            (
                PresenceKind::DoNotDisturbOutOfOffice,
                Some(Activity::Presenting),
                "Presenting, Out of office",
            ),
            (
                PresenceKind::DoNotDisturbOutOfOffice,
                None,
                "Do not disturb, Out of office",
            ),
            (PresenceKind::OutOfOffice, None, "Out of office"),
        ];
        for (kind, activity, label) in cases {
            let mut directory = Directory::default();
            directory.set_activity("ada", activity);
            assert_eq!(directory.status_label("ada", Presence::Live(kind)), label);
            assert_eq!(
                directory.status_label("ada", Presence::Cached(kind)),
                kind.label()
            );
        }
    }

    fn folder(id: &str, kind: FolderKind, ids: &[&str]) -> FolderInfo {
        FolderInfo {
            id: id.into(),
            name: id.into(),
            kind,
            expanded: None,
            sort: FolderSort::Custom,
            unread_only: false,
            conversation_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            emoji: None,
        }
    }

    #[test]
    fn apply_folder_change_keeps_and_clears_section_icons() {
        let mut directory = Directory::default();
        let create = FolderChange::Create {
            name: "Work".into(),
            emoji: Some("launch".into()),
        };
        directory.apply_folder_change(&create, "work");
        assert_eq!(directory.folders[0].emoji.as_deref(), Some("launch"));
        let rename = FolderChange::Rename {
            folder_id: "work".into(),
            name: Some("Later".into()),
            emoji: Some(Some("star".into())),
        };
        directory.apply_folder_change(&rename, "");
        assert_eq!(directory.folders[0].name, "Later");
        assert_eq!(directory.folders[0].emoji.as_deref(), Some("star"));
        let icon_only = FolderChange::Rename {
            folder_id: "work".into(),
            name: None,
            emoji: Some(Some("launch".into())),
        };
        directory.apply_folder_change(&icon_only, "");
        assert_eq!(directory.folders[0].name, "Later");
        assert_eq!(directory.folders[0].emoji.as_deref(), Some("launch"));
        let clear = FolderChange::Rename {
            folder_id: "work".into(),
            name: None,
            emoji: Some(None),
        };
        directory.apply_folder_change(&clear, "");
        assert_eq!(directory.folders[0].emoji, None);
    }

    #[test]
    fn section_icons_resolve_teams_emoji_metadata_ids() {
        assert_eq!(super::section_icon(Some("launch")), Some("\u{1f680}"));
        assert_eq!(super::section_icon(Some("unknown-icon")), None);
        assert_eq!(super::section_icon(None), None);
    }

    #[test]
    fn place_puts_a_chat_at_the_slot_inside_and_across_folders() {
        let mut directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &["a", "b", "c"]),
                folder("work", FolderKind::UserCreated, &["d"]),
            ],
            ..Default::default()
        };
        directory.place("a", Some("fav"), Some(2));
        assert_eq!(directory.folders[0].conversation_ids, vec!["b", "c", "a"]);
        directory.place("d", Some("fav"), Some(0));
        assert_eq!(
            directory.folders[0].conversation_ids,
            vec!["d", "b", "c", "a"]
        );
        assert!(directory.folders[1].conversation_ids.is_empty());
        directory.place("b", Some("work"), Some(9));
        assert_eq!(directory.folders[1].conversation_ids, vec!["b"]);
    }

    #[test]
    fn drop_slot_is_above_or_below_the_target_without_the_dropped_chat() {
        let directory = Directory {
            folders: vec![folder("fav", FolderKind::Favorites, &["a", "b", "c", "d"])],
            ..Default::default()
        };
        let slot = |chat, target, edge| directory.drop_slot("fav", chat, target, edge);
        assert_eq!(slot("a", "c", DropEdge::Above), Some(1));
        assert_eq!(slot("a", "c", DropEdge::Below), Some(2));
        assert_eq!(slot("d", "b", DropEdge::Above), Some(1));
        assert_eq!(slot("d", "b", DropEdge::Below), Some(2));
        assert_eq!(slot("x", "d", DropEdge::Below), Some(4));
        assert_eq!(slot("a", "missing", DropEdge::Above), None);
        assert_eq!(directory.drop_slot("work", "a", "b", DropEdge::Above), None);
    }

    #[test]
    fn a_drop_without_a_line_lands_on_the_side_the_chat_came_from() {
        let directory = Directory {
            folders: vec![folder("fav", FolderKind::Favorites, &["a", "b", "c"])],
            ..Default::default()
        };
        let edge = |chat, target| directory.edge_from_drag_direction("fav", chat, target);
        assert_eq!(edge("a", "c"), DropEdge::Below);
        assert_eq!(edge("c", "a"), DropEdge::Above);
        assert_eq!(edge("x", "b"), DropEdge::Above);
    }

    #[test]
    fn assign_moves_a_chat_between_folders() {
        let mut directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &["a"]),
                folder("work", FolderKind::UserCreated, &["b"]),
            ],
            ..Default::default()
        };
        directory.assign("a", Some("work"));
        assert!(directory.favorites().unwrap().conversation_ids.is_empty());
        assert_eq!(directory.folders[1].conversation_ids, vec!["b", "a"]);
        directory.assign("a", None);
        assert!(directory.folder_of("a").is_none());
    }

    #[test]
    fn folder_changes_apply_locally_like_teams() {
        let mut directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &["a"]),
                folder("work", FolderKind::UserCreated, &["b"]),
                folder("todo", FolderKind::UserCreated, &[]),
                folder("recent", FolderKind::Recent, &[]),
            ],
            ..Default::default()
        };
        let order = |directory: &Directory| -> Vec<String> {
            directory
                .folders
                .iter()
                .map(|folder| folder.id.clone())
                .collect()
        };
        let move_folder = |folder_id: &str, target_folder_id: &str| FolderChange::Move {
            folder_id: folder_id.into(),
            target_folder_id: target_folder_id.into(),
        };
        directory.apply_folder_change(&move_folder("todo", "work"), "");
        assert_eq!(order(&directory), ["fav", "todo", "work", "recent"]);
        directory.apply_folder_change(&move_folder("fav", "todo"), "");
        assert_eq!(order(&directory), ["todo", "fav", "work", "recent"]);
        let rename = FolderChange::Rename {
            folder_id: "work".into(),
            name: Some("Job".into()),
            emoji: None,
        };
        directory.apply_folder_change(&rename, "");
        assert_eq!(directory.folders[2].name, "Job");
        let sort = FolderChange::Sort {
            folder_id: "work".into(),
            sort: FolderSort::MostRecent,
        };
        directory.apply_folder_change(&sort, "");
        assert_eq!(directory.folders[2].sort, FolderSort::MostRecent);
        let delete = FolderChange::Delete {
            folder_id: "work".into(),
        };
        directory.apply_folder_change(&delete, "");
        assert!(directory.folder_of("b").is_none());
    }

    #[test]
    fn created_folder_lands_before_recent_and_keeps_its_place_when_reapplied() {
        let mut directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &[]),
                folder("recent", FolderKind::Recent, &[]),
                folder("muted", FolderKind::Muted, &[]),
            ],
            ..Default::default()
        };
        let create = FolderChange::Create {
            name: "New".into(),
            emoji: None,
        };
        let pending_id = format!("{PENDING_FOLDER_PREFIX}1");
        directory.apply_folder_change(&create, &pending_id);
        directory.apply_folder_change(&create, &pending_id);
        let ids: Vec<&str> = directory
            .folders
            .iter()
            .map(|folder| folder.id.as_str())
            .collect();
        assert_eq!(ids, ["fav", pending_id.as_str(), "recent", "muted"]);
        let mut bare = Directory::default();
        bare.apply_folder_change(&create, "x");
        assert_eq!(bare.folders[0].id, "x");
    }

    #[test]
    fn favorites_come_first_and_pending_folders_are_no_move_targets() {
        let directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &[]),
                folder("work", FolderKind::UserCreated, &[]),
                folder(
                    &format!("{PENDING_FOLDER_PREFIX}1"),
                    FolderKind::UserCreated,
                    &[],
                ),
            ],
            ..Default::default()
        };
        assert_eq!(
            directory.move_targets(),
            [
                ("fav".to_owned(), "fav".to_owned()),
                ("work".to_owned(), "work".to_owned())
            ]
        );
    }

    #[test]
    fn move_targets_for_skip_the_folder_that_holds_the_conversation() {
        let directory = Directory {
            folders: vec![
                folder("fav", FolderKind::Favorites, &["channel"]),
                folder("work", FolderKind::UserCreated, &[]),
            ],
            ..Default::default()
        };
        assert_eq!(
            directory.move_targets_for("channel"),
            [("work".to_owned(), "work".to_owned())]
        );
        assert_eq!(directory.move_targets_for("other").len(), 2);
        let only_favorites = Directory {
            folders: vec![folder("fav", FolderKind::Favorites, &["channel"])],
            ..Default::default()
        };
        assert!(only_favorites.move_targets_for("channel").is_empty());
    }

    #[test]
    fn missing_avatars_skip_known_and_duplicates() {
        let mut directory = Directory::default();
        directory.set_avatar("known", AvatarState::Missing);
        let wanted = directory.missing_avatars(["known", "x", "x", "y"].map(String::from));
        assert_eq!(wanted, vec!["x", "y"]);
        directory.mark_avatars_pending(&wanted);
        assert!(directory.missing_avatars(["x".to_owned()]).is_empty());
        assert_eq!(directory.pending_avatars().len(), 2);
    }

    #[test]
    fn a_shown_avatar_is_checked_again_after_a_day_and_stays_visible() {
        let mut directory = Directory::default();
        let user = "a".to_owned();
        directory.mark_avatars_pending(std::slice::from_ref(&user));
        directory.set_avatar(&user, AvatarState::Missing);
        assert!(directory.missing_avatars([user.clone()]).is_empty());
        let Some(yesterday) = Instant::now().checked_sub(AVATAR_CHECK_EVERY) else {
            return;
        };
        directory.avatars_asked.insert(user.clone(), yesterday);
        assert_eq!(directory.missing_avatars([user.clone()]), ["a"]);
        directory.mark_avatars_pending(std::slice::from_ref(&user));
        assert!(matches!(directory.avatars[&user], AvatarState::Missing));
        assert!(directory.missing_avatars([user]).is_empty());
    }

    #[test]
    fn a_failed_avatar_is_requested_again_only_after_the_retry_delay() {
        let mut directory = Directory::default();
        directory.mark_avatars_pending(&["a".to_owned()]);
        directory.mark_avatar_failed("a");
        assert!(directory.pending_avatars().is_empty());
        assert!(directory.missing_avatars(["a".to_owned()]).is_empty());
        directory
            .avatars_failed
            .insert("a".to_owned(), Instant::now() - IMAGE_RETRY_AFTER);
        assert_eq!(directory.missing_avatars(["a".to_owned()]), vec!["a"]);
    }

    #[test]
    fn a_failed_image_is_requested_again_only_after_the_retry_delay() {
        let mut directory = Directory::default();
        assert_eq!(directory.images_to_request(["a".to_owned()]), vec!["a"]);
        directory.mark_image_failed("a");
        assert!(directory.image_in_cooldown("a"));
        assert!(directory.images_to_request(["a".to_owned()]).is_empty());
        directory
            .images_failed
            .insert("a".to_owned(), Instant::now() - IMAGE_RETRY_AFTER);
        assert!(!directory.image_in_cooldown("a"));
        assert_eq!(directory.images_to_request(["a".to_owned()]), vec!["a"]);
    }

    #[test]
    fn a_failed_image_is_only_failed_until_it_arrives() {
        let mut directory = Directory::default();
        assert!(!directory.image_failed("a"));
        directory.mark_image_failed("a");
        assert!(directory.image_failed("a"));
        directory.set_image("a", Path::new("a.png"));
        assert!(!directory.image_failed("a"));
    }

    #[test]
    fn arrival_previews_reserve_one_background_slot_and_honor_foreground_demand() {
        let mut directory = Directory::default();
        let image = |key: &str| teams_core::ImageRef {
            id: key.into(),
            url: key.into(),
            height: None,
            width: None,
            alt: None,
        };
        let mut arrivals = [image("cached"), image("first"), image("second")].into_iter();
        assert_eq!(
            directory
                .next_image_prefetch(&mut arrivals, |i| i.url == "cached")
                .unwrap()
                .url,
            "first"
        );
        assert!(
            directory
                .next_image_prefetch(&mut [image("burst")].into_iter(), |_| false)
                .is_none()
        );
        assert_eq!(
            directory.images_to_request(["first", "visible"].map(String::from)),
            ["visible"]
        );
        // The visible request shares this failure and its cooldown.
        assert!(directory.finish_image_prefetch("first", false));
        assert!(directory.image_failed("first"));
        assert!(
            directory
                .next_image_prefetch(&mut [image("first")].into_iter(), |_| false)
                .is_none()
        );
        assert!(directory.images_to_request(["first".to_owned()]).is_empty());
        assert_eq!(
            directory
                .next_image_prefetch(&mut arrivals, |_| false)
                .unwrap()
                .url,
            "second"
        );
        // An unopened preview stays disk-only. After eviction its first visible request can fetch it again.
        assert!(!directory.finish_image_prefetch("second", true));
        assert!(!directory.images_requested.contains("second"));
        assert_eq!(
            directory.images_to_request(["second".to_owned()]),
            ["second"]
        );
        // A hidden failure never puts a later foreground request on cooldown.
        directory
            .next_image_prefetch(&mut [image("hidden")].into_iter(), |_| false)
            .unwrap();
        assert!(!directory.finish_image_prefetch("hidden", false));
        assert_eq!(
            directory.images_to_request(["hidden".to_owned()]),
            ["hidden"]
        );
    }

    #[test]
    fn images_are_requested_once() {
        let mut directory = Directory::default();
        let wanted = directory.images_to_request(["a", "a", "b"].map(String::from));
        assert_eq!(wanted, vec!["a", "b"]);
        assert!(directory.images_to_request(["a".to_owned()]).is_empty());
    }

    #[test]
    fn presence_is_refetched_after_the_max_age() {
        let mut directory = Directory::default();
        let start = Instant::now();
        let wanted = directory.stale_presence(["u".to_owned()], start, false);
        assert_eq!(wanted, vec!["u"]);
        directory.mark_presence_requested(&wanted, start);
        assert!(
            directory
                .stale_presence(["u".to_owned()], start, false)
                .is_empty()
        );
        let later = start + PRESENCE_MAX_AGE + Duration::from_secs(1);
        assert_eq!(
            directory.stale_presence(["u".to_owned()], later, false),
            vec!["u"]
        );
        assert!(
            directory
                .stale_presence(["u".to_owned()], later, true)
                .is_empty()
        );
        let much_later = start + PUSHED_PRESENCE_MAX_AGE + Duration::from_secs(1);
        assert_eq!(
            directory.stale_presence(["u".to_owned()], much_later, true),
            vec!["u"]
        );
        assert_eq!(directory.presence_of("u").kind(), PresenceKind::Unknown);
    }

    #[test]
    fn a_failed_presence_read_is_tried_again_after_a_pause() {
        let mut directory = Directory::default();
        let ids = ["u".to_owned()];
        let start = Instant::now();
        directory.mark_presence_requested(&ids, start);
        directory.set_presence_keeping_time("u", PresenceKind::Away);
        directory.presence_read_failed(&ids, start);
        assert!(!directory.needs_presence("u", start + Duration::from_secs(1), true));
        let next = start + Duration::from_secs(45);
        assert!(directory.needs_presence("u", next, true));

        directory.mark_presence_requested(&ids, next);
        directory.presence_read_failed(&ids, start);
        assert!(!directory.presence_retry.contains("u"));
    }

    #[test]
    fn presence_prefers_live_over_cached_over_loading() {
        let mut directory = Directory::default();
        let ids = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        directory.mark_presence_pending(&ids);
        directory
            .presence_cached
            .insert("b".into(), PresenceKind::Away);
        directory
            .presence_cached
            .insert("c".into(), PresenceKind::Away);
        directory.set_presence("c", PresenceKind::Busy);
        assert_eq!(directory.presence_of("a"), Presence::Loading);
        assert_eq!(
            directory.presence_of("b"),
            Presence::Cached(PresenceKind::Away)
        );
        assert_eq!(
            directory.presence_of("c"),
            Presence::Live(PresenceKind::Busy)
        );
        assert!(directory.settle_presence(&ids));
        assert!(!directory.settle_presence(&ids));
        directory.mark_presence_pending(&ids[1..]);
        assert!(!directory.settle_presence(&ids[1..]));
        assert_eq!(
            directory.presence_of("a"),
            Presence::Live(PresenceKind::Unknown)
        );
    }

    #[test]
    fn presence_survives_a_restart_through_the_store() {
        let store = Store::open_in_memory().unwrap();
        let mut directory = Directory::default();
        directory.set_presence("a", PresenceKind::DoNotDisturb);
        directory.save_presence(&store, &["a".to_owned(), "missing".to_owned()]);
        let mut restarted = Directory::default();
        restarted.load_cached_presence(&store);
        assert_eq!(
            restarted.presence_of("a"),
            Presence::Cached(PresenceKind::DoNotDisturb)
        );
        assert_eq!(
            restarted.presence_of("missing"),
            Presence::Live(PresenceKind::Unknown)
        );
    }

    #[test]
    fn offline_badge_is_hidden_only_when_marked() {
        let mut directory = Directory::default();
        directory.set_presence("no-device", PresenceKind::Offline);
        directory.set_hide_offline_badge("no-device", true);
        directory.set_presence("with-device", PresenceKind::Offline);
        directory.set_presence("online", PresenceKind::Available);
        directory.set_hide_offline_badge("online", true);

        assert_eq!(
            directory.presence_of("no-device"),
            Presence::Live(PresenceKind::Offline)
        );
        assert_eq!(
            directory.badge_presence_of("no-device"),
            Presence::Live(PresenceKind::Unknown)
        );
        assert_eq!(
            directory.badge_presence_of("with-device"),
            Presence::Live(PresenceKind::Offline)
        );
        assert_eq!(
            directory.badge_presence_of("online"),
            Presence::Live(PresenceKind::Available)
        );
    }

    #[test]
    fn content_types_map_to_image_formats() {
        assert_eq!(image_format("image/png"), ImageFormat::Png);
        assert_eq!(image_format("image/jpeg"), ImageFormat::Jpeg);
        assert_eq!(image_format(""), ImageFormat::Jpeg);
    }

    fn sample_png_bytes() -> Vec<u8> {
        let mut encoded = Vec::new();
        let image = image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 40, 60, 255]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut encoded),
                image::ImageFormat::Png,
            )
            .unwrap();
        encoded
    }

    #[test]
    fn set_avatar_evicts_least_recently_used_photos_and_retires_textures() {
        let bytes = sample_png_bytes();
        let mut directory = Directory {
            me: Some(Person {
                user_id: "me".to_owned(),
                display_name: "Me".to_owned(),
            }),
            ..Default::default()
        };
        let me_photo = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
        let _ = me_photo.texture(24);
        directory.set_avatar("me", AvatarState::Ready(me_photo));

        let oldest_photo = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
        let oldest_tex_id = oldest_photo.texture(24).unwrap().image.id;
        directory.set_avatar("user-0", AvatarState::Ready(oldest_photo));

        let touched_photo = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
        let _ = touched_photo.texture(24);
        directory.set_avatar("user-1", AvatarState::Ready(Arc::clone(&touched_photo)));

        // Fill up to MAX_CACHED_AVATARS (me + user-0 + user-1 + user-2..user-254).
        for index in 2..MAX_CACHED_AVATARS - 1 {
            let photo = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
            directory.set_avatar(&format!("user-{index}"), AvatarState::Ready(photo));
        }
        assert!(directory.drain_retired_avatar_textures().is_empty());

        // Touch user-1 so user-0 stays the oldest evictable photo.
        touched_photo.touch();

        // Inserting one more photo evicts user-0 (never me, never user-1) and retires its texture.
        let extra = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
        directory.set_avatar("user-extra", AvatarState::Ready(extra));
        assert!(directory.avatar("me").is_some());
        assert!(directory.avatar("user-1").is_some());
        assert!(directory.avatar("user-extra").is_some());
        assert!(directory.avatar("user-0").is_none());
        let retired: Vec<_> = directory
            .drain_retired_avatar_textures()
            .into_iter()
            .map(|texture| texture.id)
            .collect();
        assert_eq!(retired, vec![oldest_tex_id]);

        // Replacing an existing ready avatar also retires its previous textures.
        let replacement = Arc::new(AvatarPhoto::from_bytes(bytes).unwrap());
        directory.set_avatar("user-1", AvatarState::Ready(replacement));
        assert_eq!(directory.drain_retired_avatar_textures().len(), 1);
    }

    #[test]
    fn photos_asked_for_just_now_stay_over_the_limit() {
        let bytes = sample_png_bytes();
        let mut directory = Directory::default();
        let people: Vec<String> = (0..MAX_CACHED_AVATARS + 20)
            .map(|index| format!("user-{index}"))
            .collect();
        directory.mark_avatars_pending(&people);
        for person in &people {
            let photo = Arc::new(AvatarPhoto::from_bytes(bytes.clone()).unwrap());
            directory.set_avatar(person, AvatarState::Ready(photo));
        }
        assert!(directory.missing_avatars(people).is_empty());
    }

    #[test]
    fn a_large_batch_of_contacts_is_trimmed_once_it_is_read() {
        let mut directory = Directory::default();
        let people: Vec<String> = (0..MAX_TRACKED_PRESENCE + 50)
            .map(|index| format!("user-{index}"))
            .collect();
        directory.mark_presence_pending(&people);
        directory.mark_presence_requested(&people, Instant::now());
        directory.trim_requested_presence();
        assert_eq!(directory.presence_requested.len(), people.len());
        directory.settle_presence(&people);
        directory.trim_requested_presence();
        assert_eq!(directory.presence_requested.len(), MAX_TRACKED_PRESENCE);
    }

    #[test]
    fn presence_requested_is_bounded_and_preserves_pending_and_me() {
        let mut directory = Directory {
            me: Some(Person {
                user_id: "me".to_owned(),
                display_name: "Me".to_owned(),
            }),
            ..Default::default()
        };
        let start = Instant::now();
        directory.mark_presence_requested(&["me".to_owned()], start);
        directory.mark_presence_pending(&["pending-user".to_owned()]);
        directory
            .mark_presence_requested(&["pending-user".to_owned()], start + Duration::from_secs(1));
        for index in 0..MAX_TRACKED_PRESENCE + 10 {
            directory.mark_presence_requested(
                &[format!("contact-{index}")],
                start + Duration::from_secs(2 + index as u64),
            );
        }
        assert_eq!(directory.presence_requested.len(), MAX_TRACKED_PRESENCE);
        assert!(directory.presence_requested.contains_key("me"));
        assert!(directory.presence_requested.contains_key("pending-user"));
        assert!(!directory.presence_requested.contains_key("contact-0"));
        assert!(
            directory
                .presence_requested
                .contains_key(&format!("contact-{}", MAX_TRACKED_PRESENCE + 9))
        );
    }
}

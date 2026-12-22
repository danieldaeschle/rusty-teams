use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSSet, NSString, NSURL};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptionNone, UNNotificationAttachment,
    UNNotificationCategory, UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier,
    UNNotificationDismissActionIdentifier, UNNotificationInterruptionLevel,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNTextInputNotificationAction, UNTextInputNotificationResponse,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::{BusNotification, NotificationEvent, NotificationImage};
use crate::notify::wake::Waker;

const LOGICAL_KEY_FIELD: &str = "logical_key";
const INLINE_REPLY_ACTION: &str = "inline-reply";
const DEFAULT_ACTION: &str = "default";
const CLOSED_BY_USER: u32 = 2;
const LOGICAL_HISTORY_LIMIT: usize = 200;

static MISSING_BUNDLE_LOGGED: AtomicBool = AtomicBool::new(false);
static ATTACHMENT_COUNTER: AtomicU64 = AtomicU64::new(1);

struct DelegateIvars {
    events: Mutex<Sender<NotificationEvent>>,
    waker: Waker,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present_notification(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // The app plays its own sounds via rodio (ADR 0015 / ADR 0045), so ask
            // Notification Center for banner + history only, never a second system sound.
            completion_handler
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_notification_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            if let Some(event) = response_to_event(response)
                && let Ok(sender) = self.ivars().events.lock()
                && sender.send(event).is_ok()
            {
                self.ivars().waker.wake();
            }
            completion_handler.call(());
        }
    }
);

impl NotificationDelegate {
    fn new(events: Sender<NotificationEvent>, waker: Waker) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars {
            events: Mutex::new(events),
            waker,
        });
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Published {
    logical_key: String,
    fingerprint: u64,
}

#[derive(Default)]
struct SyncState {
    by_replace: HashMap<String, Published>,
    logical_to_replace: HashMap<String, String>,
    logical_order: VecDeque<String>,
    categories: HashMap<String, Vec<(String, String)>>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SyncPlan {
    remove_ids: Vec<String>,
    publish: Vec<BusNotification>,
    categories_changed: bool,
}

impl SyncState {
    fn remember_logical(&mut self, logical_key: &str, replace_key: &str) {
        self.logical_order.retain(|known| known != logical_key);
        self.logical_order.push_back(logical_key.to_owned());
        self.logical_to_replace
            .insert(logical_key.to_owned(), replace_key.to_owned());
        while self.logical_order.len() > LOGICAL_HISTORY_LIMIT {
            if let Some(oldest) = self.logical_order.pop_front() {
                self.logical_to_replace.remove(&oldest);
            }
        }
    }

    fn forget_replace(&mut self, replace_key: &str) {
        self.logical_to_replace
            .retain(|_, kept_replace| kept_replace != replace_key);
        let logical_to_replace = &self.logical_to_replace;
        self.logical_order
            .retain(|known| logical_to_replace.contains_key(known));
    }

    fn plan(
        &mut self,
        visible: Vec<BusNotification>,
        close: Vec<String>,
        withdraw: Vec<String>,
    ) -> SyncPlan {
        let mut remove_ids = Vec::new();
        for logical in close {
            let replace_key = self
                .by_replace
                .iter()
                .find(|(_, published)| published.logical_key == logical)
                .map(|(key, _)| key.clone())
                .or_else(|| self.logical_to_replace.remove(&logical));
            if let Some(replace_key) = replace_key {
                self.by_replace.remove(&replace_key);
                self.forget_replace(&replace_key);
                remove_ids.push(replace_key);
            }
        }

        let visible_keys: HashSet<String> = visible
            .iter()
            .map(|note| note.replace_key.clone())
            .collect();
        self.by_replace.retain(|key, _| visible_keys.contains(key));

        for replace_key in withdraw {
            self.by_replace.remove(&replace_key);
            self.forget_replace(&replace_key);
            remove_ids.push(replace_key);
        }

        let mut publish = Vec::new();
        let mut categories_changed = false;
        for note in visible {
            let print = fingerprint(&note);
            if let Some(existing) = self.by_replace.get(&note.replace_key)
                && existing.fingerprint == print
                && existing.logical_key == note.logical_key
            {
                continue;
            }
            if let Some(category_id) = category_identifier(&note.actions)
                && self.categories.get(&category_id) != Some(&note.actions)
            {
                self.categories.insert(category_id, note.actions.clone());
                categories_changed = true;
            }
            self.remember_logical(&note.logical_key, &note.replace_key);
            self.by_replace.insert(
                note.replace_key.clone(),
                Published {
                    logical_key: note.logical_key.clone(),
                    fingerprint: print,
                },
            );
            publish.push(note);
        }

        // `addNotificationRequest` with the same identifier replaces any existing
        // pending or delivered entry; removing it asynchronously in the same tick can
        // race and drop the newly published notification.
        remove_ids.retain(|id| !visible_keys.contains(id));
        remove_ids.sort();
        remove_ids.dedup();
        SyncPlan {
            remove_ids,
            publish,
            categories_changed,
        }
    }
}

pub struct DesktopNotifications {
    center: Retained<UNUserNotificationCenter>,
    _delegate: Retained<NotificationDelegate>,
    events: Mutex<Receiver<NotificationEvent>>,
    state: Mutex<SyncState>,
    denied: Arc<AtomicBool>,
    waker: Waker,
}

impl DesktopNotifications {
    /// Clicks, replies, closes and denied authorization wake `waker`'s loop.
    pub fn start(waker: Waker) -> Option<Self> {
        if !has_app_bundle() {
            log_missing_bundle_once();
            return None;
        }
        // `UNUserNotificationCenter::currentNotificationCenter` throws an Objective-C
        // exception when invoked outside a bundled `.app`; `has_app_bundle()` guards it.
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let (event_tx, event_rx) = channel();
        let delegate = NotificationDelegate::new(event_tx, waker.clone());
        let delegate_proto = ProtocolObject::from_ref(&*delegate);
        center.setDelegate(Some(delegate_proto));

        let denied = Arc::new(AtomicBool::new(false));
        let denied_for_auth = denied.clone();
        let waker_for_auth = waker.clone();
        let auth_handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            if !error.is_null() {
                let error = unsafe { &*error };
                log::warn!(
                    "macOS notification authorization failed: {}",
                    error.localizedDescription()
                );
                denied_for_auth.store(true, Ordering::Relaxed);
                waker_for_auth.wake();
            } else if !granted.as_bool() {
                log::info!(
                    "macOS notification authorization denied; falling back to in-app toasts"
                );
                denied_for_auth.store(true, Ordering::Relaxed);
                waker_for_auth.wake();
            } else {
                denied_for_auth.store(false, Ordering::Relaxed);
            }
        });
        // Omit `UNAuthorizationOptions::Sound`: Rusty Teams plays its own tones via rodio.
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Badge,
            &auth_handler,
        );

        Some(Self {
            center,
            _delegate: delegate,
            events: Mutex::new(event_rx),
            state: Mutex::new(SyncState::default()),
            denied,
            waker,
        })
    }

    /// Re-checks macOS notification authorization (for example when the app becomes active)
    /// so disabling notifications in System Settings falls back to in-app toasts.
    pub fn refresh_authorization(&self) {
        let denied = self.denied.clone();
        let waker = self.waker.clone();
        let handler = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let is_denied = status == UNAuthorizationStatus::Denied;
            let was_denied = denied.swap(is_denied, Ordering::Relaxed);
            if is_denied != was_denied {
                if is_denied {
                    log::info!(
                        "macOS notifications disabled in System Settings; falling back to in-app toasts"
                    );
                } else {
                    log::info!(
                        "macOS notifications re-enabled in System Settings; resuming native alerts"
                    );
                }
                waker.wake();
            }
        });
        self.center
            .getNotificationSettingsWithCompletionHandler(&handler);
    }

    /// When macOS notification permission is denied the caller falls back to in-app toast windows.
    pub fn failed(&self) -> bool {
        self.denied.load(Ordering::Relaxed)
    }

    pub fn sync(&self, visible: Vec<BusNotification>, close: Vec<String>, withdraw: Vec<String>) {
        let (plan, categories_snapshot) = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let plan = state.plan(visible, close, withdraw);
            let categories = plan.categories_changed.then(|| state.categories.clone());
            (plan, categories)
        };

        if let Some(categories) = categories_snapshot {
            register_categories(&self.center, &categories);
        }

        if !plan.remove_ids.is_empty() {
            let identifiers: Vec<Retained<NSString>> = plan
                .remove_ids
                .iter()
                .map(|id| NSString::from_str(id))
                .collect();
            let array = NSArray::from_retained_slice(&identifiers);
            self.center
                .removeDeliveredNotificationsWithIdentifiers(&array);
            self.center
                .removePendingNotificationRequestsWithIdentifiers(&array);
        }

        for note in plan.publish {
            enqueue_notification(&self.center, &note);
        }
    }

    pub fn poll(&self) -> Vec<NotificationEvent> {
        let Ok(receiver) = self.events.lock() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        events
    }
}

impl Drop for DesktopNotifications {
    fn drop(&mut self) {
        self.center.setDelegate(None);
    }
}

fn has_app_bundle() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some()
        && bundle
            .bundleURL()
            .pathExtension()
            .is_some_and(|extension| extension.to_string().eq_ignore_ascii_case("app"))
}

fn log_missing_bundle_once() {
    if MISSING_BUNDLE_LOGGED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        log::warn!(
            "desktop notifications unavailable: process is not running from a macOS .app bundle"
        );
    }
}

fn response_to_event(response: &UNNotificationResponse) -> Option<NotificationEvent> {
    let request = response.notification().request();
    let content = request.content();
    let user_info = content.userInfo();
    let key_name = NSString::from_str(LOGICAL_KEY_FIELD);
    let logical_key = user_info
        .objectForKey(&*key_name)
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|value| value.to_string())
        .unwrap_or_else(|| request.identifier().to_string());

    let action_ns = response.actionIdentifier();
    let default_id = unsafe { UNNotificationDefaultActionIdentifier };
    let dismiss_id = unsafe { UNNotificationDismissActionIdentifier };
    if &*action_ns == default_id {
        return Some(NotificationEvent::Action {
            logical_key,
            action_id: DEFAULT_ACTION.to_owned(),
        });
    }
    if &*action_ns == dismiss_id {
        return Some(NotificationEvent::Closed {
            logical_key,
            reason: CLOSED_BY_USER,
        });
    }

    if let Some(text_response) = response.downcast_ref::<UNTextInputNotificationResponse>() {
        let text = text_response.userText().to_string();
        return (!text.trim().is_empty()).then_some(NotificationEvent::Reply { logical_key, text });
    }

    Some(NotificationEvent::Action {
        logical_key,
        action_id: action_ns.to_string(),
    })
}

fn register_categories(
    center: &UNUserNotificationCenter,
    categories: &HashMap<String, Vec<(String, String)>>,
) {
    let mut built = Vec::with_capacity(categories.len());
    let empty_intents: Retained<NSArray<NSString>> = NSArray::new();
    let reply_placeholder =
        NSString::from_str(&app_base::ui_locale::tr("notify.reply_placeholder"));
    for (category_id, actions) in categories {
        let mut un_actions: Vec<Retained<UNNotificationAction>> = Vec::with_capacity(actions.len());
        for (action_id, label) in actions {
            let identifier = NSString::from_str(action_id);
            let title = NSString::from_str(label);
            let action = if action_id == INLINE_REPLY_ACTION {
                let text_action = UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
                    &identifier,
                    &title,
                    UNNotificationActionOptionNone,
                    &title,
                    &reply_placeholder,
                );
                Retained::into_super(text_action)
            } else {
                UNNotificationAction::actionWithIdentifier_title_options(
                    &identifier,
                    &title,
                    UNNotificationActionOptionNone,
                )
            };
            un_actions.push(action);
        }
        let action_array = NSArray::from_retained_slice(&un_actions);
        let category =
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &NSString::from_str(category_id),
                &action_array,
                &empty_intents,
                UNNotificationCategoryOptions::CustomDismissAction,
            );
        built.push(category);
    }
    let category_set = NSSet::from_retained_slice(&built);
    center.setNotificationCategories(&category_set);
}

fn enqueue_notification(center: &UNUserNotificationCenter, note: &BusNotification) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&note.summary));
    content.setBody(&NSString::from_str(&note.body));
    content.setThreadIdentifier(&NSString::from_str(&note.replace_key));
    content.setInterruptionLevel(interruption_level(note.urgency));

    if let Some(category_id) = category_identifier(&note.actions) {
        content.setCategoryIdentifier(&NSString::from_str(&category_id));
    }

    let key = NSString::from_str(LOGICAL_KEY_FIELD);
    let value = NSString::from_str(&note.logical_key);
    let typed_info = NSDictionary::from_slices(&[&*key], &[&*value as &AnyObject]);
    unsafe {
        let user_info: Retained<NSDictionary> = Retained::cast_unchecked(typed_info);
        content.setUserInfo(&user_info);
    }

    let mut pending_attachment_cleanup = None;
    if let Some(path) = note.image.as_ref().and_then(write_avatar_png) {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let attachment_id = NSString::from_str("avatar");
        match unsafe {
            UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                &attachment_id,
                &url,
                None,
            )
        } {
            Ok(attachment) => {
                let attachments = NSArray::from_retained_slice(&[attachment]);
                content.setAttachments(&attachments);
                pending_attachment_cleanup = Some(path);
            }
            Err(error) => {
                log::debug!(
                    "macOS notification attachment skipped: {}",
                    error.localizedDescription()
                );
                let _ = std::fs::remove_file(path);
            }
        }
    }

    let request_id = request_identifier(note);
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(request_id),
        &content,
        None,
    );
    let handler = RcBlock::new(move |error: *mut NSError| {
        if let Some(path) = &pending_attachment_cleanup {
            // `usernoted` normally moves the file on enqueue; clean up if delivery failed
            // or if the system copied the file instead of moving it.
            let _ = std::fs::remove_file(path);
        }
        if !error.is_null() {
            let error = unsafe { &*error };
            log::warn!(
                "macOS notification delivery failed: {}",
                error.localizedDescription()
            );
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&handler));
}

fn write_avatar_png(image: &NotificationImage) -> Option<PathBuf> {
    let rgba = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())?;
    let dir = std::env::temp_dir().join("rusty-teams-notifications");
    std::fs::create_dir_all(&dir).ok()?;
    let seq = ATTACHMENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("avatar-{}-{seq}.png", std::process::id()));
    rgba.save_with_format(&path, image::ImageFormat::Png).ok()?;
    Some(path)
}

fn request_identifier(note: &BusNotification) -> &str {
    // Repeated test notifications share `conversation:test-notification`; giving each
    // one its own request identifier makes macOS present a fresh banner every click.
    if note.replace_key == "conversation:test-notification" {
        &note.logical_key
    } else {
        &note.replace_key
    }
}

fn category_identifier(actions: &[(String, String)]) -> Option<String> {
    if actions.is_empty() {
        return None;
    }
    let ids: Vec<&str> = actions.iter().map(|(id, _)| id.as_str()).collect();
    Some(format!("org.rusty-teams.actions.{}", ids.join(".")))
}

fn interruption_level(urgency: u8) -> UNNotificationInterruptionLevel {
    match urgency {
        0 => UNNotificationInterruptionLevel::Passive,
        1 => UNNotificationInterruptionLevel::Active,
        // `TimeSensitive` requires the `com.apple.developer.usernotifications.time-sensitive`
        // entitlement to break through Focus; without it macOS degrades it to `Active`.
        _ => UNNotificationInterruptionLevel::TimeSensitive,
    }
}

fn fingerprint(note: &BusNotification) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    note.logical_key.hash(&mut hasher);
    note.replace_key.hash(&mut hasher);
    note.summary.hash(&mut hasher);
    note.body.hash(&mut hasher);
    note.actions.hash(&mut hasher);
    note.urgency.hash(&mut hasher);
    note.category.hash(&mut hasher);
    if let Some(count) = note.message_count {
        count.hash(&mut hasher);
    } else {
        note.image
            .as_ref()
            .map(|image| (image.width, image.height, image.rgba.len()))
            .hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_note(id: u64, conversation: &str, body: &str) -> BusNotification {
        BusNotification {
            logical_key: format!("message:{id}"),
            message_count: Some(1),
            replace_key: format!("conversation:{conversation}"),
            summary: "Mara Lindqvist".to_owned(),
            body: body.to_owned(),
            actions: vec![
                ("mark-read".to_owned(), "Mark as read".to_owned()),
                ("inline-reply".to_owned(), "Reply".to_owned()),
            ],
            timeout_ms: 5000,
            urgency: 1,
            category: "im.received".to_owned(),
            image: None,
        }
    }

    #[test]
    fn unbundled_test_process_does_not_crash_on_start() {
        let (waker, _) = crate::notify::wake::channel();
        assert!(!has_app_bundle());
        assert!(DesktopNotifications::start(waker).is_none());
    }

    #[test]
    fn unchanged_notification_is_not_republished() {
        let mut state = SyncState::default();
        let note = sample_note(1, "chat-a", "Hello");

        let first = state.plan(vec![note.clone()], Vec::new(), Vec::new());
        assert_eq!(first.publish.len(), 1);
        assert!(first.categories_changed);

        let second = state.plan(vec![note], Vec::new(), Vec::new());
        assert!(second.publish.is_empty());
        assert!(!second.categories_changed);
    }

    #[test]
    fn late_avatar_does_not_republish_message_notification() {
        let mut state = SyncState::default();
        let mut note = sample_note(1, "chat-a", "Hello");

        let first = state.plan(vec![note.clone()], Vec::new(), Vec::new());
        assert_eq!(first.publish.len(), 1);

        note.image = Some(NotificationImage {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        });
        let second = state.plan(vec![note], Vec::new(), Vec::new());
        assert!(second.publish.is_empty());
    }

    #[test]
    fn updated_message_for_same_conversation_republishes_without_re_registering_categories() {
        let mut state = SyncState::default();
        let first_note = sample_note(1, "chat-a", "First");
        let second_note = sample_note(2, "chat-a", "Second");

        let _ = state.plan(vec![first_note], Vec::new(), Vec::new());
        let plan = state.plan(vec![second_note], Vec::new(), Vec::new());

        assert_eq!(plan.publish.len(), 1);
        assert_eq!(plan.publish[0].logical_key, "message:2");
        assert_eq!(plan.publish[0].replace_key, "conversation:chat-a");
        assert!(!plan.categories_changed);
    }

    #[test]
    fn close_and_withdraw_remove_by_replace_key() {
        let mut state = SyncState::default();
        let _ = state.plan(
            vec![sample_note(1, "chat-a", "Hello")],
            Vec::new(),
            Vec::new(),
        );

        let close_plan = state.plan(
            Vec::new(),
            vec!["message:1".to_owned()],
            vec!["conversation:chat-b".to_owned()],
        );
        assert_eq!(
            close_plan.remove_ids,
            vec!["conversation:chat-a", "conversation:chat-b"]
        );
    }

    #[test]
    fn same_tick_withdraw_and_republish_skips_async_remove() {
        let mut state = SyncState::default();
        let _ = state.plan(
            vec![sample_note(1, "chat-a", "Old")],
            Vec::new(),
            Vec::new(),
        );

        let plan = state.plan(
            vec![sample_note(2, "chat-a", "New")],
            vec!["message:1".to_owned()],
            vec!["conversation:chat-a".to_owned()],
        );
        assert!(plan.remove_ids.is_empty());
        assert_eq!(plan.publish.len(), 1);
        assert_eq!(plan.publish[0].logical_key, "message:2");
    }

    #[test]
    fn close_removes_notification_that_already_aged_out_of_visible() {
        let mut state = SyncState::default();
        let mut agent_note = sample_note(9, "ignored", "Proposal ready");
        agent_note.replace_key = "agent:9".to_owned();

        let _ = state.plan(vec![agent_note], Vec::new(), Vec::new());
        let aged = state.plan(Vec::new(), Vec::new(), Vec::new());
        assert!(aged.remove_ids.is_empty());

        let closed = state.plan(Vec::new(), vec!["message:9".to_owned()], Vec::new());
        assert_eq!(closed.remove_ids, vec!["agent:9"]);
    }

    #[test]
    fn category_identifier_is_deterministic_and_none_when_empty() {
        assert_eq!(category_identifier(&[]), None);
        assert_eq!(
            category_identifier(&[
                ("mark-read".to_owned(), "Mark as read".to_owned()),
                ("inline-reply".to_owned(), "Reply".to_owned()),
            ]),
            Some("org.rusty-teams.actions.mark-read.inline-reply".to_owned())
        );
    }

    #[test]
    fn urgency_maps_to_expected_interruption_level() {
        assert_eq!(
            interruption_level(0),
            UNNotificationInterruptionLevel::Passive
        );
        assert_eq!(
            interruption_level(1),
            UNNotificationInterruptionLevel::Active
        );
        assert_eq!(
            interruption_level(2),
            UNNotificationInterruptionLevel::TimeSensitive
        );
    }

    #[test]
    fn write_avatar_png_creates_valid_png_file() {
        let image = NotificationImage {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        };
        let path = write_avatar_png(&image).expect("png file written");
        let bytes = std::fs::read(&path).expect("png readable");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let _ = std::fs::remove_file(&path);
    }
}

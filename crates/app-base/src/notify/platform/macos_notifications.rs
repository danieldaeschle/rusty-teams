//! macOS desktop notifications through `UNUserNotificationCenter`.
//!
//! The same surface as the Linux freedesktop module (`DesktopNotifications`, `BusNotification`,
//! `NotificationEvent`), so the notification center shares one policy: what shows, when it is
//! replaced, closed or withdrawn. macOS owns the banner, its timing and the Notification Center
//! list; the app only publishes, replaces and removes.
//!
//! Needs the `.app` bundle (the bundle id is what System Settings lists). The first start asks
//! for permission. While the answer is open nothing is lost: the latest set is published once it
//! is granted. A refusal reports `failed()`, and the caller falls back to its own toast cards.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationPresentationOptions, UNNotificationRequest,
    UNNotificationResponse, UNNotificationSettings, UNTextInputNotificationAction,
    UNTextInputNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use crate::notify::wake::Waker;

const DEFAULT_ACTION: &str = "com.apple.UNNotificationDefaultActionIdentifier";
const DISMISS_ACTION: &str = "com.apple.UNNotificationDismissActionIdentifier";
/// The id of the action that carries typed text, as in `desktop_payload::action::REPLY`.
const REPLY_ACTION: &str = "inline-reply";
/// freedesktop's "dismissed by the user", which the notification center already understands.
const CLOSED_BY_USER: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusNotification {
    pub logical_key: String,
    pub message_count: Option<u32>,
    pub replace_key: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub timeout_ms: i32,
    pub urgency: u8,
    pub category: String,
    pub image: Option<NotificationImage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationEvent {
    Action {
        logical_key: String,
        action_id: String,
    },
    Reply {
        logical_key: String,
        text: String,
    },
    Closed {
        logical_key: String,
        reason: u32,
    },
}

/// Which logical key a delivered notification (by its identifier) belongs to. Shared with the
/// delegate, which gets clicks long after the call that published them.
type Routes = Arc<Mutex<HashMap<String, String>>>;

struct DelegateState {
    events: Mutex<Sender<NotificationEvent>>,
    routes: Routes,
    waker: Waker,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = DelegateState]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        // The app decides what is worth a banner, so a notification it publishes always shows,
        // also while one of its windows is in front.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            handler
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            handler: &block2::DynBlock<dyn Fn()>,
        ) {
            self.route(response);
            handler.call(());
        }
    }
);

impl Delegate {
    fn new(state: DelegateState) -> Retained<Self> {
        let this = Self::alloc().set_ivars(state);
        unsafe { msg_send![super(this), init] }
    }

    fn route(&self, response: &UNNotificationResponse) {
        let state = self.ivars();
        let identifier = response.notification().request().identifier().to_string();
        let Some(logical_key) = state
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&identifier)
            .cloned()
        else {
            return;
        };
        let action = response.actionIdentifier().to_string();
        let any: &AnyObject = response;
        let event = if let Some(typed) = any.downcast_ref::<UNTextInputNotificationResponse>() {
            NotificationEvent::Reply {
                logical_key,
                text: typed.userText().to_string(),
            }
        } else if action == DISMISS_ACTION {
            NotificationEvent::Closed {
                logical_key,
                reason: CLOSED_BY_USER,
            }
        } else {
            NotificationEvent::Action {
                logical_key,
                action_id: if action == DEFAULT_ACTION {
                    "default".to_owned()
                } else {
                    action
                },
            }
        };
        let _ = state
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(event);
        state.waker.wake();
    }
}

struct Published {
    identifier: String,
    fingerprint: u64,
}

#[derive(Default)]
struct Inner {
    /// `Ok(())` once macOS allowed notifications, `Err` with the reason when it did not.
    authorization: Option<Result<(), String>>,
    published: HashMap<String, Published>,
    categories: HashMap<String, Retained<UNNotificationCategory>>,
    /// The latest set asked for while the permission question was still open.
    waiting: Option<Vec<BusNotification>>,
}

pub struct DesktopNotifications {
    center: Retained<UNUserNotificationCenter>,
    _delegate: Retained<Delegate>,
    inner: Mutex<Inner>,
    answers: Mutex<Receiver<Result<(), String>>>,
    events: Mutex<Receiver<NotificationEvent>>,
    routes: Routes,
    logged: AtomicBool,
}

impl DesktopNotifications {
    /// Clicks, replies and dismissals wake `waker`'s loop, which then polls them.
    pub fn start(waker: Waker) -> Option<Self> {
        // The notification center aborts the process for a binary outside an `.app` bundle
        // (`cargo run`): there the app keeps drawing its own cards.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return None;
        }
        let (event_tx, event_rx) = channel();
        let routes = Routes::default();
        let delegate = Delegate::new(DelegateState {
            events: Mutex::new(event_tx),
            routes: routes.clone(),
            waker: waker.clone(),
        });
        let center = UNUserNotificationCenter::currentNotificationCenter();
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let (answer_tx, answer_rx) = channel();
        let answer_tx = Arc::new(Mutex::new(answer_tx));
        let asked = center.clone();
        let completion = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            let detail = if error.is_null() {
                String::new()
            } else {
                // SAFETY: non-null and valid for the duration of the callback.
                unsafe { &*error }.localizedDescription().to_string()
            };
            // The settings are the truth: a request answered with an error can still find the
            // app allowed (an earlier answer, or the user's choice in System Settings).
            let answer_tx = answer_tx.clone();
            let waker = waker.clone();
            let settings = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // SAFETY: valid for the duration of the callback.
                let settings = unsafe { settings.as_ref() };
                let status = settings.authorizationStatus();
                let allowed = status == UNAuthorizationStatus::Authorized
                    || status == UNAuthorizationStatus::Provisional;
                crate::diagnostics::record(format!(
                    "notifications: status {} alert style {} (asked: granted {}, {})",
                    status.0,
                    settings.alertStyle().0,
                    granted.as_bool(),
                    if detail.is_empty() {
                        "no error"
                    } else {
                        &detail
                    },
                ));
                let answer = if allowed {
                    Ok(())
                } else {
                    Err(format!(
                        "notifications are not allowed for Rusty Teams (status {}): {detail}",
                        status.0
                    ))
                };
                let _ = answer_tx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send(answer);
                waker.wake();
            });
            asked.getNotificationSettingsWithCompletionHandler(&settings);
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &completion,
        );
        Some(Self {
            center,
            _delegate: delegate,
            inner: Mutex::new(Inner::default()),
            answers: Mutex::new(answer_rx),
            events: Mutex::new(event_rx),
            routes,
            logged: AtomicBool::new(false),
        })
    }

    fn settle(&self, inner: &mut Inner) {
        if inner.authorization.is_some() {
            return;
        }
        let answer = self
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_recv();
        match answer {
            Ok(answer) => {
                inner.authorization = Some(answer);
                if inner.authorization == Some(Ok(()))
                    && let Some(waiting) = inner.waiting.take()
                {
                    self.publish(inner, waiting);
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                inner.authorization = Some(Err("the permission request was dropped".to_owned()));
            }
        }
    }

    /// `true` once macOS refused notifications, so the caller draws its own cards. While the
    /// permission question is open this stays `false`.
    pub fn failed(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.settle(&mut inner);
        let Some(Err(reason)) = &inner.authorization else {
            return false;
        };
        if !self.logged.swap(true, Ordering::Relaxed) {
            crate::diagnostics::record(format!("notifications: system banners off: {reason}"));
        }
        true
    }

    /// Banners can carry buttons and a reply field, so call and meeting alerts do not need a card.
    pub fn supports_actions(&self) -> bool {
        !self.failed()
    }

    /// Publishes `visible`, closes the notifications with the logical keys in `close`, and
    /// removes from the Notification Center the ones with the replace keys in `withdraw`.
    pub fn sync(&self, visible: Vec<BusNotification>, close: Vec<String>, withdraw: Vec<String>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.settle(&mut inner);
        let mut gone: Vec<String> = Vec::new();
        for key in &close {
            if let Some(published) = inner.published.remove(key) {
                gone.push(published.identifier);
            }
        }
        for replace_key in &withdraw {
            let identifier = identifier_for(replace_key);
            inner
                .published
                .retain(|_, published| published.identifier != identifier);
            gone.push(identifier);
        }
        self.remove(&gone);
        match &inner.authorization {
            Some(Ok(())) => self.publish(&mut inner, visible),
            Some(Err(_)) => {}
            None => inner.waiting = Some(visible),
        }
    }

    fn publish(&self, inner: &mut Inner, visible: Vec<BusNotification>) {
        let fresh: Vec<BusNotification> = visible
            .into_iter()
            .filter(|note| {
                inner
                    .published
                    .get(&note.logical_key)
                    .is_none_or(|published| published.fingerprint != fingerprint(note))
            })
            .collect();
        if fresh.is_empty() {
            return;
        }
        let mut changed_categories = false;
        for note in &fresh {
            let id = category_id(note);
            if !id.is_empty() && !inner.categories.contains_key(&id) {
                inner.categories.insert(id, category_for(note));
                changed_categories = true;
            }
        }
        if changed_categories {
            let all: Vec<Retained<UNNotificationCategory>> =
                inner.categories.values().cloned().collect();
            self.center
                .setNotificationCategories(&NSSet::from_retained_slice(&all));
        }
        for note in fresh {
            let identifier = identifier_for(&note.replace_key);
            // A newer message of the same chat replaces the banner under the same identifier.
            // The old logical key no longer leads anywhere.
            let stale: Vec<String> = inner
                .published
                .iter()
                .filter(|(key, published)| {
                    **key != note.logical_key && published.identifier == identifier
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in stale {
                inner.published.remove(&key);
            }
            self.deliver(&note, &identifier, &category_id(&note));
            self.routes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(identifier.clone(), note.logical_key.clone());
            inner.published.insert(
                note.logical_key.clone(),
                Published {
                    identifier,
                    fingerprint: fingerprint(&note),
                },
            );
        }
        let live: HashSet<&String> = inner.published.values().map(|p| &p.identifier).collect();
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|identifier, _| live.contains(identifier));
    }

    fn deliver(&self, note: &BusNotification, identifier: &str, category: &str) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&note.summary));
        content.setBody(&NSString::from_str(&note.body));
        // The app plays its own message, ring and meeting tones.
        content.setSound(None);
        if !category.is_empty() {
            content.setCategoryIdentifier(&NSString::from_str(category));
        }
        // Messages of one chat stack in Notification Center.
        content.setThreadIdentifier(&NSString::from_str(&note.replace_key));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(identifier),
            &content,
            None,
        );
        self.center
            .addNotificationRequest_withCompletionHandler(&request, None);
    }

    fn remove(&self, identifiers: &[String]) {
        if identifiers.is_empty() {
            return;
        }
        let strings: Vec<Retained<NSString>> = identifiers
            .iter()
            .map(|id| NSString::from_str(id))
            .collect();
        let array = NSArray::from_retained_slice(&strings);
        self.center
            .removeDeliveredNotificationsWithIdentifiers(&array);
        self.center
            .removePendingNotificationRequestsWithIdentifiers(&array);
    }

    pub fn poll(&self) -> Vec<NotificationEvent> {
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            self.settle(&mut inner);
        }
        let Ok(receiver) = self.events.lock() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }
}

impl Drop for DesktopNotifications {
    fn drop(&mut self) {
        self.center.setDelegate(None);
    }
}

/// The banner of a chat is replaced by its newer messages: the identifier is the replace key.
fn identifier_for(replace_key: &str) -> String {
    format!("app.rusty-teams.{replace_key}")
}

fn fingerprint(note: &BusNotification) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    note.logical_key.hash(&mut hasher);
    note.replace_key.hash(&mut hasher);
    note.summary.hash(&mut hasher);
    note.body.hash(&mut hasher);
    note.actions.hash(&mut hasher);
    note.category.hash(&mut hasher);
    // Bundled messages can read the same when previews are off.
    note.message_count.hash(&mut hasher);
    hasher.finish()
}

/// One category per set of buttons and labels. Empty when the notification has none.
fn category_id(note: &BusNotification) -> String {
    if note.actions.is_empty() {
        return String::new();
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    note.actions.hash(&mut hasher);
    format!("app.rusty-teams.actions.{:016x}", hasher.finish())
}

fn category_for(note: &BusNotification) -> Retained<UNNotificationCategory> {
    let actions: Vec<Retained<UNNotificationAction>> = note
        .actions
        .iter()
        .map(|(id, label)| {
            let (id, label) = (NSString::from_str(id), NSString::from_str(label));
            if id.to_string() == REPLY_ACTION {
                UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
                    &id,
                    &label,
                    UNNotificationActionOptions::empty(),
                    &label,
                    &NSString::from_str(""),
                )
                .into_super()
            } else {
                let options = match id.to_string().as_str() {
                    // Joining or accepting brings the call window up.
                    "accept-audio" | "accept-video" | "join" => UNNotificationActionOptions::Foreground,
                    _ => UNNotificationActionOptions::empty(),
                };
                UNNotificationAction::actionWithIdentifier_title_options(&id, &label, options)
            }
        })
        .collect();
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(&category_id(note)),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        // Swiping a reminder away reaches the app as `Closed`, as on Linux.
        UNNotificationCategoryOptions::CustomDismissAction,
    )
}

/// There is no desktop-wide Do Not Disturb query that works without Focus entitlements:
/// macOS holds banners back itself while a Focus is on.
pub fn notifications_inhibited() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(key: &str, body: &str) -> BusNotification {
        BusNotification {
            logical_key: key.to_owned(),
            message_count: Some(1),
            replace_key: "conversation:1".to_owned(),
            summary: "Ada".to_owned(),
            body: body.to_owned(),
            actions: vec![("mark-read".to_owned(), "Mark read".to_owned())],
            timeout_ms: 0,
            urgency: 1,
            category: "im.received".to_owned(),
            image: None,
        }
    }

    #[test]
    fn the_same_content_has_the_same_fingerprint() {
        assert_eq!(
            fingerprint(&note("message:1", "hi")),
            fingerprint(&note("message:1", "hi"))
        );
        assert_ne!(
            fingerprint(&note("message:1", "hi")),
            fingerprint(&note("message:1", "hello"))
        );
    }

    #[test]
    fn buttons_share_a_category_and_no_buttons_have_none() {
        assert_eq!(
            category_id(&note("message:1", "a")),
            category_id(&note("message:2", "b"))
        );
        let mut plain = note("message:1", "a");
        plain.actions.clear();
        assert_eq!(category_id(&plain), "");
    }

    #[test]
    fn a_chat_keeps_one_identifier() {
        assert_eq!(
            identifier_for("conversation:1"),
            "app.rusty-teams.conversation:1"
        );
    }
}

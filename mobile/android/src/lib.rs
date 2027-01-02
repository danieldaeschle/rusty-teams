//! Experimental Android entrypoint for Rusty Teams Mobile (Part of #791).
//!
//! Renders a native GPUI Mobile (Vulkan / wgpu) app with:
//! - Shared core crate linkage (`session`, `chatsvc`, `store`, `teams-core`)
//! - Embedded desktop Material Symbols SVGs + Rusty Teams logo
//! - **Chats list** with circular avatars & clean preview truncation
//! - Full-screen **Conversation view** (hides bottom nav bar when a chat is open)
//! - Interactive **Message composer** backed by `GpuiInputActivity` soft keyboard
//! - **Activity** feed and **Settings** tabs

#[cfg(target_os = "android")]
extern crate gpui_mobile;

use std::borrow::Cow;
#[cfg(target_os = "android")]
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
#[cfg(target_os = "android")]
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "android")]
use std::time::Duration;

use gpui::{
    App, AssetSource, Context, Result, SharedString, Window, div, img, prelude::*, px, rgb, svg,
};

#[cfg(target_os = "android")]
static APP_STARTED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static CAN_GO_BACK: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static BACK_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static PENDING_JAVA_ACTION: AtomicU8 = AtomicU8::new(0);
#[cfg(target_os = "android")]
static INSET_TOP_BITS: AtomicU32 = AtomicU32::new(0x4210_0000); // 36.0f32 default
#[cfg(target_os = "android")]
static INSET_BOTTOM_BITS: AtomicU32 = AtomicU32::new(0x4180_0000); // 16.0f32 default
#[cfg(target_os = "android")]
static INSET_IME_BITS: AtomicU32 = AtomicU32::new(0);
#[cfg(target_os = "android")]
static INSET_DIRTY: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static IME_EVENTS: Mutex<Vec<ImeAction>> = Mutex::new(Vec::new());
#[cfg(target_os = "android")]
static IME_DIRTY: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static PULL_REFRESH_DIRTY: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "android")]
enum ImeAction {
    Composing(String),
    Commit(String),
    Backspace,
    Enter,
}
#[cfg(target_os = "android")]
static DATA_DIR: OnceLock<String> = OnceLock::new();
#[cfg(target_os = "android")]
static SIGN_IN_EVENT: Mutex<Option<(String, String, String)>> = Mutex::new(None);
#[cfg(target_os = "android")]
static SIGN_IN_DIRTY: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static PENDING_SYNC_ARG: Mutex<Option<String>> = Mutex::new(None);
#[cfg(target_os = "android")]
static SYNC_EVENTS: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
#[cfg(target_os = "android")]
static SYNC_DIRTY: AtomicBool = AtomicBool::new(false);

const META_ACCOUNT_MODE: &str = "mobile_account_mode";
const META_ACCOUNT_HOST: &str = "mobile_account_host";
const META_ACCOUNT_LABEL: &str = "mobile_account_label";
const META_CACHED_CHATS: &str = "mobile_cached_chats_json";
const META_CACHED_ACTIVITY: &str = "mobile_cached_activity_json";
const META_SHOW_PREVIEWS: &str = "mobile_show_previews";
const META_SHOW_TIMESTAMPS: &str = "mobile_show_timestamps";
const META_SHOW_FAVORITES: &str = "mobile_show_favorites";
const META_DENSITY: &str = "mobile_density";
const META_READ_RECEIPTS: &str = "mobile_read_receipts";
const META_ENTER_TO_SEND: &str = "mobile_enter_to_send";
const META_ACCENT: &str = "mobile_accent";

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct WireChat {
    id: String,
    title: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    time: String,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    meeting: bool,
    #[serde(default)]
    request: bool,
    #[serde(default, rename = "peerMri")]
    peer_mri: String,
    #[serde(default, rename = "avatarPath")]
    avatar_path: String,
    #[serde(default)]
    presence: String,
    #[serde(default)]
    device: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct WireMessage {
    #[serde(default)]
    id: String,
    sender: String,
    text: String,
    #[serde(default)]
    time: String,
    #[serde(default)]
    own: bool,
    #[serde(default, rename = "imagePath")]
    image_path: String,
    #[serde(default)]
    attachment: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct WireActivity {
    #[serde(default)]
    title: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    time: String,
    #[serde(default)]
    unread: bool,
}

#[cfg(target_os = "android")]
enum SyncEvent {
    Chats(String),
    Messages(String, String),
    Activity(String),
    ReadReceipts(bool),
    Error(String),
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnBackPressed(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) -> u8 {
    if CAN_GO_BACK.load(Ordering::SeqCst) {
        BACK_REQUESTED.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeSetSafeInsets(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    top_dp: f32,
    bottom_dp: f32,
    ime_dp: f32,
) {
    if top_dp.is_finite() && top_dp >= 0.0 {
        INSET_TOP_BITS.store(top_dp.to_bits(), Ordering::SeqCst);
    }
    if bottom_dp.is_finite() && bottom_dp >= 0.0 {
        INSET_BOTTOM_BITS.store(bottom_dp.to_bits(), Ordering::SeqCst);
    }
    if ime_dp.is_finite() && ime_dp >= 0.0 {
        let prev = f32::from_bits(INSET_IME_BITS.swap(ime_dp.to_bits(), Ordering::SeqCst));
        if (prev - ime_dp).abs() > 1.0 {
            INSET_DIRTY.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnImeText(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    kind: i32,
    text: ::jni::objects::JString,
) {
    let action = match kind {
        0 => match env.get_string(&text) {
            Ok(val) => ImeAction::Composing(val.to_string_lossy().into_owned()),
            Err(_) => return,
        },
        1 => match env.get_string(&text) {
            Ok(val) => ImeAction::Commit(val.to_string_lossy().into_owned()),
            Err(_) => return,
        },
        2 => ImeAction::Backspace,
        3 => ImeAction::Enter,
        _ => return,
    };
    if let Ok(mut q) = IME_EVENTS.lock() {
        q.push(action);
        IME_DIRTY.store(true, Ordering::SeqCst);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeSetDataDir(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    path: ::jni::objects::JString,
) {
    if let Ok(value) = env.get_string(&path) {
        let dir = value.to_string_lossy().into_owned();
        if !dir.is_empty() {
            let _ = DATA_DIR.set(dir);
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeTakeAction(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) -> i32 {
    let action = PENDING_JAVA_ACTION.swap(0, Ordering::SeqCst) as i32;
    if action != 0 {
        log::info!("nativeTakeAction -> {action}");
    }
    action
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnSignInResult(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    mode: ::jni::objects::JString,
    ok: u8,
    host: ::jni::objects::JString,
    label: ::jni::objects::JString,
) {
    if ok == 0 {
        return;
    }
    let Ok(mode_val) = env.get_string(&mode) else {
        return;
    };
    let Ok(host_val) = env.get_string(&host) else {
        return;
    };
    let Ok(label_val) = env.get_string(&label) else {
        return;
    };
    let mode_str = mode_val.to_string_lossy().into_owned();
    let host_str = host_val.to_string_lossy().into_owned();
    let label_str = label_val.to_string_lossy().into_owned();
    if label_str.is_empty() {
        return;
    }
    log::info!("sign-in confirmed: mode={mode_str} host={host_str}");
    if let Ok(mut slot) = SIGN_IN_EVENT.lock() {
        *slot = Some((mode_str, host_str, label_str));
        SIGN_IN_DIRTY.store(true, Ordering::SeqCst);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeGetSyncArg<'a>(
    env: ::jni::JNIEnv<'a>,
    _class: ::jni::objects::JClass<'a>,
) -> ::jni::objects::JString<'a> {
    let val = PENDING_SYNC_ARG
        .lock()
        .ok()
        .and_then(|mut s| s.take())
        .unwrap_or_default();
    env.new_string(val)
        .unwrap_or_else(|_| env.new_string("").expect("empty jstring"))
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnSyncChats(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    json: ::jni::objects::JString,
) {
    if let Ok(val) = env.get_string(&json) {
        let s = val.to_string_lossy().into_owned();
        if let Ok(mut q) = SYNC_EVENTS.lock() {
            q.push(SyncEvent::Chats(s));
            SYNC_DIRTY.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnSyncMessages(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    conv_id: ::jni::objects::JString,
    json: ::jni::objects::JString,
) {
    let Ok(c) = env.get_string(&conv_id) else {
        return;
    };
    let Ok(j) = env.get_string(&json) else {
        return;
    };
    if let Ok(mut q) = SYNC_EVENTS.lock() {
        q.push(SyncEvent::Messages(
            c.to_string_lossy().into_owned(),
            j.to_string_lossy().into_owned(),
        ));
        SYNC_DIRTY.store(true, Ordering::SeqCst);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeRequestRefresh(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    PULL_REFRESH_DIRTY.store(true, Ordering::SeqCst);
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnSyncActivity(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    json: ::jni::objects::JString,
) {
    if let Ok(val) = env.get_string(&json) {
        let s = val.to_string_lossy().into_owned();
        if let Ok(mut q) = SYNC_EVENTS.lock() {
            q.push(SyncEvent::Activity(s));
            SYNC_DIRTY.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnReadReceipts(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    enabled: i32,
) {
    if let Ok(mut q) = SYNC_EVENTS.lock() {
        q.push(SyncEvent::ReadReceipts(enabled != 0));
        SYNC_DIRTY.store(true, Ordering::SeqCst);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeOnSyncError(
    mut env: ::jni::JNIEnv,
    _class: ::jni::objects::JClass,
    message: ::jni::objects::JString,
) {
    if let Ok(val) = env.get_string(&message) {
        let s = val.to_string_lossy().into_owned();
        if let Ok(mut q) = SYNC_EVENTS.lock() {
            q.push(SyncEvent::Error(s));
            SYNC_DIRTY.store(true, Ordering::SeqCst);
        }
    }
}

fn safe_insets_dp() -> (f32, f32, f32) {
    #[cfg(target_os = "android")]
    {
        let top = f32::from_bits(INSET_TOP_BITS.load(Ordering::SeqCst)).clamp(24.0, 64.0);
        let bottom = f32::from_bits(INSET_BOTTOM_BITS.load(Ordering::SeqCst)).clamp(0.0, 48.0);
        let ime = f32::from_bits(INSET_IME_BITS.load(Ordering::SeqCst)).clamp(0.0, 520.0);
        (top, bottom, ime)
    }
    #[cfg(not(target_os = "android"))]
    {
        (36.0, 16.0, 0.0)
    }
}

#[cfg(target_os = "android")]
use gpui::{Application, KeyDownEvent, WindowOptions};
#[cfg(target_os = "android")]
use gpui_mobile::android::jni;

struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/chats.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/chat_bubble.svg"
            )),
            "icons/chats_fill.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/chat_bubble_fill.svg"
            )),
            "icons/activity.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/notifications.svg"
            )),
            "icons/activity_fill.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/notifications_fill.svg"
            )),
            "icons/settings.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/settings.svg"
            )),
            "icons/back.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/arrow_back.svg"
            )),
            "icons/call.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/call.svg"
            )),
            "icons/videocam.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/videocam.svg"
            )),
            "icons/refresh.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/refresh.svg"
            )),
            "icons/send.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/send.svg"
            )),
            "icons/search.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/search.svg"
            )),
            "icons/close.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/close.svg"
            )),
            "icons/mail.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/mail.svg"
            )),
            "icons/chevron_right.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/chevron_right.svg"
            )),
            "icons/lock.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/lock.svg"
            )),
            "icons/info.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/info.svg"
            )),
            "icons/palette.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/palette.svg"
            )),
            "icons/database.svg" => Some(include_bytes!(
                "../../../crates/app/assets/symbols/database.svg"
            )),
            "icons/logo.png" => Some(include_bytes!(
                "../../../crates/app/assets/icon/teams-fast-256.png"
            )),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![
            "icons/chats.svg".into(),
            "icons/chats_fill.svg".into(),
            "icons/activity.svg".into(),
            "icons/activity_fill.svg".into(),
            "icons/settings.svg".into(),
            "icons/back.svg".into(),
            "icons/call.svg".into(),
            "icons/videocam.svg".into(),
            "icons/refresh.svg".into(),
            "icons/send.svg".into(),
            "icons/search.svg".into(),
            "icons/close.svg".into(),
            "icons/mail.svg".into(),
            "icons/chevron_right.svg".into(),
            "icons/lock.svg".into(),
            "icons/info.svg".into(),
            "icons/palette.svg".into(),
            "icons/database.svg".into(),
            "icons/logo.png".into(),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatFilter {
    All,
    Unread,
    Meetings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccentColor {
    Copper,
    Indigo,
    Emerald,
    Slate,
}

impl AccentColor {
    const ALL: [AccentColor; 4] = [
        AccentColor::Copper,
        AccentColor::Indigo,
        AccentColor::Emerald,
        AccentColor::Slate,
    ];

    fn from_key(key: &str) -> Self {
        match key {
            "indigo" => AccentColor::Indigo,
            "emerald" => AccentColor::Emerald,
            "slate" => AccentColor::Slate,
            _ => AccentColor::Copper,
        }
    }

    fn key(self) -> &'static str {
        match self {
            AccentColor::Copper => "copper",
            AccentColor::Indigo => "indigo",
            AccentColor::Emerald => "emerald",
            AccentColor::Slate => "slate",
        }
    }

    fn label(self) -> &'static str {
        match self {
            AccentColor::Copper => "Copper",
            AccentColor::Indigo => "Indigo",
            AccentColor::Emerald => "Emerald",
            AccentColor::Slate => "Slate",
        }
    }

    fn primary(self) -> u32 {
        match self {
            AccentColor::Copper => 0xD96B2B,
            AccentColor::Indigo => 0x5B5FC7,
            AccentColor::Emerald => 0x2E8B57,
            AccentColor::Slate => 0x5E6D8A,
        }
    }

    fn light(self) -> u32 {
        match self {
            AccentColor::Copper => 0xF58A4B,
            AccentColor::Indigo => 0x9094F0,
            AccentColor::Emerald => 0x62C48A,
            AccentColor::Slate => 0x9CB0D4,
        }
    }

    fn tint(self) -> u32 {
        match self {
            AccentColor::Copper => 0x3A261A,
            AccentColor::Indigo => 0x232445,
            AccentColor::Emerald => 0x1A3327,
            AccentColor::Slate => 0x222938,
        }
    }

    fn bubble(self) -> u32 {
        match self {
            AccentColor::Copper => 0x4E2E1B,
            AccentColor::Indigo => 0x2D3066,
            AccentColor::Emerald => 0x1E4230,
            AccentColor::Slate => 0x2A3548,
        }
    }

    fn bubble_border(self) -> u32 {
        match self {
            AccentColor::Copper => 0x6A3D23,
            AccentColor::Indigo => 0x474B94,
            AccentColor::Emerald => 0x2E6348,
            AccentColor::Slate => 0x3E4E69,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Root,
    Chats,
    Appearance,
    Privacy,
    Storage,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Chats,
    Activity,
    Settings,
}

impl MobileTab {
    fn icon(self, selected: bool) -> &'static str {
        match (self, selected) {
            (Self::Chats, true) => "icons/chats_fill.svg",
            (Self::Chats, false) => "icons/chats.svg",
            (Self::Activity, true) => "icons/activity_fill.svg",
            (Self::Activity, false) => "icons/activity.svg",
            (Self::Settings, _) => "icons/settings.svg",
        }
    }
}

#[derive(Clone)]
struct DemoMessage {
    sender: String,
    text: String,
    time: String,
    own: bool,
    image_path: Option<String>,
    attachment: Option<String>,
}

#[derive(Clone)]
struct DemoChat {
    id: String,
    title: String,
    initials: String,
    preview: String,
    time: String,
    color: u32,
    unread: bool,
    favorite: bool,
    meeting: bool,
    request: bool,
    peer_mri: String,
    avatar_path: Option<String>,
    presence: String,
    device: String,
    is_live: bool,
    messages: Vec<DemoMessage>,
}

fn presence_color(availability: &str) -> Option<u32> {
    match availability.trim().to_ascii_lowercase().as_str() {
        "available" | "availableidle" => Some(0x2EA043),
        "away" | "berightback" => Some(0xD29922),
        "busy" | "donotdisturb" | "busyidle" | "inmeeting" | "inacall" => Some(0xE5534B),
        "offline" | "appearoffline" => Some(0x6E7681),
        _ => None,
    }
}

fn initials_for(title: &str) -> String {
    let parts: Vec<&str> = title.split_whitespace().collect();
    if parts.len() >= 2 {
        let mut s = String::new();
        if let Some(c) = parts[0].chars().next() {
            s.push(c.to_ascii_uppercase());
        }
        if let Some(c) = parts[1].chars().next() {
            s.push(c.to_ascii_uppercase());
        }
        if !s.is_empty() {
            return s;
        }
    }
    let two: String = title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .flat_map(|c| c.to_uppercase())
        .collect();
    if two.is_empty() { "CH".to_owned() } else { two }
}

fn split_account_label(label: &str) -> (String, Option<String>) {
    let trimmed = label.trim();
    if let Some(open) = trimmed.rfind('(')
        && trimmed.ends_with(')')
        && open > 0
    {
        let name = trimmed[..open].trim();
        let email = trimmed[open + 1..trimmed.len() - 1].trim();
        if !name.is_empty() && email.contains('@') {
            return (name.to_owned(), Some(email.to_owned()));
        }
    }
    if trimmed.contains('@') {
        return (trimmed.to_owned(), None);
    }
    (trimmed.to_owned(), None)
}

fn color_for(key: &str) -> u32 {
    const PALETTE: &[u32] = &[
        0xC45C2E, 0x3B6EA5, 0x4A7C59, 0x8A5A9E, 0xB5654D, 0x2F7E82, 0x6D6E8C,
    ];
    let hash = key
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    PALETTE[hash % PALETTE.len()]
}

struct DemoActivity {
    title: String,
    detail: String,
    time: String,
    unread: bool,
}

struct MobileShell {
    active_tab: MobileTab,
    open_chat: Option<usize>,
    chats: Vec<DemoChat>,
    activities: Vec<DemoActivity>,
    draft: String,
    composing: String,
    keyboard_open: bool,
    call_notice: Option<&'static str>,
    core_status: &'static str,
    store: Option<store::Store>,
    db_status: String,
    account_mode: Option<String>,
    account_host: Option<String>,
    account_label: Option<String>,
    syncing: bool,
    sync_error: Option<String>,
    pull_start_y: Option<f32>,
    pull_distance: f32,
    chat_filter: ChatFilter,
    search_open: bool,
    search_anim: f32,
    search_query: String,
    requests_open: bool,
    settings_page: SettingsPage,
    show_previews: bool,
    show_timestamps: bool,
    show_favorites: bool,
    compact_density: bool,
    read_receipts: bool,
    enter_to_send: bool,
    accent: AccentColor,
    cache_notice: Option<String>,
}

fn chats_from_wire(wire: Vec<WireChat>) -> Vec<DemoChat> {
    wire.into_iter()
        .map(|c| {
            let initials = initials_for(&c.title);
            let color = color_for(&c.id);
            let avatar_path = if c.avatar_path.is_empty() {
                None
            } else {
                Some(c.avatar_path)
            };
            DemoChat {
                id: c.id,
                title: c.title,
                initials,
                preview: c.preview,
                time: c.time,
                color,
                unread: c.unread,
                favorite: c.favorite,
                meeting: c.meeting,
                request: c.request,
                peer_mri: c.peer_mri,
                avatar_path,
                presence: c.presence,
                device: c.device,
                is_live: true,
                messages: Vec::new(),
            }
        })
        .collect()
}

impl MobileShell {
    fn new() -> Self {
        let _ = std::any::type_name::<teams_core::ChatSection>();
        let _ = std::any::type_name::<session::Session>();
        let _ = std::any::type_name::<chatsvc::Error>();

        let (opened_store, db_status, account_mode, account_host, account_label) = {
            #[cfg(target_os = "android")]
            {
                if let Some(dir) = DATA_DIR.get() {
                    let db_path = PathBuf::from(dir).join("rusty-teams.db");
                    match store::Store::open(&db_path) {
                        Ok(s) => {
                            let label = s
                                .meta(META_ACCOUNT_LABEL)
                                .ok()
                                .flatten()
                                .filter(|v| !v.is_empty());
                            // Require a verified account label; clears earlier false-positive entries.
                            let (mode, host) = if label.is_some() {
                                (
                                    s.meta(META_ACCOUNT_MODE)
                                        .ok()
                                        .flatten()
                                        .filter(|v| !v.is_empty()),
                                    s.meta(META_ACCOUNT_HOST)
                                        .ok()
                                        .flatten()
                                        .filter(|v| !v.is_empty()),
                                )
                            } else {
                                let _ = s.set_meta(META_ACCOUNT_MODE, "");
                                let _ = s.set_meta(META_ACCOUNT_HOST, "");
                                (None, None)
                            };
                            (
                                Some(s),
                                "SQLite cache open · rusty-teams.db".to_owned(),
                                mode,
                                host,
                                label,
                            )
                        }
                        Err(err) => {
                            log::warn!("store::Store::open failed: {err}");
                            (None, format!("SQLite unavailable: {err}"), None, None, None)
                        }
                    }
                } else {
                    (None, "SQLite pending data dir".to_owned(), None, None, None)
                }
            }
            #[cfg(not(target_os = "android"))]
            {
                (
                    None,
                    "SQLite disabled on host tests".to_owned(),
                    None,
                    None,
                    None,
                )
            }
        };

        let cached_chats = opened_store
            .as_ref()
            .filter(|_| account_label.is_some())
            .and_then(|s| s.meta(META_CACHED_CHATS).ok().flatten())
            .and_then(|json| serde_json::from_str::<Vec<WireChat>>(&json).ok())
            .filter(|v| !v.is_empty())
            .map(chats_from_wire);

        let should_auto_sync = account_mode.as_deref() == Some("personal") && account_label.is_some();
        #[cfg(target_os = "android")]
        if should_auto_sync {
            PENDING_JAVA_ACTION.store(4, Ordering::SeqCst);
        }

        let cached_activity: Vec<DemoActivity> = opened_store
            .as_ref()
            .filter(|_| account_label.is_some())
            .and_then(|s| s.meta(META_CACHED_ACTIVITY).ok().flatten())
            .and_then(|json| serde_json::from_str::<Vec<WireActivity>>(&json).ok())
            .map(|items| {
                items
                    .into_iter()
                    .map(|a| DemoActivity {
                        title: a.title,
                        detail: a.detail,
                        time: a.time,
                        unread: a.unread,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let read_bool = |key: &str, default: bool| -> bool {
            opened_store
                .as_ref()
                .and_then(|s| s.meta(key).ok().flatten())
                .map(|v| match v.as_str() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => default,
                })
                .unwrap_or(default)
        };
        let show_previews = read_bool(META_SHOW_PREVIEWS, true);
        let show_timestamps = read_bool(META_SHOW_TIMESTAMPS, true);
        let show_favorites = read_bool(META_SHOW_FAVORITES, true);
        let compact_density = opened_store
            .as_ref()
            .and_then(|s| s.meta(META_DENSITY).ok().flatten())
            .is_some_and(|v| v == "compact");
        let read_receipts = read_bool(META_READ_RECEIPTS, true);
        let enter_to_send = read_bool(META_ENTER_TO_SEND, true);
        let accent = opened_store
            .as_ref()
            .and_then(|s| s.meta(META_ACCENT).ok().flatten())
            .map(|v| AccentColor::from_key(&v))
            .unwrap_or(AccentColor::Copper);

        Self {
            active_tab: MobileTab::Chats,
            open_chat: None,
            draft: String::new(),
            composing: String::new(),
            keyboard_open: false,
            call_notice: None,
            core_status: "session · chatsvc · store · teams-core linked",
            store: opened_store,
            db_status,
            account_mode,
            account_host,
            account_label,
            syncing: should_auto_sync,
            sync_error: None,
            pull_start_y: None,
            pull_distance: 0.0,
            chat_filter: ChatFilter::All,
            search_open: false,
            search_anim: 0.0,
            search_query: String::new(),
            requests_open: false,
            settings_page: SettingsPage::Root,
            show_previews,
            show_timestamps,
            show_favorites,
            compact_density,
            read_receipts,
            enter_to_send,
            accent,
            cache_notice: None,
            chats: cached_chats.unwrap_or_default(),
            activities: cached_activity,
        }
    }

    fn dismiss_search(&mut self, clear_query: bool, cx: &mut Context<Self>) {
        if !self.search_open && self.search_anim <= 0.01 {
            return;
        }
        self.search_open = false;
        if clear_query {
            self.search_query.clear();
        }
        self.close_keyboard();
        cx.notify();
    }

    fn tick_search_anim(&mut self) -> bool {
        let target = if self.search_open { 1.0 } else { 0.0 };
        let diff = target - self.search_anim;
        if diff.abs() <= 0.02 {
            if (self.search_anim - target).abs() > f32::EPSILON {
                self.search_anim = target;
                return true;
            }
            return false;
        }
        // Smooth ease-out step at 60ms ticks (~220-260ms total).
        let step = (diff.abs() * 0.45).max(0.14);
        self.search_anim = (self.search_anim + diff.signum() * step).clamp(0.0, 1.0);
        true
    }

    fn set_accent(&mut self, accent: AccentColor, cx: &mut Context<Self>) {
        self.accent = accent;
        if let Some(store) = &self.store {
            let _ = store.set_meta(META_ACCENT, accent.key());
        }
        cx.notify();
    }

    fn clear_local_cache(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.store {
            let _ = store.set_meta(META_CACHED_CHATS, "");
            let _ = store.set_meta(META_CACHED_ACTIVITY, "");
        }
        self.chats.clear();
        self.activities.clear();
        self.cache_notice = Some("Cache cleared · refreshing...".to_owned());
        if self.account_mode.as_deref() == Some("personal") && self.account_label.is_some() {
            self.request_sync_chats(cx);
        } else {
            cx.notify();
        }
    }

    fn select_tab(&mut self, tab: MobileTab, cx: &mut Context<Self>) {
        self.active_tab = tab;
        if tab != MobileTab::Chats {
            self.open_chat = None;
            self.requests_open = false;
            self.search_open = false;
            self.search_anim = 0.0;
            self.close_keyboard();
        }
        if tab != MobileTab::Settings {
            self.settings_page = SettingsPage::Root;
        }
        if tab == MobileTab::Activity
            && self.account_mode.as_deref() == Some("personal")
            && self.account_label.is_some()
        {
            #[cfg(target_os = "android")]
            PENDING_JAVA_ACTION.store(9, Ordering::SeqCst);
        }
        if tab == MobileTab::Settings
            && self.account_mode.as_deref() == Some("personal")
            && self.account_label.is_some()
        {
            #[cfg(target_os = "android")]
            PENDING_JAVA_ACTION.store(10, Ordering::SeqCst);
        }
        cx.notify();
    }

    fn open_chat(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.search_open {
            self.search_open = false;
            self.close_keyboard();
        }
        if let Some(chat) = self.chats.get_mut(index) {
            chat.unread = false;
            if chat.is_live {
                #[cfg(target_os = "android")]
                {
                    if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                        *arg = Some(chat.id.clone());
                    }
                    PENDING_JAVA_ACTION.store(5, Ordering::SeqCst);
                }
            }
        }
        self.open_chat = Some(index);
        self.call_notice = None;
        cx.notify();
    }

    fn quiet_sync_tick(&mut self, poll_messages: bool, cx: &mut Context<Self>) {
        if self.account_mode.as_deref() != Some("personal") || self.account_label.is_none() {
            return;
        }
        #[cfg(target_os = "android")]
        {
            if poll_messages
                && let Some(idx) = self.open_chat
                && let Some(chat) = self.chats.get(idx)
                && chat.is_live
            {
                if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                    *arg = Some(chat.id.clone());
                }
                PENDING_JAVA_ACTION.store(5, Ordering::SeqCst);
                let _ = cx;
                return;
            }
            // Only queue a quiet background chat-list sync if no other action is pending.
            let _ = PENDING_JAVA_ACTION.compare_exchange(0, 4, Ordering::SeqCst, Ordering::SeqCst);
        }
        let _ = cx;
    }

    fn request_sync_chats(&mut self, cx: &mut Context<Self>) {
        if self.account_mode.as_deref() == Some("personal") && self.account_label.is_some() {
            self.syncing = true;
            self.sync_error = None;
            #[cfg(target_os = "android")]
            PENDING_JAVA_ACTION.store(4, Ordering::SeqCst);
            cx.notify();
        }
    }

    fn set_bool_pref(&mut self, key: &str, value: bool) {
        if let Some(store) = &self.store {
            let _ = store.set_meta(key, if value { "true" } else { "false" });
        }
    }

    fn toggle_read_receipts(&mut self, cx: &mut Context<Self>) {
        let next = !self.read_receipts;
        self.read_receipts = next;
        self.set_bool_pref(META_READ_RECEIPTS, next);
        if self.account_mode.as_deref() == Some("personal") && self.account_label.is_some() {
            #[cfg(target_os = "android")]
            {
                if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                    *arg = Some(if next { "true" } else { "false" }.to_owned());
                }
                PENDING_JAVA_ACTION.store(11, Ordering::SeqCst);
            }
        }
        cx.notify();
    }

    fn set_compact_density(&mut self, compact: bool, cx: &mut Context<Self>) {
        self.compact_density = compact;
        if let Some(store) = &self.store {
            let _ = store.set_meta(META_DENSITY, if compact { "compact" } else { "comfy" });
        }
        cx.notify();
    }

    #[cfg(target_os = "android")]
    fn apply_sync_event(&mut self, event: SyncEvent, cx: &mut Context<Self>) {
        match event {
            SyncEvent::Chats(json) => {
                self.syncing = false;
                self.sync_error = None;
                match serde_json::from_str::<Vec<WireChat>>(&json) {
                    Ok(wire) if !wire.is_empty() => {
                        if let Some(store) = &self.store {
                            let _ = store.set_meta(META_CACHED_CHATS, &json);
                        }
                        let open_id = self
                            .open_chat
                            .and_then(|i| self.chats.get(i))
                            .map(|c| c.id.clone());
                        let mut next = chats_from_wire(wire);
                        for chat in &mut next {
                            if let Some(old) = self.chats.iter().find(|c| c.id == chat.id) {
                                if !old.messages.is_empty() {
                                    chat.messages = old.messages.clone();
                                }
                                if chat.avatar_path.is_none() && old.avatar_path.is_some() {
                                    chat.avatar_path = old.avatar_path.clone();
                                }
                                if chat.presence.is_empty() && !old.presence.is_empty() {
                                    chat.presence = old.presence.clone();
                                }
                            }
                        }
                        self.open_chat = open_id.and_then(|id| next.iter().position(|c| c.id == id));
                        self.chats = next;
                        log::info!("synced {} live chats", self.chats.len());
                    }
                    Ok(_) => {
                        log::info!("sync returned 0 chats");
                    }
                    Err(err) => {
                        log::warn!("failed to parse synced chats: {err}");
                        self.sync_error = Some(format!("Chat parse error: {err}"));
                    }
                }
            }
            SyncEvent::Messages(conv_id, json) => {
                self.sync_error = None;
                match serde_json::from_str::<Vec<WireMessage>>(&json) {
                    Ok(wire) => {
                        if let Some(chat) = self.chats.iter_mut().find(|c| c.id == conv_id) {
                            chat.messages = wire
                                .into_iter()
                                .map(|m| DemoMessage {
                                    sender: m.sender,
                                    text: m.text,
                                    time: m.time,
                                    own: m.own,
                                    image_path: if m.image_path.is_empty() {
                                        None
                                    } else {
                                        Some(m.image_path)
                                    },
                                    attachment: if m.attachment.is_empty() {
                                        None
                                    } else {
                                        Some(m.attachment)
                                    },
                                })
                                .collect();
                            if let Some(last) = chat.messages.last() {
                                chat.preview = last.text.clone();
                                chat.time = last.time.clone();
                            }
                        }
                    }
                    Err(err) => {
                        log::warn!("failed to parse synced messages: {err}");
                    }
                }
            }
            SyncEvent::Activity(json) => {
                if let Ok(wire) = serde_json::from_str::<Vec<WireActivity>>(&json) {
                    if let Some(store) = &self.store {
                        let _ = store.set_meta(META_CACHED_ACTIVITY, &json);
                    }
                    self.activities = wire
                        .into_iter()
                        .map(|a| DemoActivity {
                            title: a.title,
                            detail: a.detail,
                            time: a.time,
                            unread: a.unread,
                        })
                        .collect();
                    log::info!("synced {} activity items", self.activities.len());
                }
            }
            SyncEvent::ReadReceipts(enabled) => {
                self.read_receipts = enabled;
                self.set_bool_pref(META_READ_RECEIPTS, enabled);
                log::info!("synced readReceiptsEnabled={enabled}");
            }
            SyncEvent::Error(msg) => {
                self.syncing = false;
                self.sync_error = Some(msg);
            }
        }
        cx.notify();
    }

    fn close_chat(&mut self, cx: &mut Context<Self>) {
        self.open_chat = None;
        self.call_notice = None;
        self.close_keyboard();
        cx.notify();
    }

    fn handle_request(&mut self, index: usize, accept: bool, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.get(index) {
            let conv_id = chat.id.clone();
            let peer_mri = chat.peer_mri.clone();
            #[cfg(target_os = "android")]
            {
                let payload = serde_json::json!({
                    "conversationId": conv_id,
                    "peerMri": peer_mri,
                })
                .to_string();
                if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                    *arg = Some(payload);
                }
                PENDING_JAVA_ACTION.store(if accept { 7 } else { 8 }, Ordering::SeqCst);
            }
            if accept {
                if let Some(c) = self.chats.get_mut(index) {
                    c.request = false;
                }
            } else {
                self.chats.remove(index);
            }
            self.syncing = true;
            cx.notify();
        }
    }

    fn show_call_notice(&mut self, video: bool, cx: &mut Context<Self>) {
        self.call_notice = Some(if video {
            "Video calling isn't wired on Android yet"
        } else {
            "Audio calling isn't wired on Android yet"
        });
        cx.notify();
    }

    fn start_sign_in(&mut self, personal: bool, cx: &mut Context<Self>) {
        log::info!(
            "start_sign_in clicked: {}",
            if personal { "personal" } else { "work" }
        );
        #[cfg(target_os = "android")]
        PENDING_JAVA_ACTION.store(if personal { 1 } else { 2 }, Ordering::SeqCst);
        let _ = personal;
        cx.notify();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.account_mode = None;
        self.account_host = None;
        self.account_label = None;
        self.syncing = false;
        self.sync_error = None;
        self.pull_start_y = None;
        self.pull_distance = 0.0;
        self.chats.clear();
        self.activities.clear();
        if let Some(store) = &self.store {
            let _ = store.set_meta(META_ACCOUNT_MODE, "");
            let _ = store.set_meta(META_ACCOUNT_HOST, "");
            let _ = store.set_meta(META_ACCOUNT_LABEL, "");
            let _ = store.set_meta(META_CACHED_CHATS, "");
            let _ = store.set_meta(META_CACHED_ACTIVITY, "");
        }
        #[cfg(target_os = "android")]
        PENDING_JAVA_ACTION.store(3, Ordering::SeqCst);
        cx.notify();
    }

    fn apply_sign_in(&mut self, mode: String, host: String, label: String, cx: &mut Context<Self>) {
        if let Some(store) = &self.store {
            let _ = store.set_meta(META_ACCOUNT_MODE, &mode);
            let _ = store.set_meta(META_ACCOUNT_HOST, &host);
            let _ = store.set_meta(META_ACCOUNT_LABEL, &label);
        }
        let is_personal = mode == "personal";
        self.account_mode = Some(mode);
        self.account_host = Some(host);
        self.account_label = Some(label);
        self.sync_error = None;
        if is_personal {
            self.syncing = true;
            #[cfg(target_os = "android")]
            PENDING_JAVA_ACTION.store(4, Ordering::SeqCst);
        }
        cx.notify();
    }

    fn open_external_url(&mut self, url: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "android")]
        {
            if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                *arg = Some(url.to_owned());
            }
            PENDING_JAVA_ACTION.store(12, Ordering::SeqCst);
        }
        let _ = url;
        cx.notify();
    }

    fn subtitle(&self) -> String {
        if self.syncing {
            return "Syncing chats...".to_owned();
        }
        if let Some(err) = &self.sync_error {
            return format!("Sync issue: {err}");
        }
        match (
            self.account_mode.as_deref(),
            self.account_label.as_deref(),
        ) {
            (Some("personal"), Some(label)) => {
                let (name, _) = split_account_label(label);
                format!("Personal · {name}")
            }
            (Some("work"), Some(label)) => {
                let (name, _) = split_account_label(label);
                format!("Work · {name}")
            }
            _ => "Sign in to connect".to_owned(),
        }
    }

    fn open_keyboard(&mut self, cx: &mut Context<Self>) {
        self.keyboard_open = true;
        #[cfg(target_os = "android")]
        jni::show_keyboard_android(gpui_mobile::KeyboardType::Default);
        cx.notify();
    }

    fn close_keyboard(&mut self) {
        self.keyboard_open = false;
        self.composing.clear();
        #[cfg(target_os = "android")]
        jni::hide_keyboard_android();
    }

    fn send_message(&mut self, cx: &mut Context<Self>) {
        if !self.composing.is_empty() {
            self.draft.push_str(&self.composing);
            self.composing.clear();
        }
        let text = self.draft.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(index) = self.open_chat
            && let Some(chat) = self.chats.get_mut(index)
        {
            chat.preview = text.clone();
            chat.time = "Now".to_owned();
            chat.messages.push(DemoMessage {
                sender: "You".to_owned(),
                text: text.clone(),
                time: "Now".to_owned(),
                own: true,
                image_path: None,
                attachment: None,
            });
            if chat.is_live {
                #[cfg(target_os = "android")]
                {
                    let payload = serde_json::json!({
                        "conversationId": chat.id,
                        "content": text,
                    })
                    .to_string();
                    if let Ok(mut arg) = PENDING_SYNC_ARG.lock() {
                        *arg = Some(payload);
                    }
                    PENDING_JAVA_ACTION.store(6, Ordering::SeqCst);
                }
            }
            self.draft.clear();
            cx.notify();
        }
    }

    #[cfg(target_os = "android")]
    fn apply_ime_action(&mut self, action: ImeAction, cx: &mut Context<Self>) {
        if self.open_chat.is_some() {
            match action {
                ImeAction::Composing(s) => self.composing = s,
                ImeAction::Commit(s) => {
                    self.composing.clear();
                    self.draft.push_str(&s);
                }
                ImeAction::Backspace => {
                    if self.composing.pop().is_none() {
                        self.draft.pop();
                    }
                }
                ImeAction::Enter => {
                    if self.enter_to_send {
                        self.send_message(cx);
                    } else {
                        if !self.composing.is_empty() {
                            self.draft.push_str(&self.composing);
                            self.composing.clear();
                        }
                        self.draft.push('\n');
                        cx.notify();
                    }
                    return;
                }
            }
            cx.notify();
        } else if self.search_open && self.active_tab == MobileTab::Chats {
            match action {
                ImeAction::Composing(s) => self.composing = s,
                ImeAction::Commit(s) => {
                    self.composing.clear();
                    self.search_query.push_str(&s);
                }
                ImeAction::Backspace => {
                    if self.composing.pop().is_none() {
                        self.search_query.pop();
                    }
                }
                ImeAction::Enter => {
                    if !self.composing.is_empty() {
                        self.search_query.push_str(&self.composing);
                        self.composing.clear();
                    }
                    self.close_keyboard();
                }
            }
            cx.notify();
        }
    }

    #[cfg(target_os = "android")]
    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.open_chat.is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "backspace" => {
                self.draft.pop();
                cx.notify();
            }
            "enter" => {
                self.send_message(cx);
            }
            "escape" => {
                self.close_keyboard();
                cx.notify();
            }
            _ => {
                if let Some(key_char) = &event.keystroke.key_char {
                    self.draft.push_str(key_char);
                    cx.notify();
                } else if key.chars().count() == 1 {
                    self.draft.push_str(key);
                    cx.notify();
                }
            }
        }
    }
}

fn tab_button(
    label: &'static str,
    selected: bool,
    show_badge: bool,
    accent: AccentColor,
    cx: &mut Context<MobileShell>,
    tab: MobileTab,
) -> impl IntoElement {
    let pill_bg = if selected { accent.tint() } else { 0x1A1A1E };
    let fg = if selected { accent.light() } else { 0x9E9EAA };
    div()
        .id(label)
        .flex_1()
        .py(px(4.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_tab(tab, cx);
        }))
        .child(
            div()
                .relative()
                .w(px(56.))
                .h(px(30.))
                .rounded(px(15.))
                .bg(rgb(pill_bg))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(tab.icon(selected))
                        .size(px(21.))
                        .text_color(rgb(fg)),
                )
                .when(show_badge, |wrap| {
                    wrap.child(
                        div()
                            .absolute()
                            .top(px(3.))
                            .right(px(12.))
                            .size(px(8.))
                            .rounded(px(4.))
                            .bg(rgb(0xF58A4B))
                            .border_1()
                            .border_color(rgb(0x1A1A1E)),
                    )
                }),
        )
        .child(div().text_size(px(11.)).text_color(rgb(fg)).child(label))
}

impl Render for MobileShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "android")]
        {
            CAN_GO_BACK.store(
                self.open_chat.is_some()
                    || self.search_open
                    || self.requests_open
                    || (self.active_tab == MobileTab::Settings
                        && self.settings_page != SettingsPage::Root)
                    || self.active_tab != MobileTab::Chats,
                Ordering::SeqCst,
            );
            if BACK_REQUESTED.swap(false, Ordering::SeqCst) {
                if self.open_chat.is_some() {
                    self.open_chat = None;
                    self.call_notice = None;
                    self.close_keyboard();
                } else if self.search_open {
                    self.search_open = false;
                    self.search_query.clear();
                    self.close_keyboard();
                } else if self.requests_open {
                    self.requests_open = false;
                } else if self.active_tab == MobileTab::Settings
                    && self.settings_page != SettingsPage::Root
                {
                    self.settings_page = SettingsPage::Root;
                } else if self.active_tab != MobileTab::Chats {
                    self.active_tab = MobileTab::Chats;
                }
            }
        }

        let (safe_top, safe_bottom, ime_bottom) = safe_insets_dp();
        let viewport_width = f32::from(window.viewport_size().width);
        let compact = viewport_width > 0.0 && viewport_width < 390.0;
        let horizontal_pad = if compact { 12.0 } else { 16.0 };
        let avatar_size = if compact { 42.0 } else { 44.0 };
        let composer_bottom = (safe_bottom.max(ime_bottom) + 8.0).max(16.0);
        let nav_bottom = (safe_bottom + 4.0).max(10.0);

        let accent = self.accent;
        let in_settings_sub =
            self.active_tab == MobileTab::Settings && self.settings_page != SettingsPage::Root;
        let header_title: String = if let Some(index) = self.open_chat {
            self.chats[index].title.clone()
        } else if self.requests_open && self.active_tab == MobileTab::Chats {
            "Requests".to_owned()
        } else if in_settings_sub {
            match self.settings_page {
                SettingsPage::Root => "Settings".to_owned(),
                SettingsPage::Chats => "Chats".to_owned(),
                SettingsPage::Appearance => "Appearance".to_owned(),
                SettingsPage::Privacy => "Privacy".to_owned(),
                SettingsPage::Storage => "Data & Storage".to_owned(),
                SettingsPage::About => "About".to_owned(),
            }
        } else {
            match self.active_tab {
                MobileTab::Chats => "Chats".to_owned(),
                MobileTab::Activity => "Activity".to_owned(),
                MobileTab::Settings => "Settings".to_owned(),
            }
        };

        let show_search_header =
            self.open_chat.is_none() && self.active_tab == MobileTab::Chats && self.search_anim > 0.02;
        let header = if show_search_header {
            let t = self.search_anim.clamp(0.0, 1.0);
            let search_full = format!("{}{}", self.search_query, self.composing);
            let search_display = if search_full.is_empty() {
                "Search chats...".to_owned()
            } else {
                search_full
            };
            let search_text_color = if self.search_query.is_empty() && self.composing.is_empty() {
                0x888894
            } else {
                0xF2F2F5
            };
            // Smoothly expand the search input width inside the header.
            let max_bar_w = (viewport_width - horizontal_pad * 2.0 - 44.0).max(160.0);
            let anim_bar_w = (max_bar_w * (0.35 + 0.65 * t)).max(96.0);
            div()
                .w_full()
                .pt(px(safe_top + 10.0))
                .pb(px(11.))
                .px(px(horizontal_pad))
                .bg(rgb(0x1A1A1E))
                .border_b_1()
                .border_color(rgb(0x26262C))
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .opacity(0.3 + 0.7 * t)
                .child(
                    div()
                        .id("search-header-back")
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dismiss_search(true, cx);
                        }))
                        .child(
                            svg()
                                .path("icons/back.svg")
                                .size(px(22.))
                                .text_color(rgb(0xF2F2F5)),
                        ),
                )
                .child(
                    div()
                        .id("search-header-input")
                        .w(px(anim_bar_w))
                        .flex_1()
                        .min_w_0()
                        .h(px(38.))
                        .px(px(12.))
                        .rounded(px(19.))
                        .bg(rgb(0x26262C))
                        .border_1()
                        .border_color(rgb(accent.light()))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .on_click(cx.listener(|this, _, _, cx| this.open_keyboard(cx)))
                        .child(
                            svg()
                                .path("icons/search.svg")
                                .size(px(17.))
                                .flex_none()
                                .text_color(rgb(accent.light())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(14.))
                                .text_color(rgb(search_text_color))
                                .truncate()
                                .child(search_display),
                        )
                        .child(
                            div()
                                .id("search-header-clear")
                                .size(px(26.))
                                .flex_none()
                                .rounded(px(13.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.search_query.is_empty() || !this.composing.is_empty() {
                                        this.search_query.clear();
                                        this.composing.clear();
                                        cx.notify();
                                    } else {
                                        this.dismiss_search(false, cx);
                                    }
                                }))
                                .child(
                                    svg()
                                        .path("icons/close.svg")
                                        .size(px(16.))
                                        .text_color(rgb(0x9A9AA6)),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
            .w_full()
            .pt(px(safe_top + 10.0))
            .pb(px(11.))
            .px(px(horizontal_pad))
            .bg(rgb(0x1A1A1E))
            .border_b_1()
            .border_color(rgb(0x26262C))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .when(self.open_chat.is_some(), |row| {
                let chat_index = self.open_chat.unwrap();
                let chat = &self.chats[chat_index];
                let header_avatar = if let Some(path) = &chat.avatar_path {
                    img(std::path::PathBuf::from(path))
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .into_any_element()
                } else {
                    div()
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .bg(rgb(chat.color))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(0xFFFFFF))
                        .text_size(px(13.))
                        .child(chat.initials.clone())
                        .into_any_element()
                };
                row.child(
                    div()
                        .id("back-button")
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|this, _, _, cx| this.close_chat(cx)))
                        .child(
                            svg()
                                .path("icons/back.svg")
                                .size(px(22.))
                                .text_color(rgb(0xF2F2F5)),
                        ),
                )
                .child(header_avatar)
            })
            .when(
                self.open_chat.is_none()
                    && self.requests_open
                    && self.active_tab == MobileTab::Chats,
                |row| {
                    row.child(
                        div()
                            .id("requests-back-button")
                            .size(px(36.))
                            .flex_none()
                            .rounded(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.requests_open = false;
                                cx.notify();
                            }))
                            .child(
                                svg()
                                    .path("icons/back.svg")
                                    .size(px(22.))
                                    .text_color(rgb(0xF2F2F5)),
                            ),
                    )
                },
            )
            .when(self.open_chat.is_none() && in_settings_sub, |row| {
                row.child(
                    div()
                        .id("settings-back-button")
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings_page = SettingsPage::Root;
                            cx.notify();
                        }))
                        .child(
                            svg()
                                .path("icons/back.svg")
                                .size(px(22.))
                                .text_color(rgb(0xF2F2F5)),
                        ),
                )
            })
            .when(
                self.open_chat.is_none() && !self.requests_open && !in_settings_sub,
                |row| {
                    row.child(
                        img("icons/logo.png")
                            .size(px(34.))
                            .flex_none()
                            .rounded(px(8.)),
                    )
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(18.))
                            .text_color(rgb(0xF2F2F5))
                            .truncate()
                            .child(header_title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(0xF58A4B))
                            .truncate()
                            .child(if let Some(idx) = self.open_chat {
                                let c = &self.chats[idx];
                                let avail = c.presence.trim();
                                let clean_avail =
                                    if avail.is_empty() || avail == "PresenceUnknown" {
                                        ""
                                    } else {
                                        avail
                                    };
                                match (clean_avail.is_empty(), c.device.is_empty()) {
                                    (false, false) => format!("{clean_avail} · {}", c.device),
                                    (false, true) => clean_avail.to_owned(),
                                    _ if c.request => "Chat request".to_owned(),
                                    _ => self.subtitle(),
                                }
                            } else {
                                self.subtitle()
                            }),
                    ),
            )
            .when(
                self.open_chat.is_none() && self.active_tab == MobileTab::Chats,
                |row| {
                    row.child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.))
                            .when(self.account_label.is_some(), |actions| {
                                actions.child(
                                    div()
                                        .id("chats-refresh-button")
                                        .size(px(34.))
                                        .rounded(px(17.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.request_sync_chats(cx);
                                        }))
                                        .child(
                                            svg()
                                                .path("icons/refresh.svg")
                                                .size(px(20.))
                                                .text_color(rgb(0xF2F2F5)),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("search-toggle-button")
                                    .size(px(34.))
                                    .rounded(px(17.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_open = !this.search_open;
                                        if this.search_open {
                                            this.open_keyboard(cx);
                                        } else {
                                            this.search_query.clear();
                                            this.close_keyboard();
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        svg()
                                            .path(if self.search_open {
                                                "icons/close.svg"
                                            } else {
                                                "icons/search.svg"
                                            })
                                            .size(px(20.))
                                            .text_color(rgb(0xF2F2F5)),
                                    ),
                            ),
                    )
                },
            )
            .when(self.open_chat.is_some(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .id("video-call-button")
                                .size(px(36.))
                                .rounded(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_call_notice(true, cx);
                                }))
                                .child(
                                    svg()
                                        .path("icons/videocam.svg")
                                        .size(px(21.))
                                        .text_color(rgb(0xF2F2F5)),
                                ),
                        )
                        .child(
                            div()
                                .id("audio-call-button")
                                .size(px(36.))
                                .rounded(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_call_notice(false, cx);
                                }))
                                .child(
                                    svg()
                                        .path("icons/call.svg")
                                        .size(px(20.))
                                        .text_color(rgb(0xF2F2F5)),
                                ),
                        ),
                )
            })
            .into_any_element()
        };

        let body = if let Some(chat_index) = self.open_chat {
            let is_request_chat = self.chats[chat_index].request;
            let messages = self.chats[chat_index].messages.clone();
            let draft_full = format!("{}{}", self.draft, self.composing);
            let draft_display = if draft_full.is_empty() {
                "Type a message...".to_owned()
            } else {
                draft_full.clone()
            };
            let draft_color = if draft_full.is_empty() {
                0x888894
            } else {
                0xF2F2F5
            };
            let input_border = if self.keyboard_open {
                0xF58A4B
            } else {
                0x35353C
            };

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .justify_between()
                .when_some(self.call_notice, |col, notice| {
                    col.child(
                        div()
                            .id("call-notice")
                            .w_full()
                            .px(px(horizontal_pad))
                            .py(px(8.))
                            .bg(rgb(0x3A261A))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.call_notice = None;
                                cx.notify();
                            }))
                            .child(div().text_size(px(12.)).text_color(rgb(0xF5C29B)).child(notice))
                            .child(div().text_size(px(11.)).text_color(rgb(0xB4B4BE)).child("Dismiss")),
                    )
                })
                .child(
                    div()
                        .id("messages-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .p(px(if self.compact_density { 10. } else { 16. }))
                        .flex()
                        .flex_col()
                        .gap(px(if self.compact_density { 6. } else { 12. }))
                        .children(messages.into_iter().map(|message| {
                            let bubble_bg = if message.own { accent.bubble() } else { 0x232329 };
                            let bubble_border = if message.own {
                                accent.bubble_border()
                            } else {
                                0x2F2F36
                            };
                            let meta_line = if self.show_timestamps && !message.time.is_empty() {
                                format!("{} · {}", message.sender, message.time)
                            } else {
                                message.sender.clone()
                            };
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .when(message.own, |col| col.items_end())
                                .when(!message.own, |col| col.items_start())
                                .child(
                                    div()
                                        .max_w(px(300.))
                                        .px(px(if self.compact_density { 11. } else { 14. }))
                                        .py(px(if self.compact_density { 7. } else { 10. }))
                                        .rounded(px(16.))
                                        .bg(rgb(bubble_bg))
                                        .border_1()
                                        .border_color(rgb(bubble_border))
                                        .flex()
                                        .flex_col()
                                        .gap(px(if self.compact_density { 2. } else { 4. }))
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(0xB4B4BE))
                                                .child(meta_line),
                                        )
                                        .when_some(message.image_path, |col, path| {
                                            col.child(
                                                img(std::path::PathBuf::from(path))
                                                    .max_w(px(260.))
                                                    .rounded(px(10.)),
                                            )
                                        })
                                        .when_some(message.attachment, |col, name| {
                                            col.child(
                                                div()
                                                    .px(px(10.))
                                                    .py(px(5.))
                                                    .rounded(px(8.))
                                                    .bg(rgb(0x1F1F22))
                                                    .text_size(px(12.))
                                                    .text_color(rgb(0xF5C29B))
                                                    .child(format!("Attachment · {name}")),
                                            )
                                        })
                                        .when(!message.text.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_size(px(15.))
                                                    .text_color(rgb(0xF5F5F8))
                                                    .child(message.text),
                                            )
                                        }),
                                )
                        })),
                )
                // Request chats show Accept / Decline instead of the message composer.
                .when(is_request_chat, |col| {
                    col.child(
                        div()
                            .w_full()
                            .px(px(horizontal_pad))
                            .pt(px(10.))
                            .pb(px(composer_bottom))
                            .bg(rgb(0x1F1F22))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(0xB8B8C2))
                                    .child("Accept this chat request to reply."),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .id("open-request-accept")
                                            .flex_1()
                                            .py(px(11.))
                                            .rounded(px(22.))
                                            .bg(rgb(0xD96B2B))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(14.))
                                            .text_color(rgb(0xFFFFFF))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_request(chat_index, true, cx);
                                            }))
                                            .child("Accept"),
                                    )
                                    .child(
                                        div()
                                            .id("open-request-decline")
                                            .flex_1()
                                            .py(px(11.))
                                            .rounded(px(22.))
                                            .bg(rgb(0x3A2020))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(14.))
                                            .text_color(rgb(0xF2A0A0))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_request(chat_index, false, cx);
                                                this.open_chat = None;
                                                cx.notify();
                                            }))
                                            .child("Decline"),
                                    ),
                            ),
                    )
                })
                // Full-width bottom composer bar (bottom nav bar is hidden inside a chat)
                .when(!is_request_chat, |col| {
                    col.child(
                        div()
                            .w_full()
                            .px(px(horizontal_pad))
                            .pt(px(8.))
                            .pb(px(composer_bottom))
                            .bg(rgb(0x1A1A1E))
                            .border_t_1()
                            .border_color(rgb(0x26262C))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("composer-input")
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(16.))
                                    .py(px(10.))
                                    .rounded(px(22.))
                                    .bg(rgb(0x26262C))
                                    .border_1()
                                    .border_color(rgb(input_border))
                                    .text_size(px(15.))
                                    .text_color(rgb(draft_color))
                                    .on_click(cx.listener(|this, _, _, cx| this.open_keyboard(cx)))
                                    .child(draft_display),
                            )
                            .child(
                                div()
                                    .id("send-button")
                                    .size(px(42.))
                                    .flex_none()
                                    .rounded(px(21.))
                                    .bg(rgb(accent.primary()))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| this.send_message(cx)))
                                    .child(
                                        svg()
                                            .path("icons/send.svg")
                                            .size(px(19.))
                                            .text_color(rgb(0xFFFFFF)),
                                    ),
                            ),
                    )
                })
                .into_any_element()
        } else {
            match self.active_tab {
                MobileTab::Chats => {
                    let signed_in = self.account_label.is_some();
                    let pull_ready = self.pull_distance >= 36.0;
                    let show_pull = signed_in && (self.syncing || self.pull_distance > 12.0);
                    let query = self.search_query.trim().to_lowercase();
                    let active_filter = self.chat_filter;
                    let matches = |c: &DemoChat| -> bool {
                        let filter_ok = match active_filter {
                            ChatFilter::All => true,
                            ChatFilter::Unread => c.unread,
                            ChatFilter::Meetings => c.meeting,
                        };
                        if !filter_ok {
                            return false;
                        }
                        if query.is_empty() {
                            return true;
                        }
                        c.title.to_lowercase().contains(&query)
                            || c.preview.to_lowercase().contains(&query)
                    };
                    let show_previews = self.show_previews;
                    let show_timestamps = self.show_timestamps;
                    let show_favorites = self.show_favorites;
                    let row_py = if self.compact_density { 6.0 } else { 10.0 };
                    let favorites: Vec<(usize, &DemoChat)> = if show_favorites {
                        self.chats
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| !c.request && c.favorite && matches(c))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let regular: Vec<(usize, &DemoChat)> = self
                        .chats
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| !c.request && (!show_favorites || !c.favorite) && matches(c))
                        .collect();
                    let requests: Vec<(usize, &DemoChat)> = self
                        .chats
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.request)
                        .collect();
                    let request_count = requests.len();
                    let filter_pill =
                        |label: &'static str, filter: ChatFilter, cx: &mut Context<Self>| {
                            let selected = active_filter == filter;
                            div()
                                .id(label)
                                .px(px(12.))
                                .py(px(5.))
                                .rounded(px(14.))
                                .bg(rgb(if selected { accent.tint() } else { 0x232327 }))
                                .border_1()
                                .border_color(rgb(if selected { accent.light() } else { 0x35353C }))
                                .text_size(px(12.))
                                .text_color(rgb(if selected { accent.light() } else { 0xB8B8C2 }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chat_filter = filter;
                                    cx.notify();
                                }))
                                .child(label)
                        };

                    let render_row = |index: usize, chat: &DemoChat, cx: &mut Context<Self>| {
                        let preview = if !chat.preview.is_empty() {
                            chat.preview.clone()
                        } else {
                            chat.messages
                                .last()
                                .map(|msg| msg.text.clone())
                                .unwrap_or_default()
                        };
                        let time = if !chat.time.is_empty() {
                            chat.time.clone()
                        } else {
                            chat.messages
                                .last()
                                .map(|msg| msg.time.clone())
                                .unwrap_or_default()
                        };
                        div()
                            .id(SharedString::from(chat.id.clone()))
                            .w_full()
                            .px(px(10.))
                            .py(px(row_py))
                            .bg(rgb(0x161618))
                            .border_b_1()
                            .border_color(rgb(0x222228))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .on_click(cx.listener(move |this, _, _, cx| this.open_chat(index, cx)))
                            .child({
                                let dot_color = presence_color(&chat.presence);
                                let avatar_el = if let Some(path) = &chat.avatar_path {
                                    img(std::path::PathBuf::from(path))
                                        .size(px(avatar_size))
                                        .rounded(px(avatar_size / 2.0))
                                        .into_any_element()
                                } else {
                                    div()
                                        .size(px(avatar_size))
                                        .rounded(px(avatar_size / 2.0))
                                        .bg(rgb(chat.color))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(rgb(0xFFFFFF))
                                        .text_size(px(15.))
                                        .child(chat.initials.clone())
                                        .into_any_element()
                                };
                                div()
                                    .relative()
                                    .size(px(avatar_size))
                                    .flex_none()
                                    .child(avatar_el)
                                    .when_some(dot_color, |wrap, col| {
                                        wrap.child(
                                            div()
                                                .absolute()
                                                .bottom(px(0.))
                                                .right(px(0.))
                                                .size(px(12.))
                                                .rounded(px(6.))
                                                .bg(rgb(col))
                                                .border_2()
                                                .border_color(rgb(0x232327)),
                                        )
                                    })
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(px(16.))
                                                    .text_color(rgb(0xF2F2F5))
                                                    .truncate()
                                                    .child(chat.title.clone()),
                                            )
                                            .when(show_timestamps && !time.is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_none()
                                                        .text_size(px(12.))
                                                        .text_color(rgb(0x9A9AA6))
                                                        .child(time),
                                                )
                                            }),
                                    )
                                    .when((show_previews && !preview.is_empty()) || chat.unread, |col| {
                                        col.child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(10.))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(13.))
                                                        .text_color(rgb(0xB8B8C2))
                                                        .truncate()
                                                        .child(if show_previews {
                                                            preview
                                                        } else {
                                                            String::new()
                                                        }),
                                                )
                                                .when(chat.unread, |row| {
                                                    row.child(
                                                        div()
                                                            .size(px(9.))
                                                            .flex_none()
                                                            .rounded(px(5.))
                                                            .bg(rgb(0xF58A4B)),
                                                    )
                                                }),
                                        )
                                    }),
                            )
                    };

                    div()
                        .id("chats-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .capture_any_mouse_down(cx.listener(
                            |this, event: &gpui::MouseDownEvent, _, cx| {
                                if this.search_open {
                                    this.dismiss_search(false, cx);
                                }
                                if this.account_label.is_some() && !this.requests_open {
                                    this.pull_start_y = Some(f32::from(event.position.y));
                                    this.pull_distance = 0.0;
                                }
                            },
                        ))
                        .on_mouse_move(cx.listener(
                            |this, event: &gpui::MouseMoveEvent, _, cx| {
                                if let Some(start) = this.pull_start_y {
                                    let move_abs = (f32::from(event.position.y) - start).abs();
                                    if move_abs > 10.0 && this.search_open {
                                        this.dismiss_search(false, cx);
                                    }
                                    let delta = (f32::from(event.position.y) - start).max(0.0);
                                    if (delta - this.pull_distance).abs() > 4.0 {
                                        this.pull_distance = delta;
                                        cx.notify();
                                    }
                                }
                            },
                        ))
                        .on_mouse_up(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                                let trigger = this.pull_distance >= 48.0;
                                this.pull_start_y = None;
                                this.pull_distance = 0.0;
                                if trigger && !this.syncing {
                                    this.request_sync_chats(cx);
                                } else {
                                    cx.notify();
                                }
                            }),
                        )
                        .when(self.requests_open, |col| {
                            col.children(requests.into_iter().map(|(idx, ch)| {
                                render_row(idx, ch, cx)
                            }))
                            .when(request_count == 0, |c| {
                                c.child(
                                    div()
                                        .w_full()
                                        .py(px(28.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(13.))
                                        .text_color(rgb(0x9A9AA6))
                                        .child("No pending chat requests"),
                                )
                            })
                        })
                        .when(!self.requests_open && signed_in, |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(filter_pill("All", ChatFilter::All, cx))
                                    .child(filter_pill("Unread", ChatFilter::Unread, cx))
                                    .child(filter_pill("Meetings", ChatFilter::Meetings, cx)),
                            )
                        })
                        .when(!self.requests_open && signed_in && request_count > 0, |col| {
                            col.child(
                                div()
                                    .id("requests-toggle-row")
                                    .w_full()
                                    .px(px(12.))
                                    .py(px(10.))
                                    .border_b_1()
                                    .border_color(rgb(0x232328))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.requests_open = true;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .size(px(36.))
                                            .flex_none()
                                            .rounded(px(18.))
                                            .bg(rgb(0x2E2119))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                svg()
                                                    .path("icons/mail.svg")
                                                    .size(px(18.))
                                                    .text_color(rgb(0xF58A4B)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(15.))
                                            .text_color(rgb(0xF2F2F5))
                                            .child("Requests"),
                                    )
                                    .child(
                                        div()
                                            .size(px(22.))
                                            .flex_none()
                                            .rounded(px(11.))
                                            .bg(rgb(0xD96B2B))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .text_color(rgb(0xFFFFFF))
                                            .child(request_count.to_string()),
                                    )
                                    .child(
                                        svg()
                                            .path("icons/chevron_right.svg")
                                            .size(px(18.))
                                            .text_color(rgb(0x7A7A86)),
                                    ),
                            )
                        })
                        .when(show_pull, |col| {
                            let label = if self.syncing {
                                "Refreshing chats..."
                            } else if pull_ready {
                                "Release to refresh"
                            } else {
                                "Pull down to refresh"
                            };
                            col.child(
                                div()
                                    .w_full()
                                    .py(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.))
                                    .text_color(rgb(0xF58A4B))
                                    .child(label),
                            )
                        })
                        .when(!signed_in, |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .mt(px(24.))
                                    .p(px(20.))
                                    .rounded(px(16.))
                                    .bg(rgb(0x232327))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .text_color(rgb(0xF2F2F5))
                                            .child("No account signed in"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(rgb(0x9A9AA6))
                                            .child("Sign in to sync your Teams chats."),
                                    )
                                    .child(
                                        div()
                                            .id("empty-go-settings")
                                            .px(px(18.))
                                            .py(px(10.))
                                            .rounded(px(10.))
                                            .bg(rgb(0xD96B2B))
                                            .text_size(px(14.))
                                            .text_color(rgb(0xFFFFFF))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.select_tab(MobileTab::Settings, cx);
                                            }))
                                            .child("Go to Sign in"),
                                    ),
                            )
                        })
                        .when(signed_in && self.chats.is_empty() && !self.syncing, |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .py(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.))
                                    .text_color(rgb(0x9A9AA6))
                                    .child("No chats yet · Pull down to refresh"),
                            )
                        })
                        .when(!self.requests_open && !favorites.is_empty(), |col| {
                            col.child(
                                div()
                                    .px(px(4.))
                                    .pt(px(2.))
                                    .text_size(px(12.))
                                    .text_color(rgb(0x9A9AA6))
                                    .child("Favorites"),
                            )
                            .children(favorites.into_iter().map(|(idx, ch)| render_row(idx, ch, cx)))
                        })
                        .when(!self.requests_open && !regular.is_empty(), |col| {
                            col.child(
                                div()
                                    .px(px(4.))
                                    .pt(px(6.))
                                    .text_size(px(12.))
                                    .text_color(rgb(0x9A9AA6))
                                    .child("Chats"),
                            )
                            .children(regular.into_iter().map(|(idx, ch)| render_row(idx, ch, cx)))
                        })
                }
                MobileTab::Activity => div()
                    .id("activity-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .px(px(10.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(self.activities.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .py(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.))
                                .text_color(rgb(0x9A9AA6))
                                .child("No activity yet"),
                        )
                    })
                    .children(self.activities.iter().map(|entry| {
                        div()
                            .w_full()
                            .px(px(12.))
                            .py(px(10.))
                            .border_b_1()
                            .border_color(rgb(0x232328))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .size(px(36.))
                                    .flex_none()
                                    .rounded(px(18.))
                                    .bg(rgb(if entry.unread { 0x2E2119 } else { 0x232328 }))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        svg()
                                            .path(if entry.unread {
                                                "icons/activity_fill.svg"
                                            } else {
                                                "icons/activity.svg"
                                            })
                                            .size(px(18.))
                                            .text_color(rgb(if entry.unread {
                                                0xF58A4B
                                            } else {
                                                0x9A9AA6
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(px(14.))
                                                    .text_color(rgb(0xF2F2F5))
                                                    .truncate()
                                                    .child(entry.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(11.))
                                                    .text_color(rgb(0x9A9AA6))
                                                    .child(entry.time.clone()),
                                            ),
                                    )
                                    .when(!entry.detail.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(0xB8B8C2))
                                                .truncate()
                                                .child(entry.detail.clone()),
                                        )
                                    }),
                            )
                    })),
                MobileTab::Settings => {
                    let signed_in = self.account_label.is_some();
                    let self_avatar_path = self
                        .chats
                        .iter()
                        .find(|c| c.favorite && c.title.contains("(You)"))
                        .and_then(|c| c.avatar_path.clone());
                    let request_count = self.chats.iter().filter(|c| c.request).count();

                    let section_caption = |label: &'static str| {
                        div()
                            .px(px(6.))
                            .pt(px(10.))
                            .pb(px(4.))
                            .text_size(px(12.))
                            .text_color(rgb(0x9A9AA6))
                            .child(label)
                    };

                    let toggle_switch = |on: bool| {
                        div()
                            .w(px(46.))
                            .h(px(26.))
                            .flex_none()
                            .p(px(3.))
                            .rounded(px(13.))
                            .bg(rgb(if on { accent.primary() } else { 0x3A3A42 }))
                            .flex()
                            .flex_row()
                            .items_center()
                            .when(on, |r| r.justify_end())
                            .when(!on, |r| r.justify_start())
                            .child(
                                div()
                                    .size(px(20.))
                                    .rounded(px(10.))
                                    .bg(rgb(0xFFFFFF)),
                            )
                    };

                    let nav_row = |id: &'static str,
                                   icon: &'static str,
                                   title: &'static str,
                                   subtitle: &'static str,
                                   page: SettingsPage,
                                   cx: &mut Context<Self>| {
                        div()
                            .id(id)
                            .w_full()
                            .px(px(14.))
                            .py(px(12.))
                            .border_b_1()
                            .border_color(rgb(0x232328))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings_page = page;
                                if page == SettingsPage::Privacy
                                    && this.account_mode.as_deref() == Some("personal")
                                    && this.account_label.is_some()
                                {
                                    #[cfg(target_os = "android")]
                                    PENDING_JAVA_ACTION.store(10, Ordering::SeqCst);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(36.))
                                    .flex_none()
                                    .rounded(px(18.))
                                    .bg(rgb(accent.tint()))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        svg()
                                            .path(icon)
                                            .size(px(18.))
                                            .text_color(rgb(accent.light())),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .text_color(rgb(0xF2F2F5))
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(0x9A9AA6))
                                            .child(subtitle),
                                    ),
                            )
                            .child(
                                svg()
                                    .path("icons/chevron_right.svg")
                                    .size(px(18.))
                                    .text_color(rgb(0x7A7A86)),
                            )
                    };

                    let toggle_item = |id: &'static str,
                                       title: &'static str,
                                       subtitle: &'static str,
                                       on: bool,
                                       on_tap: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
                        div()
                            .id(id)
                            .w_full()
                            .px(px(14.))
                            .py(px(12.))
                            .border_b_1()
                            .border_color(rgb(0x232328))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .on_click(cx.listener(move |this, _, _, cx| on_tap(this, cx)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .text_color(rgb(0xF2F2F5))
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(rgb(0x9A9AA6))
                                            .child(subtitle),
                                    ),
                            )
                            .child(toggle_switch(on))
                    };

                    match self.settings_page {
                        SettingsPage::Root => {
                            let (profile_name, profile_email) = match self.account_label.as_deref()
                            {
                                Some(raw) => split_account_label(raw),
                                None => ("Not signed in".to_owned(), None),
                            };
                            let mode_badge = match self.account_mode.as_deref() {
                                Some("personal") => Some("PERSONAL"),
                                Some("work") => Some("WORK"),
                                _ => None,
                            };
                            let host_text = self
                                .account_host
                                .clone()
                                .unwrap_or_else(|| "Sign in to sync your Teams account".to_owned());
                            let avatar_el = if let Some(path) = self_avatar_path {
                                img(std::path::PathBuf::from(path))
                                    .size(px(60.))
                                    .flex_none()
                                    .rounded(px(30.))
                                    .into_any_element()
                            } else {
                                div()
                                    .size(px(60.))
                                    .flex_none()
                                    .rounded(px(30.))
                                    .bg(rgb(if signed_in { 0xC45C2E } else { 0x303036 }))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(21.))
                                    .text_color(rgb(0xFFFFFF))
                                    .child(if signed_in {
                                        initials_for(&profile_name)
                                    } else {
                                        "?".to_owned()
                                    })
                                    .into_any_element()
                            };

                            div()
                                .id("settings-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .px(px(14.))
                                .py(px(12.))
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                // Profile card (clean non-clipping Name / Email / Mode layout)
                                .child(
                                    div()
                                        .w_full()
                                        .p(px(16.))
                                        .rounded(px(16.))
                                        .bg(rgb(0x1F1F24))
                                        .border_1()
                                        .border_color(rgb(0x2A2A32))
                                        .flex()
                                        .flex_col()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(14.))
                                                .child(avatar_el)
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(3.))
                                                        .child(
                                                            div()
                                                                .text_size(px(17.))
                                                                .text_color(rgb(0xFFFFFF))
                                                                .child(profile_name),
                                                        )
                                                        .when_some(profile_email, |col, email| {
                                                            col.child(
                                                                div()
                                                                    .w_full()
                                                                    .text_size(px(13.))
                                                                    .text_color(rgb(0xB8B8C6))
                                                                    .child(email),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(6.))
                                                                .mt(px(2.))
                                                                .when_some(
                                                                    mode_badge,
                                                                    |row, badge| {
                                                                        row.child(
                                                                            div()
                                                                                .px(px(6.))
                                                                                .py(px(2.))
                                                                                .rounded(px(5.))
                                                                                .bg(rgb(0x233829))
                                                                                .text_size(px(10.))
                                                                                .text_color(rgb(
                                                                                    0x78C890,
                                                                                ))
                                                                                .child(badge),
                                                                        )
                                                                    },
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(12.))
                                                                        .text_color(rgb(0x9A9AA6))
                                                                        .truncate()
                                                                        .child(host_text),
                                                                ),
                                                        ),
                                                ),
                                        )
                                        .when(!signed_in, |card| {
                                            card.child(
                                                div()
                                                    .id("sign-in-personal")
                                                    .w_full()
                                                    .py(px(10.))
                                                    .px(px(14.))
                                                    .rounded(px(10.))
                                                    .bg(rgb(0xD96B2B))
                                                    .text_size(px(14.))
                                                    .text_color(rgb(0xFFFFFF))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.start_sign_in(true, cx);
                                                    }))
                                                    .child("Sign in · Personal (Teams Free)"),
                                            )
                                            .child(
                                                div()
                                                    .id("sign-in-work")
                                                    .w_full()
                                                    .py(px(10.))
                                                    .px(px(14.))
                                                    .rounded(px(10.))
                                                    .bg(rgb(0x303036))
                                                    .text_size(px(14.))
                                                    .text_color(rgb(0xF2F2F5))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.start_sign_in(false, cx);
                                                    }))
                                                    .child("Sign in · Work / School"),
                                            )
                                        })
                                        .when(signed_in, |card| {
                                            card.child(
                                                div()
                                                    .id("sign-out-button")
                                                    .w_full()
                                                    .py(px(9.))
                                                    .px(px(14.))
                                                    .rounded(px(10.))
                                                    .bg(rgb(0x3A2020))
                                                    .text_size(px(13.))
                                                    .text_color(rgb(0xF2A0A0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.sign_out(cx);
                                                    }))
                                                    .child("Sign out & clear WebView cookies"),
                                            )
                                        }),
                                )
                                // Grouped settings navigation (matching Teams mobile hierarchy)
                                .child(section_caption("PREFERENCES"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(nav_row(
                                            "settings-nav-chats",
                                            "icons/chats.svg",
                                            "Chats",
                                            "Previews, timestamps, density, Enter key",
                                            SettingsPage::Chats,
                                            cx,
                                        ))
                                        .child(nav_row(
                                            "settings-nav-appearance",
                                            "icons/palette.svg",
                                            "Appearance",
                                            "Accent color theme",
                                            SettingsPage::Appearance,
                                            cx,
                                        ))
                                        .child(nav_row(
                                            "settings-nav-privacy",
                                            "icons/lock.svg",
                                            "Privacy",
                                            "Read receipts, message requests",
                                            SettingsPage::Privacy,
                                            cx,
                                        )),
                                )
                                .child(section_caption("DATA & APP"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(nav_row(
                                            "settings-nav-storage",
                                            "icons/database.svg",
                                            "Data & Storage",
                                            "Manual sync & local SQLite cache",
                                            SettingsPage::Storage,
                                            cx,
                                        ))
                                        .child(nav_row(
                                            "settings-nav-about",
                                            "icons/info.svg",
                                            "About",
                                            "Experimental build details & GitHub links",
                                            SettingsPage::About,
                                            cx,
                                        )),
                                )
                        }
                        SettingsPage::Appearance => {
                            let current_accent = self.accent;
                            div()
                                .id("settings-appearance-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .px(px(14.))
                                .py(px(10.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(section_caption("ACCENT COLOR"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .children(AccentColor::ALL.into_iter().enumerate().map(
                                            |(idx, option)| {
                                                let selected = option == current_accent;
                                                let is_last = idx + 1 == AccentColor::ALL.len();
                                                div()
                                                    .id(option.label())
                                                    .w_full()
                                                    .px(px(14.))
                                                    .py(px(12.))
                                                    .when(!is_last, |r| {
                                                        r.border_b_1().border_color(rgb(0x26262C))
                                                    })
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(12.))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.set_accent(option, cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(12.))
                                                            .child(
                                                                div()
                                                                    .size(px(26.))
                                                                    .rounded(px(13.))
                                                                    .bg(rgb(option.primary()))
                                                                    .border_2()
                                                                    .border_color(rgb(
                                                                        if selected {
                                                                            0xFFFFFF
                                                                        } else {
                                                                            0x28282E
                                                                        },
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(15.))
                                                                    .text_color(rgb(0xF2F2F5))
                                                                    .child(option.label()),
                                                            ),
                                                    )
                                                    .when(selected, |r| {
                                                        r.child(
                                                            div()
                                                                .px(px(8.))
                                                                .py(px(3.))
                                                                .rounded(px(8.))
                                                                .bg(rgb(option.tint()))
                                                                .text_size(px(11.))
                                                                .text_color(rgb(option.light()))
                                                                .child("Active"),
                                                        )
                                                    })
                                            },
                                        )),
                                )
                        }
                        SettingsPage::Storage => {
                            let chat_count = self.chats.len();
                            let activity_count = self.activities.len();
                            let notice = self.cache_notice.clone();
                            div()
                                .id("settings-storage-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .px(px(14.))
                                .py(px(10.))
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(section_caption("LOCAL CACHE"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .p(px(14.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_size(px(14.))
                                                .text_color(rgb(0xF2F2F5))
                                                .child(format!(
                                                    "{chat_count} cached chats · {activity_count} activity items"
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(if self.store.is_some() {
                                                    0x78C890
                                                } else {
                                                    0xE0B060
                                                }))
                                                .child(self.db_status.clone()),
                                        )
                                        .when_some(notice, |col, msg| {
                                            col.child(
                                                div()
                                                    .pt(px(4.))
                                                    .text_size(px(12.))
                                                    .text_color(rgb(accent.light()))
                                                    .child(msg),
                                            )
                                        }),
                                )
                                .child(section_caption("ACTIONS"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .id("storage-sync-now")
                                                .w_full()
                                                .px(px(14.))
                                                .py(px(13.))
                                                .border_b_1()
                                                .border_color(rgb(0x26262C))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cache_notice =
                                                        Some("Syncing chats now...".to_owned());
                                                    this.request_sync_chats(cx);
                                                }))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(2.))
                                                        .child(
                                                            div()
                                                                .text_size(px(15.))
                                                                .text_color(rgb(accent.light()))
                                                                .child("Sync chats now"),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.))
                                                                .text_color(rgb(0x9A9AA6))
                                                                .child("Fetch latest messages & avatars"),
                                                        ),
                                                )
                                                .child(
                                                    svg()
                                                        .path("icons/refresh.svg")
                                                        .size(px(19.))
                                                        .text_color(rgb(accent.light())),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("storage-clear-cache")
                                                .w_full()
                                                .px(px(14.))
                                                .py(px(13.))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.clear_local_cache(cx);
                                                }))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(2.))
                                                        .child(
                                                            div()
                                                                .text_size(px(15.))
                                                                .text_color(rgb(0xF2A0A0))
                                                                .child("Clear cached chats & activity"),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.))
                                                                .text_color(rgb(0x9A9AA6))
                                                                .child("Keeps your sign-in session active"),
                                                        ),
                                                ),
                                        ),
                                )
                        }
                        SettingsPage::Chats => {
                            let is_compact = self.compact_density;
                            div()
                                .id("settings-chats-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .px(px(14.))
                                .py(px(10.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(section_caption("SHOW IN LIST"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(toggle_item(
                                            "toggle-message-previews",
                                            "Message previews",
                                            "Show the latest message under each chat name",
                                            self.show_previews,
                                            Box::new(|this, cx| {
                                                let next = !this.show_previews;
                                                this.show_previews = next;
                                                this.set_bool_pref(META_SHOW_PREVIEWS, next);
                                                cx.notify();
                                            }),
                                        ))
                                        .child(toggle_item(
                                            "toggle-timestamps",
                                            "Time stamps",
                                            "Show times in chat list and message bubbles",
                                            self.show_timestamps,
                                            Box::new(|this, cx| {
                                                let next = !this.show_timestamps;
                                                this.show_timestamps = next;
                                                this.set_bool_pref(META_SHOW_TIMESTAMPS, next);
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(section_caption("SECTIONS"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(toggle_item(
                                            "toggle-favorites",
                                            "Favorites",
                                            "Keep pinned favorites grouped at the top",
                                            self.show_favorites,
                                            Box::new(|this, cx| {
                                                let next = !this.show_favorites;
                                                this.show_favorites = next;
                                                this.set_bool_pref(META_SHOW_FAVORITES, next);
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(section_caption("MESSAGE DENSITY"))
                                .child(
                                    div()
                                        .w_full()
                                        .p(px(12.))
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .flex()
                                        .flex_row()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id("density-comfy")
                                                .flex_1()
                                                .py(px(10.))
                                                .rounded(px(10.))
                                                .bg(rgb(if !is_compact {
                                                    accent.tint()
                                                } else {
                                                    0x26262C
                                                }))
                                                .border_1()
                                                .border_color(rgb(if !is_compact {
                                                    accent.light()
                                                } else {
                                                    0x35353C
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(14.))
                                                .text_color(rgb(if !is_compact {
                                                    accent.light()
                                                } else {
                                                    0xB8B8C2
                                                }))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_compact_density(false, cx);
                                                }))
                                                .child("Comfy"),
                                        )
                                        .child(
                                            div()
                                                .id("density-compact")
                                                .flex_1()
                                                .py(px(10.))
                                                .rounded(px(10.))
                                                .bg(rgb(if is_compact {
                                                    accent.tint()
                                                } else {
                                                    0x26262C
                                                }))
                                                .border_1()
                                                .border_color(rgb(if is_compact {
                                                    accent.light()
                                                } else {
                                                    0x35353C
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(14.))
                                                .text_color(rgb(if is_compact {
                                                    accent.light()
                                                } else {
                                                    0xB8B8C2
                                                }))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_compact_density(true, cx);
                                                }))
                                                .child("Compact"),
                                        ),
                                )
                                .child(section_caption("COMPOSER"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(toggle_item(
                                            "toggle-enter-to-send",
                                            "Enter key sends message",
                                            "Off inserts a new line instead of sending",
                                            self.enter_to_send,
                                            Box::new(|this, cx| {
                                                let next = !this.enter_to_send;
                                                this.enter_to_send = next;
                                                this.set_bool_pref(META_ENTER_TO_SEND, next);
                                                cx.notify();
                                            }),
                                        )),
                                )
                        }
                        SettingsPage::Privacy => div()
                            .id("settings-privacy-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .px(px(14.))
                            .py(px(10.))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(section_caption("MESSAGING"))
                            .child(
                                div()
                                    .w_full()
                                    .rounded(px(14.))
                                    .bg(rgb(0x1D1D21))
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(toggle_item(
                                        "toggle-read-receipts",
                                        "Read receipts",
                                        "Synced with your Microsoft Teams account",
                                        self.read_receipts,
                                        Box::new(|this, cx| {
                                            this.toggle_read_receipts(cx);
                                        }),
                                    )),
                            )
                            .child(section_caption("REQUESTS"))
                            .child(
                                div()
                                    .id("privacy-open-requests")
                                    .w_full()
                                    .px(px(14.))
                                    .py(px(12.))
                                    .rounded(px(14.))
                                    .bg(rgb(0x1D1D21))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.active_tab = MobileTab::Chats;
                                        this.requests_open = true;
                                        this.settings_page = SettingsPage::Root;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(15.))
                                                    .text_color(rgb(0xF2F2F5))
                                                    .child("Message requests"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(0x9A9AA6))
                                                    .child(format!(
                                                        "{request_count} pending"
                                                    )),
                                            ),
                                    )
                                    .child(
                                        svg()
                                            .path("icons/chevron_right.svg")
                                            .size(px(18.))
                                            .text_color(rgb(0x7A7A86)),
                                    ),
                            ),
                        SettingsPage::About => {
                            let info_row = |label: &'static str, value: String, color: u32, last: bool| {
                                div()
                                    .w_full()
                                    .px(px(14.))
                                    .py(px(11.))
                                    .when(!last, |r| {
                                        r.border_b_1().border_color(rgb(0x26262C))
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(13.))
                                            .text_color(rgb(0x9A9AA6))
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(13.))
                                            .text_color(rgb(color))
                                            .child(value),
                                    )
                            };
                            let link_row = |id: &'static str,
                                            title: &'static str,
                                            subtitle: &'static str,
                                            url: &'static str,
                                            last: bool,
                                            cx: &mut Context<Self>| {
                                div()
                                    .id(id)
                                    .w_full()
                                    .px(px(14.))
                                    .py(px(12.))
                                    .when(!last, |r| {
                                        r.border_b_1().border_color(rgb(0x26262C))
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_external_url(url, cx);
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(14.))
                                                    .text_color(rgb(0xF58A4B))
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(0x9A9AA6))
                                                    .truncate()
                                                    .child(subtitle),
                                            ),
                                    )
                                    .child(
                                        svg()
                                            .path("icons/chevron_right.svg")
                                            .size(px(18.))
                                            .text_color(rgb(0x7A7A86)),
                                    )
                            };

                            div()
                                .id("settings-about-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .px(px(14.))
                                .py(px(18.))
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .w_full()
                                        .py(px(12.))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            img("icons/logo.png")
                                                .size(px(72.))
                                                .rounded(px(18.)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(21.))
                                                .text_color(rgb(0xFFFFFF))
                                                .child("Rusty Teams Mobile"),
                                        )
                                        .child(
                                            div()
                                                .px(px(10.))
                                                .py(px(3.))
                                                .rounded(px(10.))
                                                .bg(rgb(0x3A261A))
                                                .border_1()
                                                .border_color(rgb(0xD96B2B))
                                                .text_size(px(11.))
                                                .text_color(rgb(0xF58A4B))
                                                .child("EXPERIMENTAL BUILD"),
                                        ),
                                )
                                .child(section_caption("BUILD DETAILS"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(info_row(
                                            "Milestone",
                                            experimental_milestone().to_owned(),
                                            0xF2F2F5,
                                            false,
                                        ))
                                        .child(info_row(
                                            "Platform",
                                            "Android · arm64-v8a · GPUI / Vulkan".to_owned(),
                                            0xB8B8C2,
                                            false,
                                        ))
                                        .child(info_row(
                                            "Toolchain",
                                            "SDK 37.2 · BT 37.0.0 · NDK 30".to_owned(),
                                            0xB8B8C2,
                                            false,
                                        ))
                                        .child(info_row(
                                            "Crates",
                                            self.core_status.to_owned(),
                                            0x78C890,
                                            false,
                                        ))
                                        .child(info_row(
                                            "Cache",
                                            self.db_status.clone(),
                                            if self.store.is_some() {
                                                0x78C890
                                            } else {
                                                0xE0B060
                                            },
                                            true,
                                        )),
                                )
                                .child(section_caption("PROJECT & LINKS"))
                                .child(
                                    div()
                                        .w_full()
                                        .rounded(px(14.))
                                        .bg(rgb(0x1D1D21))
                                        .border_1()
                                        .border_color(rgb(0x28282E))
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .child(link_row(
                                            "about-link-repo",
                                            "GitHub Repository",
                                            "github.com/danieldaeschle/rusty-teams",
                                            "https://github.com/danieldaeschle/rusty-teams",
                                            false,
                                            cx,
                                        ))
                                        .child(link_row(
                                            "about-link-pr",
                                            "Experimental Draft PR #2222",
                                            "Android build progress & milestones",
                                            "https://github.com/danieldaeschle/rusty-teams/pull/2222",
                                            false,
                                            cx,
                                        ))
                                        .child(link_row(
                                            "about-link-issue",
                                            "Mobile Tracking Issue #791",
                                            "Roadmap, feedback & discussion",
                                            "https://github.com/danieldaeschle/rusty-teams/issues/791",
                                            false,
                                            cx,
                                        ))
                                        .child(link_row(
                                            "about-link-bugs",
                                            "Report a Bug",
                                            "Open an issue on GitHub",
                                            "https://github.com/danieldaeschle/rusty-teams/issues",
                                            true,
                                            cx,
                                        )),
                                )
                                .child(
                                    div()
                                        .pt(px(8.))
                                        .pb(px(12.))
                                        .text_size(px(11.))
                                        .text_color(rgb(0x7A7A86))
                                        .child("Unofficial experimental client · Built with Rust & GPUI Mobile"),
                                )
                        }
                    }
                }
            }
            .into_any_element()
        };

        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x161618))
            .text_color(rgb(0xF2F2F5));
        #[cfg(target_os = "android")]
        let root = root.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            this.handle_key_down(event, cx);
        }));

        // Hide the bottom tab bar while inside an open chat so the conversation
        // and composer have full screen height (matches mobile Teams).
        let chats_badge = self.chats.iter().any(|c| c.unread || c.request);
        let activity_badge = self.activities.iter().any(|a| a.unread);
        root.child(header)
            .child(body)
            .when(self.open_chat.is_none(), |page| {
                page.child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(nav_bottom))
                        .bg(rgb(0x1A1A1E))
                        .border_t_1()
                        .border_color(rgb(0x26262C))
                        .flex()
                        .flex_row()
                        .gap(px(4.))
                        .child(tab_button(
                            "Chats",
                            self.active_tab == MobileTab::Chats,
                            chats_badge,
                            accent,
                            cx,
                            MobileTab::Chats,
                        ))
                        .child(tab_button(
                            "Activity",
                            self.active_tab == MobileTab::Activity,
                            activity_badge,
                            accent,
                            cx,
                            MobileTab::Activity,
                        ))
                        .child(tab_button(
                            "Settings",
                            self.active_tab == MobileTab::Settings,
                            false,
                            accent,
                            cx,
                            MobileTab::Settings,
                        )),
                )
            })
    }
}

/// Returns the current experimental milestone identifier.
pub fn experimental_milestone() -> &'static str {
    "android-gpui-v16-header-search"
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("rusty-teams-android"),
    );
    jni::install_panic_hook();
    log::info!("android_main: initializing gpui-mobile platform");

    if APP_STARTED.swap(true, Ordering::SeqCst) {
        log::info!("android_main: GPUI platform already initialized; skipping duplicate start");
        return;
    }
    let _platform = jni::init_platform(&app);
    let Some(shared) = jni::shared_platform() else {
        log::error!("android_main: shared_platform() returned None");
        return;
    };

    Application::with_platform(shared.into_rc())
        .with_assets(EmbeddedAssets)
        .run(|cx: &mut App| {
            log::info!("android_main: opening Rusty Teams Mobile window");
            let entity = cx.new(|_| MobileShell::new());
            let back_entity = entity.clone();
            cx.spawn(async move |cx| {
                let mut ticks: u64 = 0;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                    ticks = ticks.wrapping_add(1);
                    if BACK_REQUESTED.load(Ordering::SeqCst)
                        || INSET_DIRTY.swap(false, Ordering::SeqCst)
                    {
                        let _ = back_entity.update(cx, |_, cx| cx.notify());
                    }
                    let _ = back_entity.update(cx, |shell, cx| {
                        if shell.tick_search_anim() {
                            cx.notify();
                        }
                    });
                    if PULL_REFRESH_DIRTY.swap(false, Ordering::SeqCst) {
                        let _ = back_entity.update(cx, |shell, cx| {
                            if shell.open_chat.is_none()
                                && shell.active_tab == MobileTab::Chats
                                && !shell.syncing
                            {
                                shell.request_sync_chats(cx);
                            }
                        });
                    }
                    // Quiet automatic live sync: open chat every ~5s, chat list every ~10s.
                    if ticks % 170 == 0 {
                        let _ = back_entity.update(cx, |shell, cx| {
                            shell.quiet_sync_tick(false, cx);
                        });
                    } else if ticks % 85 == 0 {
                        let _ = back_entity.update(cx, |shell, cx| {
                            shell.quiet_sync_tick(true, cx);
                        });
                    }
                    if IME_DIRTY.swap(false, Ordering::SeqCst) {
                        let actions: Vec<ImeAction> = IME_EVENTS
                            .lock()
                            .ok()
                            .map(|mut q| std::mem::take(&mut *q))
                            .unwrap_or_default();
                        if !actions.is_empty() {
                            let _ = back_entity.update(cx, |shell, cx| {
                                for action in actions {
                                    shell.apply_ime_action(action, cx);
                                }
                            });
                        }
                    }
                    if SIGN_IN_DIRTY.swap(false, Ordering::SeqCst)
                        && let Ok(mut slot) = SIGN_IN_EVENT.lock()
                        && let Some((mode, host, label)) = slot.take()
                    {
                        let _ = back_entity.update(cx, |shell, cx| {
                            shell.apply_sign_in(mode, host, label, cx);
                        });
                    }
                    if SYNC_DIRTY.swap(false, Ordering::SeqCst) {
                        let events: Vec<SyncEvent> = SYNC_EVENTS
                            .lock()
                            .ok()
                            .map(|mut q| std::mem::take(&mut *q))
                            .unwrap_or_default();
                        if !events.is_empty() {
                            let _ = back_entity.update(cx, |shell, cx| {
                                for event in events {
                                    shell.apply_sync_event(event, cx);
                                }
                            });
                        }
                    }
                }
            })
            .detach();
            cx.open_window(WindowOptions::default(), |_, _| entity)
                .expect("failed to open mobile window");
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milestone_is_non_empty() {
        assert_eq!(experimental_milestone(), "android-gpui-v16-header-search");
    }
}

//! Measures sidebar sync, SQLite cache reads, and conversation delta timings against a live session.
//!
//! Run with `cargo run -p teams-core --example cache_probe -- [CONVERSATION]`.
//! Set `CDP_ENDPOINT` to override the default browser endpoint and `DATABASE` to use a custom store path.
//! The output has counts and times only, no names, so that it can go into an issue.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use graph::Graph;
use session::{DEFAULT_ENDPOINT, Session};
use store::{Sidebar, Store};
use teams_core::{SyncConfig, SyncEngine};

fn open_store() -> Arc<Store> {
    let store = match std::env::var_os("DATABASE") {
        Some(path) => Store::open(&PathBuf::from(path)),
        None => Store::open_default(store::account::process()),
    }
    .expect("store");
    Arc::new(store)
}

fn find_target(sidebar: &Sidebar, needle: &str) -> Option<String> {
    let lower = needle.to_lowercase();
    let chats = sidebar
        .chats
        .iter()
        .map(|chat| (chat.id.clone(), chat.title.clone()));
    let channels = sidebar.teams.iter().flat_map(|entry| {
        entry.channels.iter().map(move |channel| {
            (
                channel.id.clone(),
                format!("{} / {}", entry.team.name, channel.name),
            )
        })
    });
    let all: Vec<_> = chats.chain(channels).collect();
    all.iter()
        .find(|(id, _)| id == needle)
        .or_else(|| {
            all.iter()
                .find(|(_, title)| title.to_lowercase().contains(&lower))
        })
        .map(|(id, _)| id.clone())
}

#[tokio::main]
async fn main() {
    let endpoint = std::env::var("CDP_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_owned());
    let session = Session::connect(&endpoint).await.expect("browser");
    let config = SyncConfig {
        chat_limit: std::env::var("CHAT_LIMIT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(200),
        ..SyncConfig::default()
    };
    let engine = SyncEngine::with_config(Graph::new(session), open_store(), config);

    let started = Instant::now();
    let summary = engine.refresh_sidebar().await.expect("refresh sidebar");
    println!(
        "network refresh: {} chats in {} pages (full: {}), teams refreshed: {}, {} teams, {} channels ({} teams failed) in {} ms",
        summary.chats,
        summary.chat_pages,
        summary.full_chat_refresh,
        summary.teams_refreshed,
        summary.teams,
        summary.channels,
        summary.failed_teams,
        started.elapsed().as_millis()
    );

    let started = Instant::now();
    let sidebar = engine.sidebar().expect("sidebar");
    let elapsed = started.elapsed();
    let channels: usize = sidebar.teams.iter().map(|entry| entry.channels.len()).sum();
    let unread = sidebar.chats.iter().filter(|chat| chat.unread).count();
    println!(
        "cache read:      {} chats, {} teams, {channels} channels in {:.2} ms (unread: {unread})",
        sidebar.chats.len(),
        sidebar.teams.len(),
        elapsed.as_secs_f64() * 1000.0
    );

    if let Some(needle) = std::env::args().nth(1) {
        let target_id =
            find_target(&sidebar, &needle).expect("matching chat or channel in sidebar");
        let started = Instant::now();
        let cached = engine
            .open_conversation(&target_id)
            .expect("open conversation");
        println!(
            "conversation:    {} cached messages in {:.2} ms",
            cached.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );

        let started = Instant::now();
        let delta = engine.fetch_newer(&target_id).await.expect("fetch newer");
        println!(
            "network delta:   {} new, {} changed in {} ms (cached now: {})",
            delta.added.len(),
            delta.updated.len(),
            started.elapsed().as_millis(),
            engine
                .store()
                .message_count(&target_id)
                .expect("message count")
        );
    }
}

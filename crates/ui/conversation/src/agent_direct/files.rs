use std::sync::Arc;

use super::Delivery;
use gpui_kit::*;
use mcp::{AgentHub, Proposal};
use teams_core::{FileKind, UploadedFile};

use crate::agent_api;
use crate::app_state::AppState;
use crate::backend::Engine;
use crate::i18n::tr;
use crate::notice::short_error;
use crate::outgoing::OutgoingFile;
use crate::runtime;

enum Upload {
    Staged(store::StagedUpload),
    Untracked(UploadedFile),
}

pub(super) fn send(
    state: &Entity<AppState>,
    engine: Arc<Engine>,
    proposal: Proposal,
    mut delivery: Delivery,
    cx: &mut App,
) {
    let store = engine.store().clone();
    if !agent_api::owns_store(&store, cx) {
        agent_api::hold_for_review(&store, &proposal.conversation_id, cx);
        return;
    }
    let Some(hub) = agent_api::begin_upload(&store, &proposal, cx) else {
        return;
    };
    let receiver = runtime::spawn({
        let proposal = proposal.clone();
        let engine = engine.clone();
        async move {
            let mut uploaded = Vec::new();
            let result = prepare(&engine, &hub, &proposal, &mut delivery, &mut uploaded).await;
            if result.is_err() {
                for item in uploaded {
                    let _ = match item {
                        Upload::Staged(upload) => engine.discard_agent_upload(upload).await,
                        Upload::Untracked(item) => engine.discard_attachment(&item).await,
                    };
                }
            }
            result.map(|shared| (delivery, shared))
        }
    });
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        let result = receiver
            .await
            .unwrap_or_else(|error| Err(short_error(&error)));
        cx.update(|cx| match result {
            Ok((delivery, shared)) => {
                if let Some(state) = state.upgrade() {
                    if !shared {
                        let text = tr("attachments.not_shared");
                        agent_api::notices::raise(&state, text, None, None, cx);
                    }
                    super::deliver_queued(&state, engine, delivery, cx);
                }
            }
            Err(reason) => agent_api::upload_failed(&store, &proposal, reason, cx),
        });
    })
    .detach();
}

/// Uploads the files and queues the message. False when some could not be shared.
async fn prepare(
    engine: &Engine,
    hub: &AgentHub,
    proposal: &Proposal,
    delivery: &mut Delivery,
    uploaded: &mut Vec<Upload>,
) -> Result<bool, String> {
    let mut shared = true;
    let conversation_id = &proposal.conversation_id;
    let check_pending = || {
        if !hub.may_upload(proposal, delivery.target) {
            return Err(tr("proposal.needs_review"));
        }
        Ok(())
    };
    for file in &proposal.files {
        check_pending()?;
        let item = engine
            .upload_attachment_file(conversation_id, &file.name, &file.bytes, |_| {})
            .await
            .map_err(|error| short_error(&error))?;
        if proposal.direct && file.path.is_some() {
            // A guest engine's home-drive file belongs to a different store.
            if item.home_drive {
                uploaded.push(Upload::Untracked(item));
                return Err(tr("proposal.needs_review"));
            }
            let file = store::DiscardedUpload {
                drive_id: item.drive_id.clone(),
                item_id: item.item_id.clone(),
                etag: item.etag.clone(),
            };
            match engine.store().stage_agent_upload(&delivery.id, file) {
                Ok(upload) => uploaded.push(Upload::Staged(upload)),
                Err(error) => {
                    uploaded.push(Upload::Untracked(item));
                    return Err(short_error(&error));
                }
            }
        } else {
            uploaded.push(Upload::Untracked(item.clone()));
        }
        check_pending()?;
        let link = match engine.share_attachment(conversation_id, &item).await {
            Ok(link) => link,
            // The composer sends such a file with a notice. Without a review nobody would see it.
            Err(teams_core::Error::Graph(graph::Error::SharingDenied(_))) if !proposal.direct => {
                shared = false;
                None
            }
            Err(error) => return Err(short_error(&error)),
        };
        let mut reference = item
            .reference()
            .ok_or_else(|| tr("proposal.not_connected"))?;
        if let Some(link) = link.filter(|link| !link.is_empty()) {
            reference.content_url = link;
        }
        delivery.outgoing.files.push(OutgoingFile {
            name: item.name.clone(),
            size: file.bytes.len() as u64,
            kind: FileKind::from_name(&item.name),
            reference,
            uploaded: Some(item),
            access: None,
        });
    }
    let record = delivery
        .record()
        .ok_or_else(|| tr("proposal.not_connected"))?;
    if !hub
        .queue_uploaded(proposal, &record)
        .map_err(|error| short_error(&error))?
    {
        return Err(tr("proposal.needs_review"));
    }
    Ok(shared)
}

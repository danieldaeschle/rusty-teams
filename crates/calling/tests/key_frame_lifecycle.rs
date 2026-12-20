#![cfg(target_os = "linux")]

use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};

fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task")
        .map(|tasks| tasks.count())
        .unwrap_or(0)
}

async fn key_frame_workload() {
    let factory = PeerConnectionFactory::default();
    let connection = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let transceiver = connection
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec![],
                send_encodings: vec![],
            },
        )
        .unwrap();
    let sender = transceiver.sender();
    assert!(sender.generate_key_frame(&[]).is_ok());

    let offer = connection
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    connection.set_local_description(offer).await.unwrap();
    assert!(sender.generate_key_frame(&[]).is_ok());
    assert!(
        sender
            .generate_key_frame(&["not-configured".to_string()])
            .is_err()
    );

    connection.close();
    assert!(sender.generate_key_frame(&[]).is_ok());
    drop(sender);
    drop(transceiver);
    drop(connection);
    drop(factory);
}

#[tokio::test]
async fn key_frame_requests_survive_repeated_setup_and_teardown() {
    key_frame_workload().await;
    let baseline = thread_count();
    for _ in 0..8 {
        key_frame_workload().await;
    }
    let threads = thread_count();
    assert!(
        threads <= baseline + 2,
        "threads {threads} > baseline {baseline}"
    );
}

//! The mapping from Teams state to the published MQTT sensors.

use std::time::Instant;

use calling::{AudioDevice, CallState, CameraDevice, ShareKind, ShareSource};
use integrations::status::{CameraStatus, MicrophoneStatus, UserPresence};
use state::call::{CallKind, CallModel};
use state::data::PresenceKind;
use state::status_publisher::{
    camera_status, hand_raised, in_call, meeting, microphone_status, sharing_screen, snapshot_for,
    user_presence,
};

fn call(kind: CallKind) -> CallModel {
    let mut model = CallModel::test();
    model.kind = kind;
    model.state = CallState::Connected {
        since: Instant::now(),
    };
    model.devices.inputs = vec![AudioDevice {
        index: 0,
        guid: "mic".to_owned(),
        name: "Microphone".to_owned(),
    }];
    model.cameras = vec![CameraDevice {
        key: "cam".to_owned(),
        name: "Camera".to_owned(),
    }];
    model
}

#[test]
fn presence_maps_to_the_five_sensor_states() {
    assert_eq!(
        user_presence(PresenceKind::Available),
        UserPresence::Connected
    );
    assert_eq!(user_presence(PresenceKind::Busy), UserPresence::Busy);
    assert_eq!(
        user_presence(PresenceKind::DoNotDisturb),
        UserPresence::Busy
    );
    assert_eq!(user_presence(PresenceKind::Away), UserPresence::Away);
    assert_eq!(user_presence(PresenceKind::OutOfOffice), UserPresence::Away);
    assert_eq!(
        user_presence(PresenceKind::Offline),
        UserPresence::Invisible
    );
    assert_eq!(user_presence(PresenceKind::Unknown), UserPresence::Offline);
}

#[test]
fn outside_a_call_camera_and_microphone_are_off() {
    assert_eq!(camera_status(None), CameraStatus::Off);
    assert_eq!(microphone_status(None), MicrophoneStatus::Off);
    assert!(!in_call(None));
}

#[test]
fn a_connected_call_reports_its_devices() {
    let call = call(CallKind::Direct);
    assert_eq!(camera_status(Some(&call)), CameraStatus::Off);
    assert_eq!(microphone_status(Some(&call)), MicrophoneStatus::On);

    let mut muted = self::call(CallKind::Direct);
    muted.muted = true;
    assert_eq!(microphone_status(Some(&muted)), MicrophoneStatus::Muted);

    let mut audio_off = self::call(CallKind::Direct);
    audio_off.audio_off = true;
    assert_eq!(microphone_status(Some(&audio_off)), MicrophoneStatus::Muted);

    let mut listen_only = self::call(CallKind::Direct);
    listen_only.listen_only = true;
    assert_eq!(
        microphone_status(Some(&listen_only)),
        MicrophoneStatus::Muted
    );

    let mut camera = self::call(CallKind::Direct);
    camera.camera_on = true;
    assert_eq!(camera_status(Some(&camera)), CameraStatus::InUse);

    let mut no_camera = self::call(CallKind::Direct);
    no_camera.cameras.clear();
    assert_eq!(camera_status(Some(&no_camera)), CameraStatus::NoCamera);
}

#[test]
fn a_call_without_inputs_has_no_microphone() {
    let mut call = call(CallKind::Direct);
    call.devices.inputs.clear();
    assert_eq!(
        microphone_status(Some(&call)),
        MicrophoneStatus::NoMicrophone
    );
}

#[test]
fn any_live_call_sets_the_call_sensor() {
    assert!(in_call(Some(&call(CallKind::Meeting))));
    assert!(in_call(Some(&call(CallKind::Direct))));
    assert!(in_call(Some(&call(CallKind::Group))));
    let mut connecting = call(CallKind::Meeting);
    connecting.state = CallState::Connecting;
    assert!(!in_call(Some(&connecting)));
    assert!(!in_call(None));
}

#[test]
fn only_a_live_meeting_sets_the_meeting_sensor() {
    assert!(meeting(Some(&call(CallKind::Meeting))));
    assert!(!meeting(Some(&call(CallKind::Direct))));
    assert!(!meeting(Some(&call(CallKind::Group))));
    let mut connecting = call(CallKind::Meeting);
    connecting.state = CallState::Connecting;
    assert!(!meeting(Some(&connecting)));
    assert!(!meeting(None));
}

#[test]
fn hand_and_sharing_follow_the_running_call() {
    let mut raised = call(CallKind::Meeting);
    raised.own_hand = Some(1);
    assert!(hand_raised(Some(&raised)));
    assert!(!hand_raised(Some(&call(CallKind::Meeting))));
    assert!(!hand_raised(None));

    let mut direct = call(CallKind::Direct);
    direct.own_hand = Some(1);
    assert!(!hand_raised(Some(&direct)));

    let mut sharing = call(CallKind::Direct);
    sharing.local_share_source = Some(ShareSource {
        id: 7,
        kind: ShareKind::Screen,
        title: String::new(),
    });
    assert!(sharing_screen(Some(&sharing)));
    assert!(!sharing_screen(Some(&call(CallKind::Direct))));
    assert!(!sharing_screen(None));
}

#[test]
fn a_snapshot_combines_presence_with_the_call_and_the_ringing_phone() {
    let mut call = call(CallKind::Meeting);
    call.own_hand = Some(1);
    let snapshot = snapshot_for(PresenceKind::Busy, Some(&call), true);
    assert_eq!(snapshot.presence, UserPresence::Busy);
    assert_eq!(snapshot.microphone, MicrophoneStatus::On);
    assert!(snapshot.in_call);
    assert!(snapshot.meeting);
    assert!(snapshot.hand_raised);
    assert!(snapshot.incoming_call);
    assert!(!snapshot.sharing);

    let ringing = snapshot_for(PresenceKind::Available, None, true);
    assert!(ringing.incoming_call);
    assert!(!ringing.in_call);
    assert!(!ringing.meeting);
}

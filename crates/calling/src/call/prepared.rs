use tokio::sync::oneshot;

use super::*;
use crate::camera::CameraStart;
use crate::control::CallHandle;

/// Teams web gives up a prepared join after the same time.
const PREPARED_LIMIT: Duration = Duration::from_secs(90);

/// What the user chose in the join preview, sent with the click on Join.
pub(crate) struct JoinNow {
    pub camera: CameraStart,
    pub choice: DeviceChoice,
}

/// A meeting join that waits for the click. Teams knows the endpoint but hides it from the
/// others, and no media connection exists yet. Dropping it takes the join back.
pub struct PreparedCall {
    handle: Option<CallHandle>,
    click: Option<oneshot::Sender<JoinNow>>,
}

impl std::fmt::Debug for PreparedCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PreparedCall")
    }
}

impl PreparedCall {
    pub fn new() -> (Self, CallControl) {
        let (handle, mut control) = crate::control::call_channel();
        let (click, clicked) = oneshot::channel();
        control.clicked = Some(clicked);
        let prepared = PreparedCall {
            handle: Some(handle),
            click: Some(click),
        };
        (prepared, control)
    }

    /// Gives the camera back when the preparation failed or timed out: the caller then joins the
    /// normal way.
    pub fn join(
        mut self,
        camera: CameraStart,
        choice: DeviceChoice,
    ) -> std::result::Result<(CallHandle, Click), CameraStart> {
        let sender = self.click.take().expect("only join takes it");
        if sender.is_closed() {
            return Err(camera);
        }
        let handle = self.handle.take().expect("only join takes it");
        let now = JoinNow { camera, choice };
        Ok((handle, Click { sender, now }))
    }
}

/// The click on Join. The call goes on the moment it is sent, so the background, the video quality
/// and the unmute have to be queued on the handle before.
#[must_use = "the join is taken back when the click is dropped"]
pub struct Click {
    sender: oneshot::Sender<JoinNow>,
    now: JoinNow,
}

impl Click {
    pub fn send(self) {
        let _ = self.sender.send(self.now);
    }
}

impl Drop for PreparedCall {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            let _ = handle.commands.send(CallCommand::Hangup);
        }
    }
}

/// Holds the prepared join until the click. The events that arrive meanwhile stay in `callbacks`
/// in their order, so the call answers them right after the click.
pub(super) async fn wait_for_click(
    control: &mut CallControl,
    callbacks: &mut mpsc::UnboundedReceiver<TrouterCallback>,
    mut clicked: oneshot::Receiver<JoinNow>,
    timeline: &Timeline,
) -> Result<JoinNow> {
    let mut waiting = Vec::new();
    let click = async {
        loop {
            tokio::select! {
                biased;
                now = &mut clicked => return now.map_err(|_| Error::Cancelled),
                Some(callback) = callbacks.recv() => {
                    let ended = callback.path.contains("/call/end/");
                    waiting.push(callback);
                    if ended {
                        timeline.record("prepared join", "Teams ended it before the click");
                        return Err(Error::Cancelled);
                    }
                }
            }
        }
    };
    let now = match control.until_hangup(timeout(PREPARED_LIMIT, click)).await? {
        Ok(now) => now?,
        Err(_) => {
            timeline.record("prepared join", "no click in time, taken back");
            return Err(Error::Cancelled);
        }
    };
    timeline.record(
        "prepared join",
        format!("clicked, {} event(s) waiting", waiting.len()),
    );
    let (sender, receiver) = mpsc::unbounded_channel();
    for callback in waiting {
        let _ = sender.send(callback);
    }
    let mut later = std::mem::replace(callbacks, receiver);
    tokio::spawn(async move {
        while let Some(callback) = later.recv().await {
            if sender.send(callback).is_err() {
                return;
            }
        }
    });
    Ok(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callback(path: &str) -> TrouterCallback {
        TrouterCallback {
            request_id: 1,
            content_encoding: None,
            path: path.into(),
            body: "{}".into(),
        }
    }

    #[tokio::test]
    async fn the_click_hands_over_the_choice_and_keeps_every_event_in_order() {
        let (prepared, mut control) = PreparedCall::new();
        let (events, mut callbacks) = mpsc::unbounded_channel();
        events
            .send(callback("callAgent/a/1/call/acceptance/"))
            .unwrap();
        events
            .send(callback("callAgent/a/1/conversation/rosterUpdate/"))
            .unwrap();
        let clicked = control.clicked.take().unwrap();
        let timeline = Timeline::new(false);
        let click = async {
            tokio::task::yield_now().await;
            let (handle, click) = prepared
                .join(CameraStart::Saved, DeviceChoice::Device("c920".into()))
                .expect("still waiting");
            click.send();
            handle
        };
        let (now, _handle) = tokio::join!(
            wait_for_click(&mut control, &mut callbacks, clicked, &timeline),
            click
        );
        let now = now.unwrap();
        assert_eq!(now.camera, CameraStart::Saved);
        assert_eq!(now.choice, DeviceChoice::Device("c920".into()));
        events.send(callback("later")).unwrap();
        let mut paths = Vec::new();
        for _ in 0..3 {
            paths.push(callbacks.recv().await.unwrap().path);
        }
        assert!(paths[0].ends_with("/acceptance/"));
        assert!(paths[1].ends_with("/rosterUpdate/"));
        assert_eq!(paths[2], "later");
    }

    #[tokio::test]
    async fn closing_the_preview_takes_the_join_back() {
        let (prepared, mut control) = PreparedCall::new();
        let (_events, mut callbacks) = mpsc::unbounded_channel();
        let clicked = control.clicked.take().unwrap();
        drop(prepared);
        let timeline = Timeline::new(false);
        let waited = wait_for_click(&mut control, &mut callbacks, clicked, &timeline);
        assert!(matches!(waited.await, Err(Error::Cancelled)));
    }

    #[tokio::test]
    async fn after_teams_ended_it_the_click_gets_its_camera_back() {
        let (prepared, mut control) = PreparedCall::new();
        let (events, mut callbacks) = mpsc::unbounded_channel();
        events.send(callback("callAgent/a/1/call/end/")).unwrap();
        let clicked = control.clicked.take().unwrap();
        let timeline = Timeline::new(false);
        let waited = wait_for_click(&mut control, &mut callbacks, clicked, &timeline);
        assert!(matches!(waited.await, Err(Error::Cancelled)));
        assert_eq!(
            prepared
                .join(CameraStart::Saved, DeviceChoice::SystemDefault)
                .err(),
            Some(CameraStart::Saved)
        );
    }

    #[tokio::test]
    async fn the_call_waits_until_the_settings_are_queued() {
        let (prepared, mut control) = PreparedCall::new();
        let (_events, mut callbacks) = mpsc::unbounded_channel();
        let clicked = control.clicked.take().unwrap();
        let (handle, click) = prepared
            .join(CameraStart::Off, DeviceChoice::SystemDefault)
            .expect("still waiting");
        let timeline = Timeline::new(false);
        {
            let mut waited = Box::pin(wait_for_click(
                &mut control,
                &mut callbacks,
                clicked,
                &timeline,
            ));
            assert!(futures_util::poll!(waited.as_mut()).is_pending());
            handle
                .commands
                .send(CallCommand::SetBackground(BackgroundChoice::Blur))
                .unwrap();
            click.send();
            assert!(waited.await.is_ok());
        }
        assert_eq!(
            control.take_background().unwrap(),
            Some(BackgroundChoice::Blur)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_forgotten_preview_gives_the_join_up() {
        let (_prepared, mut control) = PreparedCall::new();
        let (_events, mut callbacks) = mpsc::unbounded_channel();
        let clicked = control.clicked.take().unwrap();
        let started = Instant::now();
        let timeline = Timeline::new(false);
        let waited = wait_for_click(&mut control, &mut callbacks, clicked, &timeline);
        assert!(matches!(waited.await, Err(Error::Cancelled)));
        assert_eq!(started.elapsed(), PREPARED_LIMIT);
    }
}

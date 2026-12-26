#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sdp: {0}")]
    Sdp(String),
    #[error("signaling: {0}")]
    Signaling(String),
    #[error("signaling: {0}")]
    SignalingUncertain(String),
    #[error("callback: {0}")]
    Callback(String),
    #[error("webrtc: {0}")]
    Webrtc(String),
    #[error("audio: {0}")]
    Audio(String),
    #[error("audio: microphone access denied")]
    MicrophoneDenied,
    #[error("call cancelled")]
    Cancelled,
    #[error(transparent)]
    Session(#[from] session::Error),
    #[error(transparent)]
    Realtime(#[from] chatsvc::Error),
}

impl Error {
    /// Whether the remote peer or service may still have processed the request
    /// even though no definitive response reached us.
    pub fn delivery_uncertain(&self) -> bool {
        matches!(
            self,
            Self::SignalingUncertain(_) | Self::Session(session::Error::WriteInterrupted(_))
        )
    }
}

pub type Result<T> = std::result::Result<T, Error>;

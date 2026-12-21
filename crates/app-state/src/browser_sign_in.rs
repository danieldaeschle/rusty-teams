//! Sign-in progress for the managed Chrome window (Linux/macOS).
//!
//! The session transport waits on CDP while Chrome shows Microsoft login.
//! This state drives splash/banner copy so the user is not stuck on a generic
//! «Signing in» line with no pointer to the browser window.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BrowserSignInState {
    #[default]
    Idle,
    /// Chrome is starting or the login window is being opened.
    Opening,
    /// Visible managed Chrome is waiting for the user to finish Microsoft login.
    AwaitingSignIn,
    /// Login succeeded; Chrome is moving headless / session is finishing.
    Finishing,
    /// Chrome missing or launch failed.
    Failed(String),
}

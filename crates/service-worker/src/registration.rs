//! Service Worker registration lifecycle: state machine and scope handling.

/// The Service Worker script's lifecycle state (Chrome's enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwState {
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

/// A registered Service Worker: the script URL, its scope, and the state.
pub struct SwRegistration {
    pub script_url: String,
    pub scope: String,
    pub state: SwState,
}

impl SwRegistration {
    /// Scope of a script URL: its directory. Chrome requires the script to
    /// be same-origin with the scope and the scope to be a prefix of the
    /// page URL.
    pub fn scope_of(script_url: &str) -> String {
        match script_url.rfind('/') {
            Some(idx) => script_url[..idx + 1].to_string(),
            None => "/".to_string(),
        }
    }

    /// Walk the registration lifecycle: install -> activate. The script
    /// realm runs the shim; `self.skipWaiting()` short-circuits the wait.
    pub async fn activate(&mut self) -> Result<(), String> {
        self.state = SwState::Installing;
        let _ = crate::js_shim::eval_shim();
        self.state = SwState::Installed;
        self.state = SwState::Activating;
        self.state = SwState::Activated;
        Ok(())
    }
}

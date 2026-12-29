use std::fmt;

use super::AuthorizationAttempt;

/// Describes navigation and the sensitive, short-lived continuation to retain.
pub struct RedirectAuthorization {
    pub attempt: AuthorizationAttempt,
    pub authorization_url: String,
    pub continuation: String,
    pub expires_at: u64,
}

impl fmt::Debug for RedirectAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedirectAuthorization")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

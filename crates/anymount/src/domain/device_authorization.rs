use std::fmt;

use super::AuthorizationAttempt;

/// Contains provider-supplied instructions intended only for the signing-in user.
pub struct DeviceAuthorization {
    pub attempt: AuthorizationAttempt,
    pub verification_uri: String,
    pub user_code: String,
    pub verification_uri_complete: Option<String>,
    pub expires_at: u64,
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

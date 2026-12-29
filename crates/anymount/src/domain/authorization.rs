use async_trait::async_trait;

use super::{
    AuthorizationAttempt, CredentialUpdate, DeviceAuthorizationFlow,
    RedirectAuthorizationFlow,
};

/// Interactive sign-in and credential updates for a live connector.
#[async_trait(?Send)]
pub trait Authorization {
    fn device(&self) -> Option<&dyn DeviceAuthorizationFlow> {
        None
    }

    fn redirect(&self) -> Option<&dyn RedirectAuthorizationFlow> {
        None
    }

    /// Cancels only the matching attempt without revoking the existing grant.
    fn cancel(&self, attempt: AuthorizationAttempt);

    /// Allows the next operation to retry a completed temporary renewal failure.
    ///
    /// Returns false for active exchanges and unusable grants. The host must
    /// choose this explicitly: a lost response may have rotated the grant.
    fn retry_renewal(&self) -> bool;

    /// Waits for earlier renewals to publish any changed credentials.
    ///
    /// The host stops starting storage operations before awaiting this barrier,
    /// then reads its last snapshot before releasing ownership.
    async fn settle_renewal(&self);

    /// Returns the latest unsaved credentials without consuming the snapshot.
    ///
    /// Zero means since this connector was loaded; a clean load is not an
    /// update. Changed generations increase and the latest snapshot covers
    /// skipped generations. Advance the saved cursor only after a durable write.
    fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate>;

    /// Returns immediately if a newer generation already exists.
    ///
    /// Dropping the wait does not consume any update. Compare cursors only
    /// within the same owned record.
    async fn wait_for_update(&self, after_generation: u64) -> u64;
}

/// Classifies actionable authorization outcomes without exposing provider data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthorizationError {
    #[error("authorization service temporarily unavailable")]
    Temporary,
    #[error("authorization deployment or configuration is unsupported")]
    Setup,
    #[error("sign-in is required")]
    SignInRequired,
    #[error("resource permission denied")]
    PermissionDenied,
    #[error("authorization was declined")]
    Declined,
    #[error("authorization attempt expired")]
    Expired,
    #[error("authorization attempt cancelled")]
    Cancelled,
    #[error("authorization callback is invalid or already consumed")]
    InvalidCallback,
}

#[cfg(test)]
mod tests {
    use super::{AuthorizationAttempt, CredentialUpdate};
    use crate::domain::{
        CredentialEdit, DeviceAuthorization, RedirectAuthorization,
    };

    #[test]
    fn authorization_debug_output_does_not_disclose_secrets() {
        let redirect = RedirectAuthorization {
            attempt: AuthorizationAttempt::new(1),
            authorization_url: "https://login.example/?state=redirect-secret"
                .into(),
            continuation: "continuation-secret".into(),
            expires_at: 123,
        };
        let device = DeviceAuthorization {
            attempt: AuthorizationAttempt::new(2),
            verification_uri:
                "https://login.example/device?verification-secret".into(),
            user_code: "device-secret".into(),
            verification_uri_complete: Some(
                "https://login.example/complete?complete-secret".into(),
            ),
            expires_at: 456,
        };
        let update = CredentialUpdate {
            generation: 1,
            storage_type: "test",
            fields: vec![CredentialEdit {
                path: &["refresh_token"],
                value: Some(serde_json::json!("refresh-secret")),
            }],
        };
        let output =
            format!("{redirect:?} {device:?} {update:?} {:?}", update.fields);
        for secret in [
            "redirect-secret",
            "continuation-secret",
            "verification-secret",
            "device-secret",
            "complete-secret",
            "refresh-secret",
        ] {
            assert!(!output.contains(secret));
        }
    }
}

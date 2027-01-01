use super::AccessMode;
use async_trait::async_trait;
use futures::future::LocalBoxFuture;
use std::fmt;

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

/// OAuth device sign-in, when supported by the provider.
#[async_trait(?Send)]
pub trait DeviceAuthorizationFlow {
    /// Requests sign-in for the intended storage access.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider cannot start authorization.
    async fn begin_device(
        &self,
        mode: AccessMode,
    ) -> Result<DeviceAuthorization, AuthorizationError>;

    /// Polls until completion; a stale attempt cannot install a grant.
    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError>;
}

/// OAuth redirect sign-in, when supported by the provider.
#[async_trait(?Send)]
pub trait RedirectAuthorizationFlow {
    /// Starts sign-in for the intended storage access.
    ///
    /// Retain the continuation before leaving the page.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider cannot start authorization.
    async fn begin_redirect(
        &self,
        redirect_uri: &str,
        mode: AccessMode,
    ) -> Result<RedirectAuthorization, AuthorizationError>;

    /// Restores sign-in for the same access mode after navigation.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid, expired, or mismatched continuation.
    fn resume_redirect(
        &self,
        continuation: &str,
        mode: AccessMode,
    ) -> Result<AuthorizationAttempt, AuthorizationError>;

    /// Claims a matching callback once, without starting its exchange.
    ///
    /// A mismatch leaves the active attempt intact. Remove the host's persisted
    /// continuation before polling the returned future. A dropped or failed
    /// exchange cannot be replayed, and a superseded attempt cannot install a
    /// grant.
    fn claim_redirect(
        &self,
        callback: &str,
    ) -> Result<
        LocalBoxFuture<'_, Result<(), AuthorizationError>>,
        AuthorizationError,
    >;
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

/// An opaque attempt identity, scoped to one live connector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthorizationAttempt(u64);

impl AuthorizationAttempt {
    /// Wraps a provider-supplied identifier not reused by this connector.
    pub fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the identifier for comparison or transport by the host.
    pub fn get(self) -> u64 {
        self.0
    }
}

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

/// A change to one saved credential field.
pub struct CredentialEdit {
    /// Nonempty object path relative to `storage`, excluding its `type` tag.
    pub path: &'static [&'static str],
    /// Replacement value, or `None` to remove this field.
    pub value: Option<serde_json::Value>,
}

impl fmt::Debug for CredentialEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialEdit")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The latest changed credentials for a connector, not its full configuration.
pub struct CredentialUpdate {
    pub generation: u64,
    /// Provider tag used to reject updates to a different storage type.
    pub storage_type: &'static str,
    /// Unlisted fields, including siblings of a listed path, are left intact.
    pub fields: Vec<CredentialEdit>,
}

impl fmt::Debug for CredentialUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialUpdate")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

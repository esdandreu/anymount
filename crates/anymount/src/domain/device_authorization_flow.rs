use async_trait::async_trait;

use super::{AuthorizationAttempt, AuthorizationError, DeviceAuthorization};

/// OAuth device sign-in, when supported by the provider.
#[async_trait(?Send)]
pub trait DeviceAuthorizationFlow {
    async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError>;

    /// Polls until completion; a stale attempt cannot install a grant.
    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError>;
}

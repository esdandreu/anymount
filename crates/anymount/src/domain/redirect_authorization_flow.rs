use async_trait::async_trait;
use futures::future::LocalBoxFuture;

use super::{AuthorizationAttempt, AuthorizationError, RedirectAuthorization};

/// OAuth redirect sign-in, when supported by the provider.
#[async_trait(?Send)]
pub trait RedirectAuthorizationFlow {
    /// Starts PKCE navigation; retain its continuation before leaving the page.
    async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<RedirectAuthorization, AuthorizationError>;

    fn resume_redirect(
        &self,
        continuation: &str,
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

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

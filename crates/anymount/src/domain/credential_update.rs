use std::fmt;

use super::CredentialEdit;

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

use std::fmt;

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

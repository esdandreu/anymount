use super::ConnectStorageError;

/// Application defaults used when constructing storage connectors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectorContext {
    onedrive_client_id: Option<String>,
}

impl ConnectorContext {
    /// Sets the application's default public OneDrive client ID.
    ///
    /// # Errors
    ///
    /// Returns an error if the supplied client ID is blank.
    pub fn new(
        onedrive_client_id: Option<String>,
    ) -> Result<Self, ConnectStorageError> {
        if onedrive_client_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(ConnectStorageError::Failed {
                kind: "onedrive",
                message: "application OneDrive client ID must not be blank"
                    .into(),
            });
        }
        Ok(Self { onedrive_client_id })
    }

    /// Returns the application default, if one is configured.
    pub fn onedrive_client_id(&self) -> Option<&str> {
        self.onedrive_client_id.as_deref()
    }
}

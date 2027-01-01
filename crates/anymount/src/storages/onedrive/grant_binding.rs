use serde::{Deserialize, Serialize};

pub const FILES_READ_WRITE: &str = "Files.ReadWrite";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum OneDriveAccess {
    #[default]
    Full,
    AppFolder,
    Selected {
        #[serde(default)]
        drive_id: String,
        #[serde(default)]
        item_id: String,
    },
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    #[default]
    Full,
    AppFolder,
    Selected,
    FolderSetup,
}

impl GrantScope {
    pub fn oauth_scope(self) -> &'static str {
        match self {
            Self::Full => FILES_READ_WRITE,
            Self::AppFolder => "Files.ReadWrite.AppFolder",
            Self::Selected => "Files.SelectedOperations.Selected",
            Self::FolderSetup => "Sites.FullControl.All",
        }
    }

    pub fn allows(
        self,
        scopes: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> bool {
        if self == Self::Full {
            return true;
        }
        let expected = self.oauth_scope();
        let mut found = false;
        let mut has_files = self != Self::FolderSetup;
        for scope in scopes {
            let scope = scope.as_ref();
            let scope = scope
                .strip_prefix("https://graph.microsoft.com/")
                .unwrap_or(scope);
            match scope {
                scope if scope == expected => found = true,
                FILES_READ_WRITE if self == Self::FolderSetup => {
                    has_files = true
                }
                "openid" | "profile" | "email" | "offline_access" => {}
                _ => return false,
            }
        }
        found && has_files
    }
}

/// Records the registration and resource to which the provider grant belongs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBinding {
    pub provider: String,
    pub client_id: String,
    pub authority: String,
    pub resource: String,
    #[serde(default)]
    pub scope: GrantScope,
}

impl GrantBinding {
    pub fn new(client_id: &str, resource: &str, scope: GrantScope) -> Self {
        let tenant = match scope {
            GrantScope::Full | GrantScope::AppFolder => "common",
            GrantScope::Selected | GrantScope::FolderSetup => "organizations",
        };
        Self {
            provider: "onedrive".into(),
            client_id: client_id.into(),
            authority: format!(
                "https://login.microsoftonline.com/{tenant}/oauth2/v2.0"
            ),
            resource: resource.into(),
            scope,
        }
    }

    pub fn token_url(&self) -> String {
        format!("{}/token", self.authority)
    }
}

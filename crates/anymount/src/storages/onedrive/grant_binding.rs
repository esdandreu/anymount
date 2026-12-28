use serde::{Deserialize, Serialize};

/// Records the registration and resource to which the provider grant belongs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBinding {
    pub provider: String,
    pub client_id: String,
    pub authority: String,
    pub resource: String,
}

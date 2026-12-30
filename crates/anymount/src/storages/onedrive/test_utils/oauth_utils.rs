use super::super::{OAuthRuntime, OneDriveConfig, OneDriveConnector};
use super::FakeOAuthRuntime;
use crate::domain::{ConnectStorageError, ConnectorContext, CredentialUpdate};
use serde_json::json;

pub fn config() -> OneDriveConfig {
    serde_json::from_value(json!({
        "root":"", "endpoint":"https://graph.microsoft.com/v1.0",
        "client_id":"test-public-client", "access_token":"opaque-old-access",
        "refresh_token":"old-refresh", "token_expiry_buffer_secs":0
    }))
    .expect("OneDrive configuration")
}

pub fn with_runtime(
    config: OneDriveConfig,
    identity: String,
    runtime: OAuthRuntime,
) -> Result<OneDriveConnector, ConnectStorageError> {
    let binding = config.resolve_binding(&ConnectorContext::default())?;
    Ok(OneDriveConnector::new(config, identity, binding, runtime))
}

pub fn connector(fake: &FakeOAuthRuntime) -> OneDriveConnector {
    with_runtime(config(), "record-one".into(), fake.runtime())
        .expect("session")
}

pub fn token(access: &str, refresh: Option<&str>) -> serde_json::Value {
    let mut value = json!({"access_token":access,"token_type":"Bearer","expires_in":3600,"scope":"Files.ReadWrite"});
    if let Some(refresh) = refresh {
        value["refresh_token"] = json!(refresh);
    }
    value
}

pub fn snapshot(connector: &OneDriveConnector) -> serde_json::Value {
    let update = connector.credential_snapshot(0).expect("credential update");
    let mut snapshot = json!({});
    for field in update.fields {
        if let Some(value) = field.value {
            let target = field
                .path
                .iter()
                .fold(&mut snapshot, |current, key| &mut current[*key]);
            *target = value;
        }
    }
    snapshot
}

pub fn credential_field<'a>(
    update: &'a CredentialUpdate,
    path: &[&str],
) -> Option<&'a serde_json::Value> {
    update
        .fields
        .iter()
        .find(|field| field.path == path)
        .expect("credential field")
        .value
        .as_ref()
}

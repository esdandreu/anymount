use super::CredentialSaves;
use crate::{
    ConfigUpdateError, config_repositories::ConfigDir,
    domain::ConnectorObserver, test_utils::mocks::SettledCredentialsConnector,
};
use futures::channel::oneshot;
use std::{sync::Arc, time::Duration};
use tempfile::TempDir;

#[tokio::test]
async fn retries_the_final_snapshot_only_for_the_selected_config() {
    let directory = TempDir::new().expect("temporary config directory");
    let selected = directory.path().join("selected.json");
    let other = directory.path().join("other.json");
    let config = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0","refresh_token":"previous"}}"#;
    std::fs::write(&other, config).expect("write other config");
    let repository = Arc::new(ConfigDir::new(directory.path().to_path_buf()));
    let (mut saves, observer) =
        CredentialSaves::attach(repository, "selected".into());
    let connector = SettledCredentialsConnector::default();
    let (stop, stopped) = oneshot::channel();

    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(Box::new(observer).observe(&connector, stopped), async {
            stop.send(()).expect("signal request drain");
            assert_eq!(saves.finish().await, Err(ConfigUpdateError::Failed));
            std::fs::write(&selected, config).expect("restore selected config");
            saves.finish().await.expect("retry final save");
        });
    })
    .await
    .expect("observer completes");

    let updated: serde_json::Value = serde_json::from_slice(
        &std::fs::read(selected).expect("read saved config"),
    )
    .expect("parse saved config");
    assert_eq!(updated["storage"]["refresh_token"], "rotated");
    assert_eq!(
        std::fs::read_to_string(other).expect("read other config"),
        config
    );
}

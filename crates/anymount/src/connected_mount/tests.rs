use super::*;
use crate::config_repositories::ConfigDir;
use crate::storages::onedrive::FakeOAuthRuntime;
use crate::test_utils::observed_config_repository::ObservedConfigRepository;
use crate::{
    config_repositories::{ConfigLookupError, SaveCredentialsError},
    domain::{Storage, StoragePath},
};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};
use tempfile::tempdir;

const TIMEOUT: Duration = Duration::from_secs(5);
const ORIGINAL: &str = r#"{
    "path": "/mnt/drive", "label": "untouched",
    "storage": {"type": "onedrive", "access_token": "old-access",
                "refresh_token": "old-refresh", "expires_at": 1}
}"#;

fn load(path: &Path) -> (LoadedConfig, ConfigDir, FakeOAuthRuntime) {
    fs::write(path, ORIGINAL).expect("write configuration");
    let repository = ConfigDir::new(path.parent().expect("directory").into());
    let config: Value = serde_json::from_str(ORIGINAL).expect("json");
    let protocol = FakeOAuthRuntime::new(1000);
    let connector = Arc::new(
        protocol
            .connector(
                serde_json::from_value(config["storage"].clone())
                    .expect("provider"),
                path.canonicalize()
                    .expect("path")
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("session"),
    );
    let record = repository
        .load_test_record(path.into(), connector)
        .expect("load record with test connector");
    (record, repository, protocol)
}

fn refresh(protocol: &FakeOAuthRuntime, token: &str) {
    protocol.push_json(
        200,
        json!({
            "access_token": token, "refresh_token": token,
            "token_type": "Bearer", "expires_in": 3600
        }),
    );
    protocol.push_json(200, json!({"value": []}));
}

async fn read_root(storage: &dyn Storage) {
    assert_eq!(
        storage
            .read_dir(StoragePath::root())
            .await
            .expect("list root")
            .count()
            .await,
        0
    );
}

#[tokio::test]
async fn saves_catch_up_without_blocking_reads() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let (repository, outcomes) = ObservedConfigRepository::new(repository);
    let (started, release) = repository.pause_next_save();
    refresh(&protocol, "first");
    protocol.push_json(
        401,
        json!({"error": {"code": "InvalidAuthenticationToken"}}),
    );
    refresh(&protocol, "latest");

    let mut host = ConnectedMount::connect(&record, Arc::new(repository))
        .await
        .expect("host connection");
    let release = release;
    let storage = record.connector().connect().await.expect("storage");
    read_root(storage.as_ref()).await;
    assert_eq!(
        started.recv_timeout(TIMEOUT).expect("first save started"),
        1
    );
    read_root(storage.as_ref()).await;
    assert!(outcomes.try_recv().is_err());
    release.send(()).expect("release save");
    assert_eq!(
        outcomes.recv_timeout(TIMEOUT).expect("first save"),
        (2, Ok(()))
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["access_token"], "latest");
    assert_eq!(saved["label"], "untouched");
    host.disconnect().await.expect("disconnect");
}

#[tokio::test]
async fn failed_save_leaves_storage_usable_and_retries_before_host_exit() {
    for exit in ["disconnect", "unregister", "drop"] {
        let directory = tempdir().expect("directory");
        let path = directory.path().join("drive.json");
        let (record, repository, protocol) = load(&path);
        let (repository, outcomes) = ObservedConfigRepository::new(repository);
        refresh(&protocol, "renewed");
        protocol.push_json(200, json!({"value": []}));
        fs::write(&path, "invalid json").expect("make persistence fail");

        let mut host = ConnectedMount::connect(&record, Arc::new(repository))
            .await
            .expect("host connection");
        let storage = record.connector().connect().await.expect("storage");
        read_root(storage.as_ref()).await;
        assert_eq!(
            outcomes.recv_timeout(TIMEOUT).expect("background save"),
            (1, Err(SaveCredentialsError))
        );
        read_root(storage.as_ref()).await;
        fs::write(&path, ORIGINAL).expect("repair persistence");
        match exit {
            "disconnect" => host.disconnect().await.expect("disconnect"),
            "unregister" => host.unregister().await.expect("unregister"),
            _ => drop(host),
        }
        loop {
            if outcomes.recv_timeout(TIMEOUT).expect("final save finished")
                == (1, Ok(()))
            {
                break;
            }
        }
        let saved: Value =
            serde_json::from_slice(&fs::read(path).expect("file"))
                .expect("json");
        assert_eq!(saved["storage"]["refresh_token"], "renewed");
        assert_eq!(protocol.requests().len(), 3);
    }
}

#[tokio::test]
async fn final_save_failure_keeps_owner_for_retry() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let contender = repository.clone();
    let (repository, outcomes) = ObservedConfigRepository::new(repository);
    refresh(&protocol, "renewed");
    fs::write(&path, "invalid json").expect("make persistence fail");

    let mut host = ConnectedMount::connect(&record, Arc::new(repository))
        .await
        .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    read_root(storage.as_ref()).await;
    drop(storage);
    drop(record);
    assert_eq!(
        outcomes.recv_timeout(TIMEOUT).expect("background save"),
        (1, Err(SaveCredentialsError))
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), host.disconnect())
            .await
            .expect("shutdown should not wait for backoff"),
        Err(DisconnectError::Save(_))
    ));
    assert!(!host.is_connected());
    assert!(matches!(
        contender.find("drive"),
        Err(crate::config_repositories::ConfigLookupError::Busy)
    ));

    fs::write(&path, ORIGINAL).expect("repair persistence");
    host.disconnect().await.expect("retry final save");
    assert!(host.mount.is_some());
    host.unregister()
        .await
        .expect("unregister after disconnect");
    assert!(host.mount.is_none());
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "renewed");
}

#[tokio::test]
async fn cancelled_disconnect_retains_failed_drain_for_retry() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let (repository, outcomes) = ObservedConfigRepository::new(repository);
    let repository = Arc::new(repository);
    refresh(&protocol, "renewed");
    fs::write(&path, "invalid json").expect("make persistence fail");

    let mut host = ConnectedMount::connect(&record, repository.clone())
        .await
        .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    read_root(storage.as_ref()).await;
    assert_eq!(
        outcomes.recv_timeout(TIMEOUT).expect("background save"),
        (1, Err(SaveCredentialsError))
    );
    let (started, release) = repository.pause_next_save();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), host.disconnect())
            .await
            .is_err()
    );
    assert_eq!(started.recv_timeout(TIMEOUT).expect("drain started"), 1);
    let (reply, result) = oneshot::channel();
    host.watch
        .as_ref()
        .expect("watch")
        .stop
        .as_ref()
        .expect("stop sender")
        .send(reply)
        .expect("worker running");
    release.send(()).expect("release drain");
    assert_eq!(
        result.await.expect("drain result"),
        Err(SaveCredentialsError)
    );

    fs::write(&path, ORIGINAL).expect("repair persistence");
    assert!(matches!(
        host.disconnect().await,
        Err(DisconnectError::Save(_))
    ));
    host.disconnect().await.expect("retry final save");
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "renewed");
}

#[tokio::test]
async fn disconnect_waits_for_abandoned_rotation_and_keeps_registration() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let response = protocol.defer_response();
    let mut host =
        ConnectedMount::connect(&record, Arc::new(repository.clone()))
            .await
            .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    let mut read = Box::pin(storage.read_dir(StoragePath::root()));
    assert!(futures::poll!(&mut read).is_pending());
    drop(read);
    tokio::task::yield_now().await;
    drop(storage);
    drop(record);

    assert!(
        tokio::time::timeout(Duration::from_millis(50), host.disconnect())
            .await
            .is_err()
    );
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&json!({
                        "access_token": "rotated", "refresh_token": "rotated",
                        "token_type": "Bearer", "expires_in": 3600
                    }))
                    .expect("response"),
                )
                .expect("response"),
        )
        .expect("exchange remains active");
    tokio::time::timeout(TIMEOUT, async {
        while !host
            .watch
            .as_ref()
            .and_then(|watch| watch.worker.as_ref())
            .is_some_and(thread::JoinHandle::is_finished)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("successful drain stops worker");
    host.disconnect().await.expect("retry disconnect");
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "rotated");
    assert!(matches!(
        repository.find("drive"),
        Err(ConfigLookupError::Busy)
    ));
    assert!(host.mount.is_some());
    host.unregister().await.expect("unregister");
    assert!(host.mount.is_none());
    assert!(repository.find("drive").is_ok());
}

#[tokio::test]
async fn drop_keeps_lease_until_abandoned_rotation_is_saved() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let response = protocol.defer_response();
    let host = ConnectedMount::connect(&record, Arc::new(repository.clone()))
        .await
        .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    let mut read = Box::pin(storage.read_dir(StoragePath::root()));
    assert!(futures::poll!(&mut read).is_pending());
    drop(read);
    tokio::task::yield_now().await;
    drop(storage);
    drop(record);
    drop(host);
    assert!(matches!(
        repository.find("drive"),
        Err(crate::config_repositories::ConfigLookupError::Busy)
    ));
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&json!({
                        "access_token": "rotated", "refresh_token": "rotated",
                        "token_type": "Bearer", "expires_in": 3600
                    }))
                    .expect("response"),
                )
                .expect("response"),
        )
        .expect("exchange remains active");
    tokio::time::timeout(TIMEOUT, async {
        loop {
            if repository.find("drive").is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("watcher releases lease");
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "rotated");
}

#[tokio::test]
async fn final_save_waits_for_renewal_started_by_a_delayed_callback() {
    let dir = tempdir().expect("directory");
    let path = dir.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let (guard, stopped) = oneshot::channel();
    let mut watch = CredentialWatch::start(
        Arc::clone(record.connector()),
        Arc::new(repository),
        Arc::clone(record.record_id().expect("owned record")),
        stopped,
    )
    .expect("watch");
    let mut finish = Box::pin(watch.finish());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut finish)
            .await
            .is_err()
    );
    refresh(&protocol, "after-stop");
    let storage = record.connector().connect().await.expect("storage");
    read_root(storage.as_ref()).await;
    drop(storage);
    drop(guard);
    tokio::time::timeout(TIMEOUT, finish)
        .await
        .expect("wait for callbacks")
        .expect("save after callbacks");
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "after-stop");
}

#[tokio::test]
async fn deliberate_retry_renews_credentials_without_remounting() {
    let dir = tempdir().expect("directory");
    let path = dir.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let mut host = ConnectedMount::connect(&record, Arc::new(repository))
        .await
        .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    protocol.push_error(crate::domain::AuthorizationError::Temporary);
    assert!(matches!(
        storage.read_dir(StoragePath::root()).await,
        Err(crate::domain::ReadDirError::Authorization(
            crate::domain::AuthorizationError::Temporary
        ))
    ));
    assert!(host.retry_renewal());
    assert_eq!(protocol.requests().len(), 1);
    refresh(&protocol, "recovered");
    read_root(storage.as_ref()).await;
    host.disconnect().await.expect("save recovered credentials");
    let saved: Value =
        serde_json::from_slice(&fs::read(path).expect("file")).expect("json");
    assert_eq!(saved["storage"]["refresh_token"], "recovered");
}

#[tokio::test]
async fn failed_background_save_retries_without_another_update() {
    let directory = tempdir().expect("directory");
    let path = directory.path().join("drive.json");
    let (record, repository, protocol) = load(&path);
    let (repository, outcomes) = ObservedConfigRepository::new(repository);
    refresh(&protocol, "renewed");
    fs::write(&path, "invalid json").expect("make persistence fail");

    let mut host = ConnectedMount::connect(&record, Arc::new(repository))
        .await
        .expect("host connection");
    let storage = record.connector().connect().await.expect("storage");
    read_root(storage.as_ref()).await;
    assert_eq!(
        outcomes.recv_timeout(TIMEOUT).expect("failed save"),
        (1, Err(SaveCredentialsError))
    );
    fs::write(&path, ORIGINAL).expect("repair persistence");
    loop {
        if outcomes.recv_timeout(TIMEOUT).expect("retry save") == (1, Ok(())) {
            break;
        }
    }
    host.disconnect().await.expect("disconnect");
}

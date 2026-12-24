use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use futures::{channel::oneshot, poll};

use super::*;
use crate::test_utils::mocks::{
    EmptyRepository, FakeCredentialBinding, LifecycleMount,
    LifecycleRepository, SettledCredentialsConnector,
};

async fn mounted() -> (
    ConfiguredMounts,
    MountId,
    Rc<LifecycleMount>,
    Arc<FakeCredentialBinding>,
) {
    let binding = Arc::new(FakeCredentialBinding::default());
    let (mut saves, observer) = CredentialSaves::attach(binding.clone());
    let (stop, stopped) = oneshot::channel();
    let mount = Rc::new(LifecycleMount::default());
    *mount.stopped.borrow_mut() = Some(stop);
    tokio::task::spawn_local(async move {
        let connector =
            SettledCredentialsConnector::new(Arc::new(AtomicBool::new(false)));
        observer(&connector, stopped, |_| Box::pin(tokio::task::yield_now()))
            .await;
    });
    saves.check_started().await.expect("observer started");
    let id = MountId(0);
    let mut mounts = ConfiguredMounts::new(EmptyRepository);
    mounts.next_id = 1;
    mounts.entries.push(Entry {
        id,
        name: "test".into(),
        path: "/test".into(),
        storage_type: "test".into(),
        opening: Opening::Started,
        mount: Some(Rc::new(mount.clone())),
        saves: Some(saves),
        operation: None,
        connected: true,
        registered: true,
        drained: false,
        removing: false,
        ready: true,
    });
    (mounts, id, mount, binding)
}

#[tokio::test(flavor = "current_thread")]
async fn inactive_mount_has_nothing_to_retry() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, _, _) = mounted().await;
            mounts.entries[0].connected = false;
            assert_eq!(
                mounts.retry_renewal(id).await,
                RetryRenewalOutcome::NothingToRetry
            );
            assert_eq!(
                mounts.retry_renewal(MountId(99)).await,
                RetryRenewalOutcome::NothingToRetry
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_open_does_not_leave_an_owned_entry() {
    let mut mounts = ConfiguredMounts::new(EmptyRepository);
    assert!(matches!(
        mounts.connect("missing").await,
        Err(ManagedMountError::Open(OpenConfigError::Unsupported))
    ));
    assert!(mounts.list().is_empty());
    assert!(mounts.shutdown().await.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn failed_driver_start_retains_final_save_after_cancellation() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, binding) = mounted().await;
            binding.fail.store(true, Ordering::SeqCst);
            let stop = mount.stopped.borrow_mut().take().expect("stop signal");
            let entry = &mut mounts.entries[0];
            entry.mount = None;
            entry.connected = false;
            entry.registered = false;
            entry.ready = false;
            entry.opening = Opening::Driver(Box::pin(async {
                Err(crate::domain::MountError::ObservationUnsupported.into())
            }));
            {
                let connect = mounts.connect("test");
                futures::pin_mut!(connect);
                assert!(poll!(connect.as_mut()).is_pending());
            }
            stop.send(()).expect("driver confirms drain");
            let error =
                mounts.connect("test").await.expect_err("startup failed");
            assert!(matches!(
                error,
                ManagedMountError::Cleanup { first, second }
                if matches!(*first, ManagedMountError::Mount(_))
                    && matches!(*second, ManagedMountError::Save(_))
            ));
            assert!(mounts.status(id).expect("entry retained").save_pending);
            binding.fail.store(false, Ordering::SeqCst);
            mounts.disconnect(id).await.expect("retry final save");
            assert_eq!(
                *binding.generations.lock().expect("generations"),
                vec![1]
            );
            assert!(matches!(
                mounts.connect("test").await,
                Err(ManagedMountError::Open(OpenConfigError::Unsupported))
            ));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_driver_with_lost_observer_retains_unconfirmed_entry() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, _) = mounted().await;
            drop(mount.stopped.borrow_mut().take());
            let entry = &mut mounts.entries[0];
            entry.mount = None;
            entry.connected = false;
            entry.registered = false;
            entry.ready = false;
            entry.opening = Opening::Driver(Box::pin(async {
                Err(crate::domain::MountError::ObservationUnsupported.into())
            }));
            assert!(matches!(
                mounts.connect("test").await,
                Err(ManagedMountError::Cleanup { first, second })
                if matches!(*first, ManagedMountError::Mount(_))
                    && matches!(*second, ManagedMountError::ObserverLost)
            ));
            assert!(mounts.status(id).expect("entry retained").save_pending);
            assert!(matches!(
                mounts.disconnect(id).await,
                Err(ManagedMountError::ObserverLost)
            ));
            mounts
                .abandon_save(id)
                .await
                .expect("abandon unconfirmed save");
            mounts
                .disconnect(id)
                .await
                .expect("cleanup after abandonment");
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_driver_without_observer_leaves_no_entry() {
    let (saves, observation) =
        CredentialSaves::attach(Arc::new(FakeCredentialBinding::default()));
    drop(observation);
    let mut mounts = ConfiguredMounts::new(EmptyRepository);
    mounts.entries.push(Entry {
        id: MountId(0),
        name: "test".into(),
        path: "/test".into(),
        storage_type: "test".into(),
        opening: Opening::Driver(Box::pin(async {
            Err(crate::domain::MountError::ObservationUnsupported.into())
        })),
        mount: None,
        saves: Some(saves),
        operation: None,
        connected: false,
        registered: false,
        drained: false,
        removing: false,
        ready: false,
    });
    assert!(matches!(
        mounts.connect("test").await,
        Err(ManagedMountError::Mount(_))
    ));
    assert!(mounts.status(MountId(0)).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn failed_disconnect_does_not_unregister() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, _) = mounted().await;
            mount.fail_disconnect.set(true);
            assert!(matches!(
                mounts.unregister(id).await,
                Err(ManagedMountError::Disconnect(_))
            ));
            assert_eq!(mount.unregisters.get(), 0);
            mount.fail_disconnect.set(false);
            mounts.unregister(id).await.expect("retry cleanup");
            assert_eq!(mount.unregisters.get(), 1);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn cancelled_startup_is_drained_by_shutdown() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, binding) = mounted().await;
            let (release, gate) = oneshot::channel();
            let entry = &mut mounts.entries[0];
            entry.mount = None;
            entry.connected = false;
            entry.registered = false;
            entry.ready = false;
            let started_mount = mount.clone();
            entry.opening = Opening::Driver(Box::pin(async move {
                gate.await.expect("startup released");
                Ok(Box::new(started_mount) as Box<dyn Mount>)
            }));
            {
                let connect = mounts.connect("test");
                futures::pin_mut!(connect);
                assert!(poll!(connect.as_mut()).is_pending());
            }
            {
                let shutdown = mounts.shutdown();
                futures::pin_mut!(shutdown);
                assert!(poll!(shutdown.as_mut()).is_pending());
            }
            release.send(()).expect("startup retained");
            assert!(mounts.shutdown().await.is_empty());
            assert_eq!(mount.disconnects.get(), 1);
            assert!(!mounts.status(id).expect("entry retained").is_connected);
            assert_eq!(
                *binding.generations.lock().expect("generations"),
                vec![1]
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_unregister_after_drain_retries_without_disconnect() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, binding) = mounted().await;
            mount.fail_unregister.set(true);
            assert!(matches!(
                mounts.unregister(id).await,
                Err(ManagedMountError::Unregister(_))
            ));
            let status = mounts.status(id).expect("failed removal retained");
            assert!(!status.is_connected);
            assert!(status.is_registered);
            assert_eq!(
                *binding.generations.lock().expect("generations"),
                vec![1]
            );
            mount.fail_unregister.set(false);
            mounts.unregister(id).await.expect("retry removal");
            assert_eq!(mount.disconnects.get(), 1);
            assert_eq!(mount.unregisters.get(), 2);
            assert!(mounts.status(id).is_none());
            assert!(matches!(
                mounts.disconnect(id).await,
                Err(ManagedMountError::NotFound)
            ));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn reconnect_replaces_the_old_id() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let repository = LifecycleRepository::default();
            let unregisters = Arc::clone(&repository.unregisters);
            let mut mounts = ConfiguredMounts::new(repository);
            let old = mounts.connect("test").await.expect("first connect");
            mounts.disconnect(old).await.expect("disconnect");
            let new = mounts.connect("test").await.expect("reconnect");
            assert_ne!(old, new);
            assert!(mounts.status(old).is_none());
            assert!(matches!(
                mounts.unregister(old).await,
                Err(ManagedMountError::NotFound)
            ));
            assert!(mounts.status(new).expect("new mount").is_connected);
            assert_eq!(unregisters.load(Ordering::SeqCst), 0);
            mounts.unregister(new).await.expect("remove new mount");
            assert_eq!(unregisters.load(Ordering::SeqCst), 1);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn disconnect_saves_the_final_credentials_once() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, binding) = mounted().await;
            mounts.disconnect(id).await.expect("disconnect and save");
            assert_eq!(
                *binding.generations.lock().expect("generations"),
                vec![1]
            );
            assert!(!mounts.status(id).expect("entry retained").save_pending);
            mounts.unregister(id).await.expect("unregister");
            assert_eq!(mount.disconnects.get(), 1);
            assert_eq!(
                *binding.generations.lock().expect("generations"),
                vec![1]
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_final_save_can_be_abandoned_after_drain() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut mounts, id, mount, binding) = mounted().await;
            assert!(matches!(
                mounts.abandon_save(id).await,
                Err(ManagedMountError::InUse)
            ));
            binding.fail.store(true, Ordering::SeqCst);
            assert!(matches!(
                mounts.disconnect(id).await,
                Err(ManagedMountError::Save(_))
            ));
            assert!(mounts.status(id).expect("entry retained").save_pending);
            mounts.abandon_save(id).await.expect("abandon final save");
            assert!(!mounts.status(id).expect("entry retained").save_pending);
            mounts
                .unregister(id)
                .await
                .expect("remove after abandonment");
            assert_eq!(mount.disconnects.get(), 1);
            assert!(
                binding.generations.lock().expect("generations").is_empty()
            );
        })
        .await;
}

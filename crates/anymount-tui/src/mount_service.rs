use crate::app::MountConfig;
use anymount::{
    config_repositories::ManagedConfigRepository,
    configured_mounts::ConfiguredMounts,
};
use async_trait::async_trait;

#[async_trait(?Send)]
pub trait MountService {
    async fn list(&mut self) -> color_eyre::Result<Vec<MountConfig>>;
    async fn connect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn abandon_save(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn retry_renewal(&self, name: &str) -> bool;
    async fn shutdown(&mut self) -> color_eyre::Result<()>;
}

pub struct AnymountMountService {
    mounts: ConfiguredMounts,
}

impl AnymountMountService {
    pub fn new(repository: impl ManagedConfigRepository + 'static) -> Self {
        Self {
            mounts: ConfiguredMounts::new(repository),
        }
    }
}

#[async_trait(?Send)]
impl MountService for AnymountMountService {
    async fn list(&mut self) -> color_eyre::Result<Vec<MountConfig>> {
        let mounts = self.mounts.list();
        let mut rows = Vec::with_capacity(mounts.len());
        for mount in mounts {
            let mount = if let Some(id) = mount.id {
                self.mounts.refresh_status(id).await?
            } else {
                mount
            };
            rows.push(MountConfig {
                name: mount.name,
                path: mount.path,
                storage_type: mount.storage_type,
                is_connected: mount.is_connected,
                save_pending: mount.save_pending,
                is_owned: mount.id.is_some(),
                authorization_error: mount
                    .authorization_error
                    .map(|error| error.to_string()),
            });
        }
        Ok(rows)
    }

    async fn connect(&mut self, name: &str) -> color_eyre::Result<()> {
        self.mounts.connect(name).await?;
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        let id = self.mounts.id_for_name(name).ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "mount '{name}' is not owned by this session"
            )
        })?;
        self.mounts.disconnect(id).await?;
        Ok(())
    }

    async fn abandon_save(&mut self, name: &str) -> color_eyre::Result<()> {
        let id = self
            .mounts
            .id_for_name(name)
            .filter(|&id| {
                self.mounts.status(id).is_some_and(|mount| {
                    !mount.is_connected && mount.save_pending
                })
            })
            .ok_or_else(|| {
                color_eyre::eyre::eyre!(
                    "mount '{name}' has no stopped pending save"
                )
            })?;
        self.mounts.abandon_save(id).await?;
        Ok(())
    }

    async fn retry_renewal(&self, name: &str) -> bool {
        let Some(id) = self.mounts.id_for_name(name) else {
            return false;
        };
        self.mounts.retry_renewal(id).await
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        let mounts = self.mounts.list();
        let failures = self.mounts.shutdown().await;
        if failures.is_empty() {
            Ok(())
        } else {
            let errors = failures
                .into_iter()
                .map(|(id, error)| {
                    let name = mounts
                        .iter()
                        .find(|mount| mount.id == Some(id))
                        .map(|mount| mount.name.as_str())
                        .unwrap_or("unknown mount");
                    format!("{name}: {error}")
                })
                .collect::<Vec<_>>()
                .join("; ");
            Err(color_eyre::eyre::eyre!(
                "failed to clean up mounts: {errors}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AnymountMountService, MountService};
    use crate::test_utils::TestCatalog;

    #[tokio::test]
    async fn listing_reflects_repository_changes() {
        let catalog = TestCatalog::new(vec![("first", "/first")]);
        let mut service = AnymountMountService::new(catalog.clone());
        assert_eq!(
            service.list().await.expect("list")[0].path,
            std::path::Path::new("/first")
        );
        catalog.set(vec![("first", "/updated"), ("second", "/second")]);
        let rows = service.list().await.expect("refreshed list");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.name == "first"
            && row.path == std::path::Path::new("/updated")));
        assert!(rows.iter().any(|row| row.name == "second"));
        catalog.set(vec![]);
        assert!(service.list().await.expect("empty list").is_empty());
    }

    #[tokio::test]
    async fn connecting_a_removed_configuration_fails() {
        let catalog = TestCatalog::new(vec![("first", "/first")]);
        let mut service = AnymountMountService::new(catalog.clone());
        catalog.set(vec![]);
        assert!(service.connect("first").await.is_err());
    }
}

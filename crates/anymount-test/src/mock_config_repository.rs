use anymount::{Config, ConfigRepository};

#[derive(Debug)]
pub struct MockConfigRepository<F>(pub F);

impl<F, I> ConfigRepository for MockConfigRepository<F>
where
    F: Fn() -> I,
    I: IntoIterator<Item = Config>,
{
    type Config = Config;

    type Iter<'a>
        = I::IntoIter
    where
        Self: 'a;

    fn config_name(config: &Self::Config) -> &str {
        &config.mount.name
    }

    fn list(&self) -> Self::Iter<'_> {
        (self.0)().into_iter()
    }
}

#[cfg(test)]
mod tests {
    use anymount::{config::MountConfig, storages::OneDriveConfig};

    use super::{Config, ConfigRepository, MockConfigRepository};

    fn config(path: &str) -> Config {
        Config {
            mount: MountConfig {
                name: "demo".to_owned(),
                path: path.into(),
                storage: Box::new(OneDriveConfig {
                    root: "/".into(),
                    endpoint: String::new(),
                    access_token: None,
                    refresh_token: None,
                    client_id: None,
                    token_expiry_buffer_secs: None,
                }),
            },
            driver: None,
        }
    }

    #[test]
    fn find_rejects_multiple_valid_records_with_the_same_name() {
        let ambiguous =
            MockConfigRepository(|| [config("/first"), config("/second")]);
        assert!(ambiguous.find("demo").is_err());
        assert!(ambiguous.find("missing").is_err());

        let repository = MockConfigRepository(|| [config("/first")]);
        assert_eq!(
            repository.find("demo").unwrap().mount.path,
            std::path::Path::new("/first")
        );
    }
}

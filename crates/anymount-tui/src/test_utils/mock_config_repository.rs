use std::{cell::RefCell, path::PathBuf, rc::Rc};

use anymount::{
    Config, ConfigRepository, LoadedConfig,
    domain::{ConfigLookupError, MountConfig},
    storages::OneDriveConfig,
};

#[derive(Clone, Default)]
pub struct MockConfigRepository(
    pub Rc<RefCell<Vec<(String, PathBuf)>>>,
    pub Rc<RefCell<Option<PathBuf>>>,
);

impl MockConfigRepository {
    pub fn new(records: Vec<(String, PathBuf)>) -> Self {
        Self(Rc::new(RefCell::new(records)), Rc::default())
    }
}

impl ConfigRepository for MockConfigRepository {
    type Iter<'a> = std::vec::IntoIter<LoadedConfig>;

    fn list(&self) -> Self::Iter<'_> {
        self.0
            .borrow()
            .iter()
            .map(|(name, path)| config(name, path.clone()))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let not_found = || ConfigLookupError {
            name: name.to_owned(),
        };
        let mut matches = self
            .list()
            .filter(|record| record.config().mount.name == name);
        let record = matches.next().ok_or_else(not_found)?;
        if matches.next().is_some() {
            return Err(not_found());
        }
        *self.1.borrow_mut() = Some(record.config().mount.path.clone());
        Ok(record)
    }
}

fn config(name: &str, path: PathBuf) -> LoadedConfig {
    LoadedConfig::new(Config {
        mount: MountConfig {
            name: name.to_owned(),
            path,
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
    })
}

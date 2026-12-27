use crate::domain::{DirEntry, Storage as DomainStorage, StorageConfig, StorageConnector};

#[path = "provider/helpers.rs"]
mod helpers;

struct Backend;
impl DomainStorage for Backend {}

struct Connector;
impl StorageConnector for Connector {}

struct Entry;
impl DirEntry for Entry {}

struct Config<T: Copy>(T);
impl<T: Copy> StorageConfig for Config<T> {}

trait Storage {}
struct Helper;
impl Storage for Helper {}

enum OtherType {
    Value,
}

mod inline {
    struct StillInProviderFile;
}

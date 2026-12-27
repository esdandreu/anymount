#![allow(dead_code)]

mod domain {
    pub trait Storage {}
    pub trait StorageConnector {}
    pub trait DirEntry {}
    pub trait StorageConfig {}
}

#[path = "auxiliary/crates/anymount/src/storages/provider.rs"]
mod provider;

struct OutsideStorages;

fn main() {}

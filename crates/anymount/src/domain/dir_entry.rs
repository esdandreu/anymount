use std::time::SystemTime;

pub trait DirEntry: Send + Sync {
    fn file_name(&self) -> String;
    fn is_dir(&self) -> bool;
    fn size(&self) -> Option<u64>;
    fn accessed(&self) -> Option<SystemTime>;
}

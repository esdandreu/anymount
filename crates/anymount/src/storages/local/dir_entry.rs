use crate::domain::DirEntry;
use std::time::SystemTime;

pub struct LocalDirEntry {
    pub file_name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub accessed: Option<SystemTime>,
}

impl DirEntry for LocalDirEntry {
    fn file_name(&self) -> String {
        self.file_name.clone()
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn size(&self) -> Option<u64> {
        self.size
    }

    fn accessed(&self) -> Option<SystemTime> {
        self.accessed
    }
}

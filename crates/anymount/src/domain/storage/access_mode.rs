/// Access requested from a storage provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessMode {
    Read,
    ReadWrite,
}

impl AccessMode {
    /// Converts the mount's read-only policy into requested access.
    pub fn for_mount(read_only: bool) -> Self {
        if read_only {
            Self::Read
        } else {
            Self::ReadWrite
        }
    }
}

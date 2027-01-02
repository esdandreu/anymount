/// Access requested from a storage provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessMode {
    Read,
    ReadWrite,
}

impl AccessMode {
    pub fn new(read_only: bool) -> Self {
        if read_only {
            Self::Read
        } else {
            Self::ReadWrite
        }
    }
}

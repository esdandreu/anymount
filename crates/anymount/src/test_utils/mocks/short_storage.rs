use crate::domain::{ReadFileAtError, Storage, StoragePath};

pub struct ShortStorage;

#[async_trait::async_trait(?Send)]
impl Storage for ShortStorage {
    async fn read_file_at(
        &self,
        _path: StoragePath,
        _writer: &mut (dyn futures::io::AsyncWrite + Unpin),
        _range: std::ops::Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        Ok(1)
    }
}

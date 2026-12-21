use crate::domain::{DirEntry, ReadDirError};
use crate::drivers::adapters::blocking_storage::BlockingStorage;
use crate::drivers::windows::placeholder_utils::{
    dehydrate_file, get_placeholder_info,
};
use cloud_filter::{
    error::CResult,
    filter::{Request, SyncFilter, info, ticket},
    metadata::Metadata,
    placeholder_file::PlaceholderFile,
    utility::{FileTime, WriteAt as CfWriteAt},
};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::Storage::CloudFilters::CF_PIN_STATE_UNPINNED;

pub struct Callbacks {
    path: PathBuf,
    storage: BlockingStorage,
    pending_dehydrate: Mutex<HashSet<PathBuf>>,
}

impl Callbacks {
    pub fn new(path: PathBuf, storage: BlockingStorage) -> Self {
        Self {
            path,
            storage,
            pending_dehydrate: Mutex::new(HashSet::new()),
        }
    }

    fn emit_telemetry(&self, message: String) {
        tracing::info!(%message);
    }
}

impl SyncFilter for Callbacks {
    fn fetch_data(
        &self,
        request: Request,
        ticket: ticket::FetchData,
        info: info::FetchData,
    ) -> CResult<()> {
        self.emit_telemetry(format!(
            "fetch_data: path={:?}, range={:?}",
            request.path(),
            info.required_file_range()
        ));
        let full_path = request.path().to_path_buf();
        let relative = match full_path.strip_prefix(&self.path) {
            Ok(p) if p.as_os_str().is_empty() => PathBuf::new(),
            Ok(p) => p.to_path_buf(),
            Err(_) => {
                self.emit_telemetry(format!(
                    "request path {:?} is not under sync root {:?}",
                    full_path, self.path
                ));
                return Err(cloud_filter::error::CloudErrorKind::Unsuccessful);
            }
        };
        let range = info.required_file_range();
        let mut writer =
            FetchDataWriter::new(range.clone(), |bytes, offset| {
                CfWriteAt::write_at(&ticket, bytes, offset)
                    .map_err(|error| io::Error::other(error.to_string()))
            });
        crate::domain::StoragePath::try_from(relative)
            .map_err(|_| cloud_filter::error::CloudErrorKind::Unsuccessful)
            .and_then(|path| {
                self.storage
                    .read_file_at(path, &mut writer, range)
                    .and_then(|()| {
                        writer
                            .flush()
                            .map_err(crate::domain::ReadFileAtError::Write)
                    })
                    .map_err(|e| {
                        self.emit_telemetry(format!(
                            "read_file_at failed: {}",
                            e
                        ));
                        cloud_filter::error::CloudErrorKind::Unsuccessful
                    })
            })?;
        CResult::Ok(())
    }

    fn fetch_placeholders(
        &self,
        request: Request,
        ticket: ticket::FetchPlaceholders,
        info: info::FetchPlaceholders,
    ) -> CResult<()> {
        self.emit_telemetry(format!(
            "fetch_placeholders: path={:?}, pattern={:?}",
            request.path(),
            info.pattern()
        ));
        let full_path = request.path().to_path_buf();
        let relative = match full_path.strip_prefix(&self.path) {
            Ok(p) if p.as_os_str().is_empty() => PathBuf::new(),
            Ok(p) => p.to_path_buf(),
            Err(_) => {
                self.emit_telemetry(format!(
                    "request path {:?} is not under sync root {:?}",
                    full_path, self.path
                ));
                return Err(cloud_filter::error::CloudErrorKind::Unsuccessful);
            }
        };
        let path = crate::domain::StoragePath::try_from(relative)
            .map_err(|_| cloud_filter::error::CloudErrorKind::Unsuccessful)?;
        let iter = self.storage.read_dir(path).map_err(|e| {
            self.emit_telemetry(format!("read_dir failed: {}", e));
            cloud_filter::error::CloudErrorKind::Unsuccessful
        })?;
        let blob: Vec<u8> =
            request.path().into_os_string().into_encoded_bytes();
        let mut placeholders =
            collect_placeholders(iter, &blob).map_err(|e| {
                self.emit_telemetry(format!("read_dir failed: {}", e));
                cloud_filter::error::CloudErrorKind::Unsuccessful
            })?;
        if let Err(e) = ticket.pass_with_placeholder(&mut placeholders) {
            self.emit_telemetry(format!(
                "Failed to pass placeholders: {:?}",
                e
            ));
        }
        CResult::Ok(())
    }

    fn cancel_fetch_data(
        &self,
        request: Request,
        _info: info::CancelFetchData,
    ) {
        self.emit_telemetry(format!(
            "cancel_fetch_data: path={:?}",
            request.path()
        ));
    }

    fn cancel_fetch_placeholders(
        &self,
        request: Request,
        _info: info::CancelFetchPlaceholders,
    ) {
        self.emit_telemetry(format!(
            "cancel_fetch_placeholders: path={:?}",
            request.path()
        ));
    }

    fn dehydrate(
        &self,
        request: Request,
        ticket: ticket::Dehydrate,
        info: info::Dehydrate,
    ) -> CResult<()> {
        self.emit_telemetry(format!(
            "dehydrate: path={:?}, reason={:?}, background={}",
            request.path(),
            info.reason(),
            info.background()
        ));
        ticket.pass().map_err(|e| {
            self.emit_telemetry(format!("dehydrate pass failed: {:?}", e));
            cloud_filter::error::CloudErrorKind::Unsuccessful
        })
    }

    fn dehydrated(&self, request: Request, _info: info::Dehydrated) {
        self.emit_telemetry(format!("dehydrated: path={:?}", request.path()));
    }

    fn opened(&self, request: Request, _info: info::Opened) {
        self.emit_telemetry(format!("opened: path={:?}", request.path()));
    }

    fn closed(&self, request: Request, _info: info::Closed) {
        let path = request.path().to_path_buf();
        self.emit_telemetry(format!("closed: path={:?}", path));
        if self.pending_dehydrate.lock().remove(&path) {
            if let Err(e) = dehydrate_file(&path) {
                tracing::error!(error = %e, "dehydrate_file failed");
            }
        }
    }

    fn delete(
        &self,
        request: Request,
        _ticket: ticket::Delete,
        _info: info::Delete,
    ) -> CResult<()> {
        self.emit_telemetry(format!("delete: path={:?}", request.path()));
        CResult::Ok(())
    }

    fn deleted(&self, request: Request, _info: info::Deleted) {
        self.emit_telemetry(format!("deleted: path={:?}", request.path()));
    }

    fn rename(
        &self,
        request: Request,
        _ticket: ticket::Rename,
        info: info::Rename,
    ) -> CResult<()> {
        self.emit_telemetry(format!(
            "rename: from={:?} to={:?}",
            request.path(),
            info.target_path()
        ));
        CResult::Ok(())
    }

    fn renamed(&self, request: Request, info: info::Renamed) {
        self.emit_telemetry(format!(
            "renamed: from={:?} to={:?}",
            info.source_path(),
            request.path()
        ));
    }

    fn state_changed(&self, changes: Vec<PathBuf>) {
        for path in changes {
            self.emit_telemetry(format!("state_changed: path={:?}", path));
            let file_info = match get_placeholder_info(&path) {
                Ok(info) => info,
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        "get_placeholder_info failed"
                    );
                    continue;
                }
            };
            self.emit_telemetry(format!("file_info: {:?}", file_info));
            if file_info.pin_state == CF_PIN_STATE_UNPINNED
                && file_info.on_disk_size > 0
            {
                if let Err(e) = dehydrate_file(&path) {
                    tracing::warn!(
                        error = %e,
                        "dehydrate_file on state_changed failed; flagging \
                         for pending dehydration"
                    );
                    self.pending_dehydrate.lock().insert(path);
                }
            }
        }
    }
}

fn collect_placeholders(
    entries: impl Iterator<Item = Result<Box<dyn DirEntry>, ReadDirError>>,
    blob: &[u8],
) -> Result<Vec<PlaceholderFile>, ReadDirError> {
    entries
        .map(|entry| {
            let entry = entry?;
            Ok(PlaceholderFile::new(entry.file_name())
                .metadata(
                    (if entry.is_dir() {
                        Metadata::directory()
                    } else {
                        Metadata::file()
                    })
                    .size(entry.size().expect("native storage validates size"))
                    .accessed(system_time_to_file_time(
                        entry
                            .accessed()
                            .expect("native storage validates access time"),
                    )),
                )
                .mark_in_sync()
                .overwrite()
                .blob(blob.to_vec()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mocks::TestDirEntry;

    fn entry() -> Box<dyn DirEntry> {
        Box::new(TestDirEntry {
            name: "note".into(),
            is_directory: false,
            size: Some(1),
            accessed: Some(SystemTime::UNIX_EPOCH),
        })
    }

    #[test]
    fn collects_successful_placeholders() {
        let placeholders = collect_placeholders(
            vec![Ok(entry()), Ok(entry())].into_iter(),
            b"root",
        )
        .expect("collect placeholders");
        assert_eq!(placeholders.len(), 2);
    }

    #[test]
    fn rejects_partial_placeholder_results() {
        let result = collect_placeholders(
            vec![Ok(entry()), Err(ReadDirError::Disconnected), Ok(entry())]
                .into_iter(),
            b"root",
        );
        assert!(matches!(result, Err(ReadDirError::Disconnected)));
    }

    #[test]
    fn final_transfer_waits_for_explicit_flush() {
        for length in [1, CF_TRANSFER_CHUNK] {
            let mut transferred = Vec::new();
            {
                let mut writer = FetchDataWriter::new(
                    0..length as u64,
                    |bytes: &[u8], offset| {
                        transferred.push((offset, bytes.len()));
                        Ok(())
                    },
                );
                writer.write_all(&vec![1; length]).expect("buffer");
            }
            assert!(
                transferred.is_empty(),
                "drop must not submit the last block"
            );
            let mut writer = FetchDataWriter::new(
                0..length as u64,
                |bytes: &[u8], offset| {
                    transferred.push((offset, bytes.len()));
                    Ok(())
                },
            );
            writer.write_all(&vec![1; length]).expect("buffer");
            writer.flush().expect("commit");
            assert_eq!(transferred, [(0, length)]);
        }
    }
}

// Cloud Filter transfers use 4 KiB blocks except for the final range tail.
const CF_TRANSFER_CHUNK: usize = 4096;

struct FetchDataWriter<F> {
    transfer: F,
    range_end: u64,
    buffer: Vec<u8>,
    next_offset: u64,
}

impl<F: FnMut(&[u8], u64) -> io::Result<()>> FetchDataWriter<F> {
    fn new(range: std::ops::Range<u64>, transfer: F) -> Self {
        Self {
            transfer,
            range_end: range.end,
            buffer: Vec::with_capacity(CF_TRANSFER_CHUNK),
            next_offset: range.start,
        }
    }

    fn transfer_buffer(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            (self.transfer)(&self.buffer, self.next_offset)?;
            self.next_offset += self.buffer.len() as u64;
            self.buffer.clear();
        }
        Ok(())
    }
}

impl<F: FnMut(&[u8], u64) -> io::Result<()>> Write for FetchDataWriter<F> {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let accepted_end = self.next_offset + self.buffer.len() as u64;
        if bytes.len() as u64 > self.range_end - accepted_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fetch_data: write exceeds requested range",
            ));
        }
        let count = bytes.len();
        while !bytes.is_empty() {
            let take = bytes.len().min(CF_TRANSFER_CHUNK - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == CF_TRANSFER_CHUNK
                && self.range_end > self.next_offset + self.buffer.len() as u64
            {
                self.transfer_buffer()?;
            }
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.transfer_buffer()
    }
}

fn system_time_to_file_time(st: SystemTime) -> FileTime {
    st.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| FileTime::from_unix_time(d.as_secs() as i64).ok())
        .unwrap_or_else(FileTime::now)
}

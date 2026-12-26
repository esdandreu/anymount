use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt, io::AsRawHandle};
use std::path::Path;

use ::windows::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtSetInformationFile,
};
use ::windows::Win32::{
    Foundation::{BOOL, HANDLE, HLOCAL, LocalFree, RtlNtStatusToDosError},
    Security::{
        ACL, ACL_SIZE_INFORMATION, ATTRIBUTE_SECURITY_INFORMATION,
        AclSizeInformation,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo},
        DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
        GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SCOPE_SECURITY_INFORMATION,
        SE_DACL_PROTECTED, SE_SACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_ENCRYPTED, FILE_GENERIC_WRITE, FILE_RENAME_INFO,
        WRITE_DAC,
    },
    System::IO::IO_STATUS_BLOCK,
};
use cap_std::fs::Dir;

use super::permission_mismatch;

pub const STAGE_ACCESS: u32 = FILE_GENERIC_WRITE.0 | DELETE.0 | WRITE_DAC.0;

pub fn preserve(source: &File, destination: &File) -> io::Result<()> {
    let encrypted = FILE_ATTRIBUTE_ENCRYPTED.0;
    if source.metadata()?.file_attributes() & encrypted
        != destination.metadata()?.file_attributes() & encrypted
    {
        return Err(permission_mismatch());
    }

    let original = Descriptor::read(source)?;
    let staged = Descriptor::read(destination)?;
    if !original.same_owner_and_restrictions(&staged)? {
        return Err(permission_mismatch());
    }
    if original.same_dacl(&staged)? {
        return Ok(());
    }
    if original.dacl.is_null() {
        return Err(permission_mismatch());
    }

    let protection = if original.dacl_protected() {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    // SAFETY: Both the destination handle and the source DACL remain live.
    let status = unsafe {
        SetSecurityInfo(
            HANDLE(destination.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            PSID::default(),
            PSID::default(),
            Some(original.dacl),
            None,
        )
    };
    status.ok().map_err(io::Error::other)?;
    let staged = Descriptor::read(destination)?;
    if !original.same_owner_and_restrictions(&staged)?
        || !original.same_dacl(&staged)?
    {
        return Err(permission_mismatch());
    }
    Ok(())
}

#[derive(Default)]
struct Descriptor {
    raw: PSECURITY_DESCRIPTOR,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
    restrictions: *mut ACL,
    control: u16,
}

impl Descriptor {
    fn read(file: &File) -> io::Result<Self> {
        let mut result = Self::default();
        // SAFETY: The handle is live and Windows writes into the given fields.
        unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION
                    | OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION
                    | LABEL_SECURITY_INFORMATION
                    | ATTRIBUTE_SECURITY_INFORMATION
                    | SCOPE_SECURITY_INFORMATION,
                Some(&mut result.owner),
                Some(&mut result.group),
                Some(&mut result.dacl),
                None,
                Some(&mut result.raw),
            )
            .ok()
            .map_err(io::Error::other)?;
            GetSecurityDescriptorControl(
                result.raw,
                &mut result.control,
                &mut 0,
            )
            .map_err(io::Error::other)?;
            GetSecurityDescriptorSacl(
                result.raw,
                &mut BOOL::default(),
                &mut result.restrictions,
                &mut BOOL::default(),
            )
            .map_err(io::Error::other)?;
        }
        Ok(result)
    }

    fn dacl_protected(&self) -> bool {
        self.control & SE_DACL_PROTECTED.0 != 0
    }

    fn same_dacl(&self, other: &Self) -> io::Result<bool> {
        // SAFETY: The DACL pointers are null or owned by their descriptors.
        unsafe {
            Ok(self.dacl_protected() == other.dacl_protected()
                && self.aces(self.dacl)? == other.aces(other.dacl)?)
        }
    }

    fn same_owner_and_restrictions(&self, other: &Self) -> io::Result<bool> {
        if [self.owner, self.group, other.owner, other.group]
            .iter()
            .any(|sid| sid.0.is_null())
        {
            return Ok(false);
        }
        // SAFETY: All SIDs and non-null ACL pointers are descriptor-owned.
        unsafe {
            Ok(EqualSid(self.owner, other.owner).is_ok()
                && EqualSid(self.group, other.group).is_ok()
                && self.control & SE_SACL_PROTECTED.0
                    == other.control & SE_SACL_PROTECTED.0
                && self.aces(self.restrictions)?.unwrap_or_default()
                    == other.aces(other.restrictions)?.unwrap_or_default())
        }
    }

    // `acl` must be null or refer to an ACL owned by this descriptor.
    unsafe fn aces(&self, acl: *const ACL) -> io::Result<Option<&[u8]>> {
        if acl.is_null() {
            return Ok(None);
        }
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: The descriptor owns the ACL and Windows fills `size`.
        unsafe {
            GetAclInformation(
                acl,
                (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        }
        .map_err(io::Error::other)?;
        let header = size_of::<ACL>();
        // SAFETY: The initialized ACE data immediately follows the ACL header.
        Ok(Some(unsafe {
            std::slice::from_raw_parts(
                acl.cast::<u8>().add(header),
                size.AclBytesInUse as usize - header,
            )
        }))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: The pointer is null or was allocated by GetSecurityInfo.
        let _ = unsafe { LocalFree(HLOCAL(self.raw.0)) };
    }
}

const MAX_NAME: usize = 255;

#[repr(C)]
struct RenameInfo {
    replace_if_exists: u32,
    parent: HANDLE,
    name_bytes: u32,
    name: [u16; MAX_NAME + 3],
}

const _: () = assert!(
    offset_of!(RenameInfo, parent)
        == offset_of!(FILE_RENAME_INFO, RootDirectory)
);
const _: () = assert!(
    offset_of!(RenameInfo, name) == offset_of!(FILE_RENAME_INFO, FileName)
);

pub fn publish(file: &File, parent: &Dir, name: &OsStr) -> io::Result<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut info = RenameInfo {
        replace_if_exists: 1,
        parent: HANDLE(parent.as_raw_handle()),
        name_bytes: 0,
        name: [0; MAX_NAME + 3],
    };
    for (index, unit) in name.encode_wide().enumerate() {
        if index >= MAX_NAME || unit == 0 || unit == u16::from(b':') {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        info.name[index] = unit;
        info.name_bytes += size_of::<u16>() as u32;
    }
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: The file handle is synchronous, the directory handle is live,
    // and `info` has the layout and capacity of FILE_RENAME_INFORMATION.
    let status = unsafe {
        NtSetInformationFile(
            HANDLE(file.as_raw_handle()),
            &mut status_block,
            (&raw const info).cast::<c_void>(),
            size_of::<RenameInfo>() as u32,
            FileRenameInformation,
        )
    };
    if status.0 < 0 {
        // SAFETY: The status was returned by NtSetInformationFile.
        return Err(io::Error::from_raw_os_error(unsafe {
            RtlNtStatusToDosError(status)
        } as i32));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Storage, StoragePath, storages::LocalStorage};
    use ::windows::Win32::Storage::FileSystem::READ_CONTROL;
    use futures::io::AsyncWriteExt;
    use std::{os::windows::fs::OpenOptionsExt, path::PathBuf};

    #[tokio::test(flavor = "current_thread")]
    async fn replacement_preserves_protected_dacl() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("note");
        std::fs::write(&path, b"old").expect("write destination");
        let source = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL.0 | WRITE_DAC.0)
            .open(&path)
            .expect("open destination security");
        let inherited =
            Descriptor::read(&source).expect("read inherited permissions");
        assert!(!inherited.dacl.is_null());
        // SAFETY: The file handle and descriptor-owned ACL remain live.
        unsafe {
            SetSecurityInfo(
                HANDLE(source.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                PSID::default(),
                PSID::default(),
                Some(inherited.dacl),
                None,
            )
        }
        .ok()
        .expect("protect destination ACL");

        let original =
            Descriptor::read(&source).expect("read protected permissions");
        assert!(original.dacl_protected());
        drop(source);
        let storage = LocalStorage::new(dir.path().to_path_buf());
        let target =
            StoragePath::try_from(PathBuf::from("note")).expect("storage path");
        let mut session =
            storage.start_write_file(target).await.expect("start");
        session.write_all(b"new").await.expect("stage contents");
        session.finish().await.expect("publish");

        let replacement = File::open(&path).expect("open replacement");
        let updated = Descriptor::read(&replacement)
            .expect("read replacement permissions");
        assert!(original.same_dacl(&updated).expect("compare permissions"));
        assert_eq!(std::fs::read(path).expect("read replacement"), b"new");
    }
}

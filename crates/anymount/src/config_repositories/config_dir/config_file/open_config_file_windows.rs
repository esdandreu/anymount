use std::fs::{File, Metadata};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::Win32::{
    Foundation::{BOOL, HANDLE, HLOCAL, LocalFree},
    Security::{
        ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
        GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SE_DACL_PROTECTED,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    },
};

use super::replace_and_sync;
use crate::domain::ConfigUpdateError;

pub fn open_config_file(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file handle is live and the output points to writable storage.
    unsafe {
        GetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            &mut information,
        )
    }
    .map_err(io::Error::other)?;
    Ok((
        u64::from(information.dwVolumeSerialNumber),
        (u64::from(information.nFileIndexHigh) << 32)
            | u64::from(information.nFileIndexLow),
    ))
}

pub fn open_lock(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    validate_lock(&file)?;
    Ok(file)
}

pub fn validate_lock(file: &File) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || !has_single_link(file, &metadata)?
    {
        return Err(io::Error::other("invalid transaction lock"));
    }
    Ok(())
}

pub fn has_single_link(file: &File, _: &Metadata) -> io::Result<bool> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file handle is live and the output points to writable storage.
    unsafe {
        GetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            &mut information,
        )
    }
    .map_err(io::Error::other)?;
    Ok(information.nNumberOfLinks == 1)
}

pub fn owner_mismatch(
    _: &Metadata,
    _: &[&Path],
) -> io::Result<Option<(u32, u32)>> {
    Ok(None)
}

pub struct ConfigFileSecurity(WindowsFileSecurity);

impl ConfigFileSecurity {
    pub fn from_open_file(file: File) -> io::Result<Self> {
        let security = WindowsFileSecurity::read(&file)?;
        // Another writer may need to replace the file during patch preparation.
        drop(file);
        Ok(Self(security))
    }

    pub fn create_staging_file(
        self,
        directory: &Path,
    ) -> io::Result<tempfile::NamedTempFile> {
        use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
        use windows::Win32::Security::SECURITY_ATTRIBUTES;
        use windows::Win32::Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
            FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
        };
        use windows::core::PCWSTR;

        let security = self.0;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.descriptor.0,
            ..Default::default()
        };
        let temporary =
            tempfile::Builder::new().make_in(directory, |path| {
                let path: Vec<u16> =
                    path.as_os_str().encode_wide().chain(Some(0)).collect();
                // SAFETY: The path and security attributes remain valid for the call.
                let handle = unsafe {
                    CreateFileW(
                        PCWSTR(path.as_ptr()),
                        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                        FILE_SHARE_DELETE,
                        Some(&attributes),
                        CREATE_NEW,
                        FILE_ATTRIBUTE_NORMAL,
                        HANDLE::default(),
                    )
                }
                .map_err(|error| {
                    std::io::Error::from_raw_os_error(error.code().0 & 0xffff)
                })?;
                // SAFETY: CreateFileW returned a newly owned file handle.
                Ok(unsafe { std::fs::File::from_raw_handle(handle.0) })
            })?;
        // Creation can recompute inherited ACEs or normalize integrity labels.
        // Reject changes before writing; the rename carries this descriptor.
        if !security
            .matches(&WindowsFileSecurity::read(temporary.as_file())?)?
        {
            return Err(std::io::Error::other(
                "replacement file security differs from the original",
            ));
        }
        Ok(temporary)
    }
}

pub fn replace_config_file(
    temporary: tempfile::NamedTempFile,
    target: &Path,
    _directory: &Path,
) -> Result<(), ConfigUpdateError> {
    replace_and_sync(temporary, target, || Ok(()))
}

pub fn confirm_durability(target: &Path, _: &Path) -> io::Result<()> {
    File::open(target)?.sync_all()
}

pub fn rename_staged_file(
    temporary: tempfile::NamedTempFile,
    target: &Path,
) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_RENAME_INFO, FILE_RENAME_INFO_0, FileRenameInfoEx,
        SetFileInformationByHandle,
    };

    const DELETE_ACCESS: u32 = 0x0001_0000;
    const REPLACE_OPEN_TARGET: u32 = 0x1 | 0x2;

    let identity = file_identity(temporary.as_file())?;
    let path = match temporary.into_temp_path().persist(target) {
        Ok(()) => return Ok(()),
        Err(error) => error.path,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(DELETE_ACCESS)
        .open(&path)?;
    if file_identity(&file)? != identity
        || !has_single_link(&file, &file.metadata()?)?
    {
        return Err(io::Error::other("staging file changed"));
    }
    let name: Vec<u16> = target.as_os_str().encode_wide().collect();
    let name_len = u32::try_from(name.len() * 2)
        .map_err(|_| io::Error::other("target path too long"))?;
    let size =
        std::mem::offset_of!(FILE_RENAME_INFO, FileName) + name_len as usize;
    let size_u32 = u32::try_from(size)
        .map_err(|_| io::Error::other("target path too long"))?;
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: The aligned buffer fits the header and the full UTF-16 name.
    unsafe {
        (*info).Anonymous = FILE_RENAME_INFO_0 {
            Flags: REPLACE_OPEN_TARGET,
        };
        (*info).FileNameLength = name_len;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast(),
            name.len(),
        );
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileRenameInfoEx,
            info.cast(),
            size_u32,
        )
    }
    .map_err(io::Error::other)
}

#[derive(Default)]
struct WindowsFileSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
    labels: *mut ACL,
}

impl WindowsFileSecurity {
    #[cfg(test)]
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::READ_CONTROL;

        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL.0)
            .open(path)?;
        Self::read(&file)
    }

    fn read(file: &std::fs::File) -> std::io::Result<Self> {
        let mut security = Self::default();
        // SAFETY: The handle is live and outputs point to writable storage.
        unsafe {
            GetSecurityInfo(
                HANDLE(file.as_raw_handle()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION
                    | OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION
                    | LABEL_SECURITY_INFORMATION,
                Some(&mut security.owner),
                Some(&mut security.group),
                Some(&mut security.dacl),
                None,
                Some(&mut security.descriptor),
            )
        }
        .ok()
        .map_err(std::io::Error::other)?;
        // SAFETY: The descriptor is live and the outputs are writable.
        unsafe {
            GetSecurityDescriptorSacl(
                security.descriptor,
                &mut BOOL::default(),
                &mut security.labels,
                &mut BOOL::default(),
            )
        }
        .map_err(std::io::Error::other)?;
        Ok(security)
    }

    fn is_dacl_protected(&self) -> std::io::Result<bool> {
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: The live descriptor owns the control field.
        unsafe {
            GetSecurityDescriptorControl(
                self.descriptor,
                &mut control,
                &mut revision,
            )
        }
        .map_err(std::io::Error::other)?;
        Ok(control & SE_DACL_PROTECTED.0 != 0)
    }

    /// The ACL pointer must be null or refer to an ACL in this descriptor.
    unsafe fn aces(&self, acl: *const ACL) -> std::io::Result<Option<&[u8]>> {
        if acl.is_null() {
            return Ok(None);
        }
        let mut size = ACL_SIZE_INFORMATION::default();
        // SAFETY: The live descriptor owns the ACL and the output fits `size`.
        unsafe {
            GetAclInformation(
                acl,
                (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        }
        .map_err(std::io::Error::other)?;
        let header = std::mem::size_of::<ACL>();
        // SAFETY: The ACL header is followed by the initialized ACE bytes
        // counted by GetAclInformation, without trailing free space.
        let aces = unsafe {
            std::slice::from_raw_parts(
                acl.cast::<u8>().add(header),
                size.AclBytesInUse as usize - header,
            )
        };
        Ok(Some(aces))
    }

    fn matches(&self, other: &Self) -> std::io::Result<bool> {
        if self.owner.0.is_null()
            || other.owner.0.is_null()
            || self.group.0.is_null()
            || other.group.0.is_null()
        {
            return Ok(false);
        }
        // SAFETY: Both descriptors own their respective owner and group SIDs.
        let same_sids = unsafe {
            EqualSid(self.owner, other.owner).is_ok()
                && EqualSid(self.group, other.group).is_ok()
        };
        // SAFETY: Both descriptors own their respective ACLs.
        unsafe {
            Ok(same_sids
                && self.is_dacl_protected()? == other.is_dacl_protected()?
                && self.aces(self.dacl)? == other.aces(other.dacl)?
                && self.aces(self.labels)?.unwrap_or_default()
                    == other.aces(other.labels)?.unwrap_or_default())
        }
    }
}

impl Drop for WindowsFileSecurity {
    fn drop(&mut self) {
        // SAFETY: The pointer is null or was allocated by GetSecurityInfo.
        let _ = unsafe { LocalFree(HLOCAL(self.descriptor.0)) };
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::TempDir;

    use super::super::super::tests::renewed_config;
    use super::{
        BOOL, ConfigFileSecurity, ConfigUpdateError, DACL_SECURITY_INFORMATION,
        GetSecurityDescriptorSacl, HLOCAL, LABEL_SECURITY_INFORMATION,
        LocalFree, PSID, SE_FILE_OBJECT, WindowsFileSecurity,
        rename_staged_file,
    };
    use crate::{ConfigRepository, config_repositories::ConfigDir};

    fn windows_dacl(path: &std::path::Path) -> (bool, String) {
        use windows::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW,
            SDDL_REVISION_1,
        };
        use windows::core::PWSTR;

        let security =
            WindowsFileSecurity::open(path).expect("read descriptor");
        let mut text = PWSTR::null();
        // SAFETY: The descriptor is valid and Windows allocates the text.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                security.descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .expect("format DACL");
            let result = text.to_string();
            let _ = LocalFree(HLOCAL(text.0.cast()));
            let mut sddl = result.expect("DACL string");
            let first_ace = sddl.find('(').expect("DACL ACEs");
            let protected = sddl[..first_ace].contains('P');
            (protected, sddl.split_off(first_ace))
        }
    }

    fn low_integrity_policy(path: &std::path::Path) -> u32 {
        use windows::Win32::Security::{
            ACE_HEADER, GetAce, IsWellKnownSid, SYSTEM_MANDATORY_LABEL_ACE,
            WinLowLabelSid,
        };

        // These winnt.h constants live in the optional SystemServices feature.
        const SYSTEM_MANDATORY_LABEL_ACE_TYPE: u8 = 0x11;
        const SYSTEM_MANDATORY_LABEL_NO_READ_UP: u32 = 0x2;

        let security =
            WindowsFileSecurity::open(path).expect("read descriptor");
        assert!(!security.labels.is_null(), "missing mandatory label ACL");
        let mut raw_ace = std::ptr::null_mut();
        // SAFETY: The descriptor owns the ACL and any ACE returned by GetAce.
        // We check the ACE type before accessing its policy mask and SID.
        unsafe {
            GetAce(security.labels, 0, &mut raw_ace)
                .expect("read mandatory label");
            let ace = std::ptr::NonNull::new(raw_ace)
                .expect("GetAce returned a null ACE");
            assert_eq!(
                ace.cast::<ACE_HEADER>().as_ref().AceType,
                SYSTEM_MANDATORY_LABEL_ACE_TYPE
            );
            let ace = ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
            let policy = ace.as_ref().Mask;
            let sid = PSID((&raw mut (*ace.as_ptr()).SidStart).cast());
            assert!(
                IsWellKnownSid(sid, WinLowLabelSid).as_bool(),
                "not the low-integrity SID"
            );
            assert_ne!(policy & SYSTEM_MANDATORY_LABEL_NO_READ_UP, 0);
            policy
        }
    }

    fn set_protected_windows_dacl(
        path: &std::path::Path,
        rules: windows::core::PCWSTR,
    ) {
        use windows::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;

        set_windows_acl(
            path,
            rules,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        );
    }

    fn set_windows_acl(
        path: &std::path::Path,
        rules: windows::core::PCWSTR,
        information: windows::Win32::Security::OBJECT_SECURITY_INFORMATION,
    ) {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1, SetNamedSecurityInfoW,
            },
            GetSecurityDescriptorDacl,
        };
        use windows::core::PCWSTR;

        let wide_path: Vec<u16> =
            path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut security = WindowsFileSecurity::default();
        // SAFETY: The string is terminated, and `security` owns the output
        // descriptor and its ACL through SetNamedSecurityInfoW.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rules,
                SDDL_REVISION_1,
                &mut security.descriptor,
                None,
            )
            .expect("create test descriptor");
            let mut present = BOOL::default();
            let mut defaulted = BOOL::default();
            let mut acl = std::ptr::null_mut();
            let (dacl, sacl) = if information == LABEL_SECURITY_INFORMATION {
                GetSecurityDescriptorSacl(
                    security.descriptor,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                )
                .expect("get test SACL");
                (None, Some(acl.cast_const()))
            } else {
                GetSecurityDescriptorDacl(
                    security.descriptor,
                    &mut present,
                    &mut acl,
                    &mut defaulted,
                )
                .expect("get test DACL");
                (Some(acl.cast_const()), None)
            };
            assert!(present.as_bool() && !acl.is_null());
            SetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                information,
                PSID::default(),
                PSID::default(),
                dacl,
                sacl,
            )
            .ok()
            .expect("set test ACL");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_preserves_restrictive_windows_acl() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
        )
        .expect("write config");
        set_protected_windows_dacl(&path, w!("D:P(A;;FA;;;OW)"));
        let expected = windows_dacl(&path);
        assert!(expected.0);
        let source_security =
            WindowsFileSecurity::open(&path).expect("read source security");
        let temporary = ConfigFileSecurity(source_security)
            .create_staging_file(directory.path())
            .expect("secure temp");
        assert_eq!(windows_dacl(temporary.path()), expected);
        assert!(std::fs::read(temporary.path()).is_err());

        let repository = ConfigDir::new(directory.path().to_path_buf());
        repository
            .update("demo", renewed_config("replacement-access"))
            .await
            .expect("save credentials");
        assert_eq!(windows_dacl(&path), expected);
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(path).expect("read saved config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "replacement-access");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_does_not_weaken_windows_integrity_label() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        let original = r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#;
        std::fs::write(&path, original).expect("write config");
        set_windows_acl(
            &path,
            w!("S:(ML;;NR;;;LW)"),
            LABEL_SECURITY_INFORMATION,
        );
        let policy = low_integrity_policy(&path);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        let result = repository
            .update("demo", renewed_config("replacement-access"))
            .await;
        let saved = std::fs::read_to_string(&path).expect("read saved config");
        match result {
            Ok(()) => {
                let saved: serde_json::Value =
                    serde_json::from_str(&saved).expect("json");
                assert_eq!(
                    saved["storage"]["access_token"],
                    "replacement-access"
                );
            }
            Err(ConfigUpdateError::Failed) => assert_eq!(saved, original),
            Err(error) => panic!("unexpected update error: {error}"),
        }
        assert_eq!(low_integrity_policy(&path), policy);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_preserves_windows_acl_inheritance() {
        use windows::core::w;

        let directory = TempDir::new().expect("temporary directory");
        set_protected_windows_dacl(directory.path(), w!("D:P(A;OICI;FA;;;OW)"));
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
        )
        .expect("write inheriting config");
        let sibling = directory.path().join("sibling.txt");
        std::fs::write(&sibling, "").expect("write inheriting sibling");
        let expected = windows_dacl(&path);
        assert!(!expected.0);
        assert_eq!(windows_dacl(&sibling), expected);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        repository
            .update("demo", renewed_config("replacement-access"))
            .await
            .expect("save credentials");
        assert_eq!(windows_dacl(&path), expected);
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).expect("read saved config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["access_token"], "replacement-access");

        set_protected_windows_dacl(
            directory.path(),
            w!("D:P(A;OICI;FA;;;OW)(A;OI;0x80;;;SY)"),
        );
        let inherited = windows_dacl(&sibling);
        assert_ne!(inherited, expected);
        assert_eq!(windows_dacl(&path), inherited);
    }

    #[test]
    fn publishes_replacement_with_exclusive_staging_handle() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("config.toml");
        std::fs::write(&target, b"old").expect("write config");
        let mut temporary = tempfile::Builder::new()
            .make_in(directory.path(), |path| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .open(path)
            })
            .expect("stage replacement with exclusive handle");
        temporary.write_all(b"new").expect("write replacement");

        rename_staged_file(temporary, &target).expect("publish replacement");

        assert_eq!(std::fs::read(&target).expect("read replacement"), b"new");
    }
}

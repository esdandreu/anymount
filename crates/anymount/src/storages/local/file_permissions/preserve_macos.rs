use std::fs::{File, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::macos::fs::MetadataExt;
use std::ptr;

use super::permission_mismatch;

// Darwin's standard C library exposes these, but Rust's libc does not.
unsafe extern "C" {
    fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
    fn acl_free(object: *mut libc::c_void) -> libc::c_int;
}

pub fn prepare_staging(file: &File) -> io::Result<()> {
    // Darwin ACL grants can bypass a 0600 mode.
    require_no_acl(file)
}

pub fn preserve(
    source: &File,
    destination: &File,
    permissions: Permissions,
) -> io::Result<()> {
    require_no_acl(source)?;
    require_no_acl(destination)?;
    if source.metadata()?.st_flags() != destination.metadata()?.st_flags()
        || has_quarantine(source)?
        || has_quarantine(destination)?
    {
        return Err(permission_mismatch());
    }
    destination.set_permissions(permissions)
}

fn require_no_acl(file: &File) -> io::Result<()> {
    // SAFETY: The file descriptor is borrowed for the duration of the call.
    let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
    if !acl.is_null() {
        // SAFETY: acl_get_fd returned an owned ACL that has not been freed.
        unsafe { acl_free(acl) };
        // shortcut: reject extended ACLs until they can be copied and verified.
        return Err(permission_mismatch());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOENT) {
        Ok(())
    } else {
        Err(error)
    }
}

fn has_quarantine(file: &File) -> io::Result<bool> {
    // SAFETY: A live descriptor and a NUL-terminated name query only the size.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    if size >= 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOATTR) {
        Ok(false)
    } else {
        Err(error)
    }
}

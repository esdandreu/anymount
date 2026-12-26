use std::ffi::CStr;
use std::fs::{File, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::ptr;

use super::permission_mismatch;

const POSIX_ACL: &CStr = c"system.posix_acl_access";

pub fn prepare_staging(file: &File) -> io::Result<()> {
    // Mode 0600 masks inherited POSIX grants, but not other ACL schemes.
    if names(&attribute_names(file)?).any(|name| {
        name.starts_with(b"system.") && name != POSIX_ACL.to_bytes_with_nul()
    }) {
        return Err(permission_mismatch());
    }
    Ok(())
}

pub fn preserve(
    source: &File,
    destination: &File,
    permissions: Permissions,
) -> io::Result<()> {
    let source_names = attribute_names(source)?;
    let destination_names = attribute_names(destination)?;
    // shortcut: reject non-POSIX access metadata changes until they can be copied safely.
    for name in names(&source_names).filter(|name| other_access_attribute(name))
    {
        let name = CStr::from_bytes_with_nul(name).map_err(io::Error::other)?;
        if attribute(source, name)? != attribute(destination, name)? {
            return Err(permission_mismatch());
        }
    }
    for name in
        names(&destination_names).filter(|name| other_access_attribute(name))
    {
        if !names(&source_names).any(|source_name| source_name == name) {
            return Err(permission_mismatch());
        }
    }

    let acl = attribute(source, POSIX_ACL)?;
    if acl != attribute(destination, POSIX_ACL)? {
        // SAFETY: The file descriptor, attribute name and value remain valid.
        let status = unsafe {
            if let Some(value) = &acl {
                libc::fsetxattr(
                    destination.as_raw_fd(),
                    POSIX_ACL.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            } else {
                libc::fremovexattr(destination.as_raw_fd(), POSIX_ACL.as_ptr())
            }
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    destination.set_permissions(permissions)?;
    if acl != attribute(destination, POSIX_ACL)? {
        return Err(permission_mismatch());
    }
    Ok(())
}

fn names(buffer: &[u8]) -> impl Iterator<Item = &[u8]> {
    buffer.split_inclusive(|&byte| byte == 0)
}

fn other_access_attribute(name: &[u8]) -> bool {
    (name.starts_with(b"security.")
        || name.starts_with(b"system.")
        || name.starts_with(b"trusted."))
        && name != POSIX_ACL.to_bytes_with_nul()
}

fn attribute_names(file: &File) -> io::Result<Vec<u8>> {
    attribute_buffer(|buffer, size| {
        // SAFETY: The descriptor is borrowed and the buffer has `size` bytes.
        unsafe { libc::flistxattr(file.as_raw_fd(), buffer.cast(), size) }
    })
    .map(Option::unwrap_or_default)
}

fn attribute(file: &File, name: &CStr) -> io::Result<Option<Vec<u8>>> {
    attribute_buffer(|buffer, size| {
        // SAFETY: The descriptor and C string are borrowed and the buffer is valid.
        unsafe {
            libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), buffer, size)
        }
    })
}

fn attribute_buffer(
    mut read: impl FnMut(*mut libc::c_void, usize) -> libc::ssize_t,
) -> io::Result<Option<Vec<u8>>> {
    let size = read(ptr::null_mut(), 0);
    if size < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA | libc::ENOTSUP) => Ok(None),
            _ => Err(error),
        };
    }
    let mut buffer = vec![0; size as usize];
    if size != 0 {
        let size = read(buffer.as_mut_ptr().cast(), buffer.len());
        if size < 0 {
            return Err(io::Error::last_os_error());
        }
        buffer.truncate(size as usize);
    }
    Ok(Some(buffer))
}

use std::ffi::OsStr;
use std::fs::File;
use std::io;

use cap_std::fs::{Dir, OpenOptions};

#[cfg(any(unix, windows))]
use cap_std::fs::OpenOptionsExt;

#[cfg(target_os = "linux")]
mod preserve_linux;
#[cfg(target_os = "macos")]
mod preserve_macos;
#[cfg(windows)]
mod preserve_windows;

/// Creates write options for a new staging file.
pub fn staging_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    #[cfg(windows)]
    options
        .access_mode(preserve_windows::STAGE_ACCESS)
        .share_mode(0);
    options
}

/// Opens an existing target for a read and write access check.
pub fn target_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    options
}

/// Checks that staging can proceed before it receives data.
///
/// # Errors
/// Returns an error if staging cannot safely use the inherited permissions.
pub fn prepare_staging(_file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return preserve_linux::prepare_staging(_file);
    #[cfg(target_os = "macos")]
    return preserve_macos::prepare_staging(_file);
    #[cfg(windows)]
    return Ok(());
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Preserves the target's access restrictions on the staged replacement.
///
/// # Errors
/// Returns an error if permissions cannot be read, set, or matched exactly.
pub fn preserve(source: &File, destination: &File) -> io::Result<()> {
    #[cfg(windows)]
    return preserve_windows::preserve(source, destination);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return preserve_unix(source, destination);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (source, destination);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn preserve_unix(source: &File, destination: &File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    const MODE_BITS: u32 = 0o7777;
    const SET_ID_BITS: u32 = 0o6000;
    let expected = source.metadata()?;
    let staged = destination.metadata()?;
    if (expected.uid(), expected.gid()) != (staged.uid(), staged.gid()) {
        return Err(permission_mismatch());
    }

    let mode = expected.mode() & MODE_BITS;
    if mode & SET_ID_BITS != 0 {
        return Err(permission_mismatch());
    }
    let permissions = std::fs::Permissions::from_mode(mode);
    #[cfg(target_os = "linux")]
    preserve_linux::preserve(source, destination, permissions)?;
    #[cfg(target_os = "macos")]
    preserve_macos::preserve(source, destination, permissions)?;

    let staged = destination.metadata()?;
    if mode != staged.mode() & MODE_BITS {
        return Err(permission_mismatch());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn permission_mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "replacement file permissions differ from the original",
    )
}

/// Atomically publishes staging under the destination directory handle.
///
/// # Errors
/// Returns an error if the staged file cannot replace the destination.
pub fn publish(
    file: File,
    staged: &Dir,
    staged_name: &str,
    parent: &Dir,
    dest_name: &OsStr,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        let _ = (staged, staged_name);
        preserve_windows::publish(&file, parent, dest_name)
    }
    #[cfg(not(windows))]
    {
        drop(file);
        staged.rename(staged_name, parent, dest_name)
    }
}

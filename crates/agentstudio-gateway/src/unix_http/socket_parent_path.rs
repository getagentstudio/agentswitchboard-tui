use rustix::{
    fs::{AtFlags, CWD, FileType, Mode, OFlags, fstat, mkdirat, openat, statat},
    io::Errno,
    process::geteuid,
};
use std::{
    ffi::OsString,
    io,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Component, Path, PathBuf},
};

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn directory_for_walk(parent: &Path) -> PathBuf {
    #[cfg(target_vendor = "apple")]
    for alias in ["/tmp", "/var"] {
        if let Ok(rest) = parent.strip_prefix(alias) {
            return Path::new("/private")
                .join(alias.trim_start_matches('/'))
                .join(rest);
        }
    }
    parent.to_owned()
}

/// Keep the short bind path and the verified directory open for socket operations.
pub(super) fn validate_private_socket_parent(
    socket_path: &Path,
) -> io::Result<(PathBuf, OwnedFd, OsString)> {
    // Path::components normalizes interior dots and trailing separators.
    let bytes = socket_path.as_os_str().as_bytes();
    if !socket_path.is_absolute()
        || bytes.ends_with(b"/")
        || bytes
            .split(|byte| *byte == b'/')
            .any(|part| part == b"." || part == b"..")
    {
        return Err(denied());
    }
    let name = socket_path.file_name().ok_or_else(denied)?;
    let parent = directory_for_walk(socket_path.parent().ok_or_else(denied)?);
    let mut parts = parent.components().peekable();
    if parts.next() != Some(Component::RootDir) || parts.peek().is_none() {
        return Err(denied());
    }

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = openat(CWD, "/", flags, Mode::empty())?;
    let uid = geteuid().as_raw();
    loop {
        let stat = fstat(&dir)?;
        let Some(part) = parts.next() else {
            if stat.st_uid != uid || stat.st_mode & 0o777 != 0o700 {
                return Err(denied());
            }
            return Ok((socket_path.to_owned(), dir, name.to_owned()));
        };
        if (stat.st_uid != 0 && stat.st_uid != uid)
            || (stat.st_mode & 0o022 != 0 && stat.st_mode & 0o1000 == 0)
        {
            return Err(denied());
        }
        let Component::Normal(child) = part else {
            return Err(denied());
        };
        dir = openat(&dir, child, flags, Mode::empty()).map_err(|error| {
            // A refused symlink may surface as ELOOP or ENOTDIR.
            if statat(&dir, child, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|entry| FileType::from_raw_mode(entry.st_mode) == FileType::Symlink)
            {
                denied()
            } else {
                io::Error::from(error)
            }
        })?;
    }
}

/// Makes each missing directory of `names` under `base`, private to this user. One that
/// exists is left exactly as it is, and a symlink is never followed;
/// `validate_private_socket_parent` still decides whether the socket may live there.
pub(crate) fn create_private_directories(base: &Path, names: &[&str]) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = openat(CWD, base, flags, Mode::empty())?;
    for name in names {
        match mkdirat(&parent, *name, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        parent = openat(&parent, *name, flags, Mode::empty())?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "socket_parent_path_test.rs"]
mod tests;

//! Hold a directory open across lookup without following a symlink in any component.
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

pub(crate) fn anchored_parent(path: &Path) -> Result<(OwnedFd, &OsStr), Errno> {
    let name = path.file_name().ok_or(Errno::INVAL)?;
    let parent = path.parent().ok_or(Errno::INVAL)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    if !parent.is_absolute() {
        return Err(Errno::INVAL);
    }
    let mut directory = openat(CWD, "/", flags, Mode::empty())?;
    for part in parent.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(component) => {
                directory = openat(&directory, component, flags, Mode::empty())?
            }
            _ => return Err(Errno::INVAL),
        }
    }
    Ok((directory, name))
}

//! Hold a directory open across lookup without following a symlink in any component.
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

fn directory_for_walk(parent: &Path) -> std::path::PathBuf {
    #[cfg(target_vendor = "apple")]
    for (alias, directory) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
        if let Ok(rest) = parent.strip_prefix(alias) {
            return Path::new(directory).join(rest);
        }
    }
    parent.to_owned()
}

pub(crate) fn anchored_parent(path: &Path) -> Result<(OwnedFd, &OsStr), Errno> {
    let name = path.file_name().ok_or(Errno::INVAL)?;
    let parent = path.parent().ok_or(Errno::INVAL)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    if !parent.is_absolute() {
        return Err(Errno::INVAL);
    }
    let mut directory = openat(CWD, "/", flags, Mode::empty())?;
    for part in directory_for_walk(parent).components() {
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

#[cfg(test)]
#[path = "anchored_parent_test.rs"]
mod tests;

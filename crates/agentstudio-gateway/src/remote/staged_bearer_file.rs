//! Single-use synthetic credential source. Hold the parent across the whole read.
use super::person_link_settings::{
    CredentialAcquisitionError, CredentialFuture, MAX_PERSON_BEARER_BYTES, PersonBearerToken,
    PersonLinkUrl, PersonUpgradeCredential, PersonUpgradeCredentialProvider, UpgradeAttemptOutcome,
};
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};
use zeroize::Zeroizing;

fn anchored_parent(path: &Path) -> Result<(OwnedFd, &OsStr), Errno> {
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

/// Synthetic fixtures only. No file bearer is accepted in production.
pub struct RuntimeFileSingleUseBearerProvider(pub std::path::PathBuf);

impl RuntimeFileSingleUseBearerProvider {
    fn private_to_user(owner: u32, mode: rustix::fs::RawMode) -> bool {
        owner == rustix::process::geteuid().as_raw() && mode & 0o077 == 0
    }
    fn read_bearer(file: &std::fs::File) -> Result<PersonBearerToken, CredentialAcquisitionError> {
        use std::io::Read as _;
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_PERSON_BEARER_BYTES + 3));
        file.take((MAX_PERSON_BEARER_BYTES + 3) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        PersonBearerToken::from_bytes(bytes)
            .map_err(|_| CredentialAcquisitionError::WaitingForFreshCredential)
    }
    fn read_once(
        target: &PersonLinkUrl,
        path: &std::path::Path,
    ) -> Result<PersonUpgradeCredential, CredentialAcquisitionError> {
        use CredentialAcquisitionError::{ProviderUnavailable, WaitingForFreshCredential};
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};

        let (directory, name) = anchored_parent(path).map_err(|_| ProviderUnavailable)?;
        let parent = fstat(&directory).map_err(|_| ProviderUnavailable)?;

        if !FileType::from_raw_mode(parent.st_mode).is_dir()
            || !Self::private_to_user(parent.st_uid, parent.st_mode)
        {
            return Err(ProviderUnavailable);
        }
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = openat(&directory, name, flags, Mode::empty()).map_err(|error| {
            if error == rustix::io::Errno::NOENT {
                WaitingForFreshCredential
            } else {
                ProviderUnavailable
            }
        })?;
        let meta = fstat(&fd).map_err(|_| ProviderUnavailable)?;
        if !FileType::from_raw_mode(meta.st_mode).is_file()
            || meta.st_nlink != 1
            || !Self::private_to_user(meta.st_uid, meta.st_mode)
        {
            return Err(ProviderUnavailable);
        }
        let file = std::fs::File::from(fd);
        let credential = Self::read_bearer(&file)
            .map(|bearer| PersonUpgradeCredential::new(target.clone(), bearer));
        file.set_len(0)
            .and_then(|()| file.sync_data())
            .map_err(|_| ProviderUnavailable)?;
        credential
    }
}

impl PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>
    for RuntimeFileSingleUseBearerProvider
{
    fn acquire<'a>(
        &'a mut self,
        target: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        let path = self.0.clone();
        let target = target.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || Self::read_once(&target, &path))
                .await
                .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?
        })
    }
}

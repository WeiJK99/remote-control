//! XDG identity paths and atomic, owner-only device key storage.
use anyhow::{Context, Result, bail};
use iroh::SecretKey;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub fn key_path(config_home: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf> {
    if let Some(base) = config_home.map(Path::new).filter(|p| p.is_absolute()) {
        return Ok(base.join("remote-control/device.key"));
    }
    let base = home
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .context("set an absolute HOME or XDG_CONFIG_HOME, or pass --key")?;
    Ok(base.join(".config/remote-control/device.key"))
}

fn read_key(path: &Path) -> Result<SecretKey> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        bail!(
            "{} must be a regular file owned by this user with mode 0600",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    (&mut file).take(33).read_to_end(&mut bytes)?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{} must contain exactly 32 bytes", path.display()))?;
    Ok(SecretKey::from_bytes(&bytes))
}

pub fn load_or_create(path: &Path) -> Result<SecretKey> {
    match read_key(path) {
        Ok(key) => return Ok(key),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
        Err(e) => return Err(e).with_context(|| format!("read identity {}", path.display())),
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .with_context(|| format!("create {}", parent.display()))?;
    let key = SecretKey::generate();
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("random temporary name: {e}"))?;
    let suffix: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let temporary = parent.join(format!(".rc-key-{}-{suffix}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(&key.to_bytes())?;
        file.sync_all()?;
        // Publish a complete file without overwriting a concurrent creator's key.
        match fs::hard_link(&temporary, path) {
            Ok(()) => File::open(parent)?.sync_all()?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    })();
    drop(file);
    let cleanup = fs::remove_file(&temporary);
    result.with_context(|| format!("create identity {}", path.display()))?;
    cleanup?;
    read_key(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let key = SecretKey::generate().public().to_string();
            let path = std::env::temp_dir()
                .join(format!("rc-linux-identity-{}-{key}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn key(&self) -> PathBuf {
            self.0.join("config/device.key")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn xdg_paths_ignore_relative_and_empty_values() {
        assert_eq!(
            key_path(Some(OsStr::new("/cfg")), None).unwrap(),
            Path::new("/cfg/remote-control/device.key")
        );
        for value in ["relative", ""] {
            assert_eq!(
                key_path(Some(OsStr::new(value)), Some(OsStr::new("/home/u"))).unwrap(),
                Path::new("/home/u/.config/remote-control/device.key")
            );
        }
        assert!(key_path(None, None).is_err());
        assert!(key_path(None, Some(OsStr::new("relative"))).is_err());
    }
    #[test]
    fn identity_is_stable_and_private() {
        let scratch = Scratch::new();
        let path = scratch.key();
        let first = load_or_create(&path).unwrap().public();
        assert_eq!(first, load_or_create(&path).unwrap().public());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::metadata(path).unwrap().len(), 32);
    }
    #[test]
    fn simultaneous_creators_share_one_identity() {
        let scratch = Scratch::new();
        let gate = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (path, gate) = (scratch.key(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    load_or_create(&path).unwrap().public()
                })
            })
            .collect();
        let ids: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(ids.iter().all(|id| *id == ids[0]));
        assert_eq!(
            fs::read_dir(scratch.key().parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }
    #[test]
    fn corrupt_or_public_keys_are_not_replaced() {
        let scratch = Scratch::new();
        let path = scratch.key();
        load_or_create(&path).unwrap();
        let original = fs::read(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_or_create(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, b"broken").unwrap();
        assert!(load_or_create(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"broken");
    }
    #[test]
    fn symlinks_are_rejected_without_touching_target() {
        let scratch = Scratch::new();
        let target = scratch.0.join("target");
        fs::write(&target, [42u8; 32]).unwrap();
        let link = scratch.0.join("link");
        symlink(&target, &link).unwrap();
        assert!(load_or_create(&link).is_err());
        assert_eq!(fs::read(&target).unwrap(), [42u8; 32]);
    }
}

/// Process lifetime lock for the one endpoint owning a device identity.
pub struct OnlineLock(File);
impl OnlineLock {
    pub fn acquire(key: &Path) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let mut name = key.as_os_str().to_os_string();
        name.push(".online");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(Path::new(&name))?;
        let meta = file.metadata()?;
        // SAFETY: gets the calling process's effective UID without pointers.
        let uid = unsafe { libc::geteuid() };
        anyhow::ensure!(
            meta.is_file() && meta.uid() == uid && meta.mode() & 0o077 == 0,
            "identity lock must be a private file owned by this user"
        );
        // SAFETY: the descriptor is valid and stays owned by OnlineLock.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return Err(std::io::Error::last_os_error())
                .context("another host is online with this device identity");
        }
        Ok(Self(file))
    }
}
impl Drop for OnlineLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor remains valid until after this destructor.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

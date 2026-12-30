//! Opt-in Unix host transport for integration tests and a separately authorized local coordinator.
use super::*;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use t3fleet_core::Coordinator;
use tokio::{
    net::{UnixListener, UnixStream},
    time::timeout,
};
fn path(dir: &Path) -> io::Result<PathBuf> {
    let meta = fs::symlink_metadata(dir)?;
    let owned = fs::metadata("/proc/self")?.uid();
    if !dir.is_absolute()
        || !meta.is_dir()
        || meta.uid() != owned
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir.join("fleet.sock"))
}
struct Endpoint(UnixListener, PathBuf);
impl Endpoint {
    async fn bind(p: PathBuf) -> io::Result<Self> {
        let listener = match UnixListener::bind(&p) {
            Err(e)
                if e.kind() == io::ErrorKind::AddrInUse
                    && fs::symlink_metadata(&p)?.file_type().is_socket()
                    && UnixStream::connect(&p)
                        .await
                        .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused) =>
            {
                fs::remove_file(&p)?;
                UnixListener::bind(&p)?
            }
            other => other?,
        };
        Ok(Self(listener, p))
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.1);
    }
}
pub struct Listener {
    server: Endpoint,
    _legacy_guard: Endpoint,
    _directory: fs::File,
}
impl Listener {
    pub async fn bind(dir: &Path) -> io::Result<Self> {
        let p = path(dir)?;
        // Serialize stale socket recovery and hold ownership until both endpoints drop.
        let directory = fs::File::open(dir)?;
        directory.try_lock()?;
        Ok(Self {
            _legacy_guard: Endpoint::bind(dir.join("wake.sock")).await?,
            server: Endpoint::bind(p).await?,
            _directory: directory,
        })
    }
    pub async fn serve(self, core: Arc<Coordinator>) -> io::Result<()> {
        loop {
            let (stream, _) = self.server.0.accept().await?;
            if stream.peer_cred()?.uid() != fs::metadata(&self.server.1)?.uid() {
                continue;
            }
            let core = core.clone();
            tokio::spawn(async move {
                let _ = timeout(Duration::from_secs(5), handle(stream, &core)).await;
            });
        }
    }
}
pub async fn call(dir: &Path, call: Call) -> io::Result<Reply> {
    let stream = UnixStream::connect(path(dir)?).await?;
    if stream.peer_cred()?.uid() != fs::metadata(dir)?.uid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    timeout(Duration::from_secs(5), exchange(stream, call)).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_preserves_live_listeners_and_regular_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let legacy = dir.join("wake.sock");
        let old = UnixListener::bind(&legacy).unwrap();
        assert!(Listener::bind(dir).await.is_err());
        UnixStream::connect(&legacy).await.unwrap();
        drop(old);
        let fleet = dir.join("fleet.sock");
        fs::write(&fleet, b"keep").unwrap();
        assert!(Listener::bind(dir).await.is_err());
        assert_eq!(fs::read(&fleet).unwrap(), b"keep");
        fs::remove_file(fleet).unwrap();
        let _first = Listener::bind(dir).await.unwrap();
        assert!(Listener::bind(dir).await.is_err());
    }
}

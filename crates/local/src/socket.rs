//! Opt-in Unix host transport for integration tests and a separately authorized local coordinator.
use super::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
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
    fn bind(p: PathBuf) -> io::Result<Self> {
        Ok(Self(UnixListener::bind(&p)?, p))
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
}
impl Listener {
    pub fn bind(dir: &Path) -> io::Result<Self> {
        let p = path(dir)?;
        Ok(Self {
            _legacy_guard: Endpoint::bind(dir.join("wake.sock"))?,
            server: Endpoint::bind(p)?,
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

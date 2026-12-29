//! Durable state and versioned local transport. No provider dependency.
mod budget;
mod lease;
pub mod scheduler;
pub mod source;
pub mod temporary;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::Mutex};
use t3fleet_core::{Call, Lease, LeaseRequest, LeaseScope, Reason, Reply, State, Store};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub struct Database {
    connection: Mutex<Connection>,
    simulation: Option<scheduler::SimulationPolicy>,
}
impl Database {
    /// Called with the coordinator listener held. Take a consistent snapshot, including
    /// committed WAL entries, without moving or modifying the previous registry.
    pub fn open_registry(dir: &Path, previous: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let path = dir.join("fleet.sqlite");
        let legacy = previous.join("wake.sqlite");
        if !path.try_exists()? && legacy.try_exists()? {
            let source =
                Connection::open_with_flags(&legacy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            if source.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? != 1 {
                return Err("unsupported previous registry version".into());
            }
            let old = Self {
                connection: Mutex::new(source),
                simulation: None,
            };
            old.load().map_err(|_| "cannot read previous registry")?;
            let staged = tempfile::NamedTempFile::new_in(dir)?.into_temp_path();
            let target = staged.to_str().ok_or("invalid registry path")?;
            old.connection
                .into_inner()
                .map_err(|_| "registry locked")?
                .execute("VACUUM INTO ?1", [target])?;
            staged.persist_noclobber(&path)?;
        }
        Ok(Self::open(&path)?)
    }

    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let mut db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match tx.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? {
            0 => tx.execute_batch(
                "CREATE TABLE registry(id INTEGER PRIMARY KEY CHECK(id=1), snapshot TEXT NOT NULL);
                PRAGMA user_version=1;",
            )?,
            1 => (),
            _ => return Err(rusqlite::Error::InvalidQuery),
        }
        lease::init(&tx)?;
        budget::init(&tx)?;
        temporary::init(&tx)?;
        source::init(&tx)?;
        scheduler::init(&tx)?;
        tx.commit()?;
        Ok(Self {
            connection: Mutex::new(db),
            simulation: None,
        })
    }

    fn load_registry(db: &Connection) -> Result<State, Reason> {
        let text: Option<String> = db
            .query_row("SELECT snapshot FROM registry WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(|_| Reason::Storage)?;
        match text {
            None => Ok(State::defaults()),
            Some(text) => serde_json::from_str(&text).map_err(|_| Reason::Storage),
        }
    }
}
impl Store for Database {
    fn load(&self) -> Result<State, Reason> {
        let db = self.connection.lock().map_err(|_| Reason::Storage)?;
        Self::load_registry(&db)
    }
    fn save(&self, s: &State) -> Result<(), Reason> {
        // Bounded registry and journal share a single atomic SQLite commit.
        let data = serde_json::to_string(s).map_err(|_| Reason::Storage)?;
        self.transaction(|db| {
            let old = Self::load_registry(db)?;
            if old.mappings != s.mappings
                || old.machines.iter().map(|e| &e.machine).ne(s.machines.iter().map(|e| &e.machine))
            {
                temporary::check_registry(db, s)?;
                for lease in Self::outstanding(db)? {
                    lease.request.check_reassignment(&old, s)?;
                }
            }
            db.execute("INSERT INTO registry VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET snapshot=excluded.snapshot",[data]).map_err(|_|Reason::Storage)?;
            Ok(())
        })
    }

    fn acquire_lease(&self, request: LeaseRequest, now: u64) -> Result<Lease, Reason> {
        self.acquire_lease(request, now)
    }
    fn inspect_lease(&self, scope: LeaseScope<'_>) -> Result<Lease, Reason> {
        self.inspect_lease(scope)
    }
    fn release_lease(&self, scope: LeaseScope<'_>, now: u64) -> Result<Lease, Reason> {
        self.release_lease(scope, now)
    }
    fn schedule(
        &self,
        request: t3fleet_core::ScheduleRequest,
        now: u64,
    ) -> Result<t3fleet_core::ScheduleReply, Reason> {
        self.schedule(request, now)
    }
    fn outstanding_leases(&self) -> Result<Vec<Lease>, Reason> {
        self.outstanding_leases()
    }
}

const VERSION: u8 = 1;
const MAX_FRAME: usize = 512 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    version: u8,
    body: T,
}
async fn send<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, body: T) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Frame {
        version: VERSION,
        body,
    })?;
    if bytes.len() > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await?;
    w.flush().await
}
async fn receive<R: AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
    r: &mut R,
) -> io::Result<Frame<T>> {
    let n = r.read_u32().await? as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; n];
    r.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}
async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    core: &std::sync::Arc<t3fleet_core::Coordinator>,
) -> io::Result<()> {
    let frame = receive::<_, Call>(&mut stream).await?;
    let reply = if frame.version == VERSION {
        core.call(frame.body)
    } else {
        Reply::Blocked(Reason::WrongVersion)
    };
    send(&mut stream, reply).await
}
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    call: Call,
) -> io::Result<Reply> {
    send(&mut stream, call).await?;
    let reply = receive::<_, Reply>(&mut stream).await?;
    if reply.version != VERSION {
        return Ok(Reply::Blocked(Reason::WrongVersion));
    }
    Ok(reply.body)
}
#[cfg(windows)]
pub mod pipe;
#[cfg(unix)]
pub mod socket;
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejects_oversized_frames_before_allocating() {
        let (mut r, mut w) = tokio::io::duplex(10);
        w.write_u32(u32::MAX).await.unwrap();
        assert!(receive::<_, Call>(&mut r).await.is_err());
    }
    #[test]
    fn imports_previous_registry_once_including_wal_entries() {
        let previous = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let old = Database::open(&previous.path().join("wake.sqlite")).unwrap();
        let mut snapshot = State::defaults();
        snapshot.paused = true;
        old.save(&snapshot).unwrap();
        let open = || Database::open_registry(dir.path(), previous.path()).unwrap();
        let db = open();
        assert!(db.load().unwrap().paused);
        db.save(&State::defaults()).unwrap();
        drop(db);
        assert!(!open().load().unwrap().paused);
        assert!(old.load().unwrap().paused);
    }

    #[test]
    fn invalid_previous_registry_does_not_create_an_empty_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("wake.sqlite"), b"broken").unwrap();
        assert!(Database::open_registry(tmp.path(), tmp.path()).is_err());
        assert!(!tmp.path().join("fleet.sqlite").exists());
    }

    #[test]
    fn rollback_on_bad_state_and_forward_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("test.db");
        let db = Database::open(&p).unwrap();
        db.save(&State::defaults()).unwrap();
        assert_eq!(db.load().unwrap().machines.len(), 2);
        db.connection
            .lock()
            .unwrap()
            .execute_batch("UPDATE registry SET snapshot='bad'; PRAGMA user_version=9;")
            .unwrap();
        assert!(db.load().is_err());
        drop(db);
        assert!(Database::open(&p).is_err());
    }
}

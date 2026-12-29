//! Durable state and versioned local transport. No provider dependency.
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::Mutex};
use t3wake_core::{Call, Reason, Reply, State, Store};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub struct Database(Mutex<Connection>);
impl Database {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        match db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? {
            0 => db.execute_batch(
                "BEGIN IMMEDIATE;
                CREATE TABLE registry(id INTEGER PRIMARY KEY CHECK(id=1), snapshot TEXT NOT NULL);
                PRAGMA user_version=1; COMMIT;",
            )?,
            1 => (),
            _ => return Err(rusqlite::Error::InvalidQuery),
        }
        Ok(Self(Mutex::new(db)))
    }
}
impl Store for Database {
    fn load(&self) -> Result<State, Reason> {
        let db = self.0.lock().map_err(|_| Reason::Storage)?;
        let text: Option<String> = db
            .query_row("SELECT snapshot FROM registry WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(|_| Reason::Storage)?;
        match text {
            None => Ok(State::defaults()),
            Some(text) => serde_json::from_str(&text).map_err(|_| Reason::Storage),
        }
    }
    fn save(&self, s: &State) -> Result<(), Reason> {
        // Bounded registry and journal share a single atomic SQLite commit.
        let data = serde_json::to_string(s).map_err(|_| Reason::Storage)?;
        let db = self.0.lock().map_err(|_| Reason::Storage)?;
        db.execute("INSERT INTO registry VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET snapshot=excluded.snapshot",[data]).map_err(|_|Reason::Storage)?;
        Ok(())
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
    core: &std::sync::Arc<t3wake_core::Coordinator>,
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
    fn rollback_on_bad_state_and_forward_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("test.db");
        let db = Database::open(&p).unwrap();
        db.save(&State::defaults()).unwrap();
        assert_eq!(db.load().unwrap().machines.len(), 2);
        db.0.lock()
            .unwrap()
            .execute_batch("UPDATE registry SET snapshot='bad'; PRAGMA user_version=9;")
            .unwrap();
        assert!(db.load().is_err());
        drop(db);
        assert!(Database::open(&p).is_err());
    }
}

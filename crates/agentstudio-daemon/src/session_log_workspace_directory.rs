//! Discovery only until SEAM-3 supplies authenticated workspace bindings.
//! Only staged fixtures may use this result for remote admission.
//! Cache the connection only. A cached answer would outlive a change of workspace.

use crate::anchored_parent::anchored_parent;
use rusqlite::config::DbConfig;
use rustix::fs::{AtFlags, FileType, statat};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use agentstudio_link_wire::SessionRef;
use rusqlite::{Connection, OpenFlags};
use uuid::{Uuid, Variant};
use workspace_capability_ticket::WorkspaceId;

use crate::session_workspace_directory::SessionWorkspaceDirectory;

/// Discovery-only view. Default daemon admission never uses this directory.
pub struct SessionLogWorkspaceDirectory {
    path: PathBuf,
    connection: Mutex<Option<CachedReadOnlyConnection>>,
}

#[derive(PartialEq, Eq)]
struct FileIdentity {
    dev: rustix::fs::Dev,
    ino: u64,
}

struct CachedReadOnlyConnection {
    identity: FileIdentity,
    conn: Connection,
}

impl SessionLogWorkspaceDirectory {
    /// The daemon can start before the Router creates the log.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            connection: Mutex::new(None),
        }
    }
}

impl fmt::Debug for SessionLogWorkspaceDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLogWorkspaceDirectory")
            .field("path", &self.path)
            .finish()
    }
}

impl SessionWorkspaceDirectory for SessionLogWorkspaceDirectory {
    fn workspace_of(&self, session: &SessionRef) -> Option<WorkspaceId> {
        let mut cache = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A side open/close of the database would release SQLite's POSIX locks.
        let Some((_parent, identity)) = file_identity(&self.path) else {
            *cache = None;
            return None;
        };
        if cache
            .as_ref()
            .is_none_or(|cached| cached.identity != identity)
        {
            *cache = None;
            *cache = CachedReadOnlyConnection::open(&self.path, identity).ok();
        }
        match cache.as_ref()?.lookup_workspace(&session.session_id) {
            Ok(binding) => binding,
            Err(_) => {
                *cache = None;
                None
            }
        }
    }
}

fn file_identity(path: &Path) -> Option<(std::os::fd::OwnedFd, FileIdentity)> {
    let (parent, name) = anchored_parent(path).ok()?;
    let stat = statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    if !FileType::from_raw_mode(stat.st_mode).is_file() {
        return None;
    }
    let identity = FileIdentity {
        dev: stat.st_dev,
        ino: stat.st_ino,
    };
    Some((parent, identity))
}

impl CachedReadOnlyConnection {
    fn open(path: &Path, identity: FileIdentity) -> rusqlite::Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        conn.execute_batch(
            "PRAGMA query_only = ON; PRAGMA busy_timeout = 250;
            PRAGMA cell_size_check = ON; PRAGMA mmap_size = 0; PRAGMA temp_store = MEMORY;",
        )?;
        Ok(Self { identity, conn })
    }

    fn lookup_workspace(&self, session_id: &str) -> rusqlite::Result<Option<WorkspaceId>> {
        // The log's unique key also names the endpoint. A bare agent id may match two rows.
        let mut statement = self.conn.prepare(
            "SELECT CASE WHEN length(CAST(workspace_id AS BLOB)) = 36 THEN workspace_id END FROM session_headers WHERE agent_session_id = ?1 LIMIT 2",
        )?;
        let mut rows = statement.query([session_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let raw: Option<String> = row.get(0)?;
        if rows.next()?.is_some() {
            return Ok(None);
        }
        Ok(raw.as_deref().and_then(canonical_workspace))
    }
}

fn canonical_workspace(raw: &str) -> Option<WorkspaceId> {
    let uuid = Uuid::try_parse(raw).ok()?;
    if uuid.get_version_num() != 7
        || uuid.get_variant() != Variant::RFC4122
        || uuid.hyphenated().to_string() != raw
    {
        return None;
    }
    WorkspaceId::from_bytes(*uuid.as_bytes()).ok()
}

#[cfg(test)]
#[path = "session_log_workspace_directory_test.rs"]
mod tests;

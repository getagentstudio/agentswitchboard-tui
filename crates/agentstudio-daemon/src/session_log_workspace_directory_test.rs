use std::path::Path;

use agentstudio_link_wire::SessionRef;
use rusqlite::{Connection, params};
use uuid::Uuid;
use workspace_capability_ticket::WorkspaceId;

use super::SessionLogWorkspaceDirectory;
use crate::session_workspace_directory::SessionWorkspaceDirectory;

const FIRST: &str = "01938a3e-7c2d-7a11-8b22-334455667755";
const SECOND: &str = "01938a3e-7c2d-7a11-8b22-334455667756";

fn workspace(raw: &str) -> WorkspaceId {
    WorkspaceId::from_bytes(*Uuid::try_parse(raw).unwrap().as_bytes()).unwrap()
}

fn session(id: &str) -> SessionRef {
    SessionRef {
        session_id: id.into(),
        history: 1,
    }
}

// Router migration 20261207000000_session_log_m3.sql.
fn create_log(path: &Path) -> Connection {
    let writer = Connection::open(path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode = WAL;
        CREATE TABLE session_headers (
            session_log_id TEXT PRIMARY KEY NOT NULL,
            session_key TEXT NOT NULL UNIQUE,
            central_session_id TEXT,
            workspace_id TEXT,
            agent_kind TEXT,
            agent_session_id TEXT,
            current_history_id TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
        )
        .unwrap();
    writer
}

fn insert(writer: &Connection, key: &str, id: &str, binding: Option<&str>) {
    writer.execute(
        "INSERT INTO session_headers
         (session_log_id, session_key, agent_session_id, workspace_id, current_history_id, created_at, updated_at)
         VALUES (?1, ?1, ?2, ?3, 'history', 1, 1)",
        params![key, id, binding],
    ).unwrap();
}

#[test]
fn missing_log_is_never_created_and_live_wal_commits_change_admission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("session-log.sqlite");
    let directory = SessionLogWorkspaceDirectory::new(path.clone());
    let target = session("dynamic");
    assert_eq!(directory.workspace_of(&target), None);
    assert!(!path.exists());

    let writer = create_log(&path);
    insert(&writer, "mac/a/first", "first", Some(FIRST));
    assert_eq!(
        directory.workspace_of(&session("first")),
        Some(workspace(FIRST))
    );
    assert_eq!(directory.workspace_of(&target), None);
    insert(&writer, "mac/a/dynamic", "dynamic", None);
    assert_eq!(directory.workspace_of(&target), None);
    writer
        .execute(
            "UPDATE session_headers SET workspace_id = ?1 WHERE agent_session_id = 'dynamic'",
            [SECOND],
        )
        .unwrap();
    assert_eq!(directory.workspace_of(&target), Some(workspace(SECOND)));
    writer
        .execute("UPDATE session_headers SET workspace_id = NULL", [])
        .unwrap();
    assert_eq!(directory.workspace_of(&target), None);

    let guard = directory.connection.lock().unwrap();
    let conn = &guard.as_ref().unwrap().conn;
    use rusqlite::config::DbConfig;
    assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap());
    assert!(
        !conn
            .db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA)
            .unwrap()
    );
    for (query, value) in [("PRAGMA cell_size_check", 1), ("PRAGMA mmap_size", 0)] {
        assert_eq!(
            conn.query_row(query, [], |r| r.get::<_, i64>(0)).unwrap(),
            value
        );
    }
    assert!(conn.is_readonly(rusqlite::MAIN_DB).unwrap());
    assert_eq!(
        conn.query_row("PRAGMA query_only", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        250
    );
}

#[test]
fn malformed_and_ambiguous_bindings_never_select_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("session-log.sqlite");
    let writer = create_log(&path);
    let directory = SessionLogWorkspaceDirectory::new(path);
    let target = session("shared");
    insert(&writer, "mac/a/shared", "shared", Some(FIRST));
    assert_eq!(directory.workspace_of(&target), Some(workspace(FIRST)));
    for raw in [
        "not-a-uuid",
        "00000000-0000-0000-0000-000000000000",
        "01938a3e-7c2d-4a11-8b22-334455667755",
        "01938a3e-7c2d-7a11-cb22-334455667755",
        &FIRST.to_uppercase(),
        &FIRST.replace('-', ""),
    ] {
        writer
            .execute("UPDATE session_headers SET workspace_id = ?1", [raw])
            .unwrap();
        assert_eq!(directory.workspace_of(&target), None, "{raw}");
    }
    writer
        .execute("UPDATE session_headers SET workspace_id = ?1", [FIRST])
        .unwrap();
    insert(&writer, "mac/b/shared", "shared", Some(SECOND));
    assert_eq!(directory.workspace_of(&target), None);
}

#[test]
fn atomic_replacement_reopens_the_new_inode_and_removal_forgets_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("session-log.sqlite");
    let replacement = dir.path().canonicalize().unwrap().join("replacement");
    let directory = SessionLogWorkspaceDirectory::new(path.clone());
    let target = session("same");
    insert(&create_log(&path), "mac/a/same", "same", Some(FIRST));
    assert_eq!(directory.workspace_of(&target), Some(workspace(FIRST)));

    insert(
        &create_log(&replacement),
        "mac/a/same",
        "same",
        Some(SECOND),
    );
    std::fs::rename(&replacement, &path).unwrap();
    assert_eq!(directory.workspace_of(&target), Some(workspace(SECOND)));
    std::fs::rename(&path, replacement).unwrap();
    assert_eq!(directory.workspace_of(&target), None);
    assert!(directory.connection.lock().unwrap().is_none());
}

#[test]
fn missing_table_and_corrupt_file_drop_the_connection_until_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("session-log.sqlite");
    let replacement = dir.path().canonicalize().unwrap().join("replacement");
    let directory = SessionLogWorkspaceDirectory::new(path.clone());
    let target = session("live");
    for bytes in [b"".as_slice(), b"invalid sqlite header and body"] {
        std::fs::write(&replacement, bytes).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(directory.workspace_of(&target), None);
        assert!(directory.connection.lock().unwrap().is_none());

        insert(&create_log(&replacement), "mac/a/live", "live", Some(FIRST));
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(directory.workspace_of(&target), Some(workspace(FIRST)));
    }
}

#[test]
fn a_symlink_to_a_valid_log_or_parent_never_resolves() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("log");
    insert(&create_log(&path), "key", "id", Some(FIRST));
    symlink(&path, root.join("alias")).unwrap();
    symlink(&root, root.join("parent")).unwrap();
    for name in ["alias", "parent/log"] {
        assert_eq!(
            SessionLogWorkspaceDirectory::new(root.join(name)).workspace_of(&session("id")),
            None
        );
    }
}

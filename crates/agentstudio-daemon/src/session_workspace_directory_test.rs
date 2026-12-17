//! The replaceable table: a reload takes effect for the next read, and a session the new
//! table drops is admitted to no remote reader.

use super::*;

fn workspace(tag: u8) -> WorkspaceId {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70;
    bytes[8] = 0x80;
    WorkspaceId::from_bytes(bytes).unwrap()
}

fn session(id: &str) -> SessionRef {
    SessionRef {
        session_id: id.to_owned(),
        history: 1,
    }
}

#[test]
fn a_replaced_table_answers_every_read_after_it_and_drops_what_it_omits() {
    // Arrange
    let directory =
        ReplaceableSessionWorkspaces::new(FixedSessionWorkspaces::new(BTreeMap::from([
            ("s-kept".to_owned(), workspace(1)),
            ("s-dropped".to_owned(), workspace(1)),
        ])));
    let held_by_the_bridge: Arc<dyn SessionWorkspaceDirectory> = Arc::new(directory.clone());

    // Act
    directory.replace(FixedSessionWorkspaces::new(BTreeMap::from([
        ("s-kept".to_owned(), workspace(2)),
        ("s-added".to_owned(), workspace(3)),
    ])));

    // Assert: the clone the bridge holds sees the new table.
    assert_eq!(
        held_by_the_bridge.workspace_of(&session("s-kept")),
        Some(workspace(2))
    );
    assert_eq!(
        held_by_the_bridge.workspace_of(&session("s-added")),
        Some(workspace(3))
    );
    assert_eq!(held_by_the_bridge.workspace_of(&session("s-dropped")), None);
}

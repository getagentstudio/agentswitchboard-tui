//! Central's person session list keeps the link's addresses current: only the far Mac's
//! sessions become targets, each at the attachment generation Central names now; a complete
//! list replaces the table and a filtered one only updates what it names.

use serde_json::json;

use super::*;
use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
use agentstudio_gateway_contract::session_contract::EndpointRef;
fn routes() -> SessionRoutes {
    SessionRoutes {
        scope: GatewayScope::Endpoint(endpoint()),
    }
}

const MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const OTHER_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667742";

fn endpoint() -> EndpointRef {
    EndpointRef {
        service_id: "01900000-0000-7000-8000-000000000050".to_owned(),
        endpoint_id: "far-mac-0051".to_owned(),
    }
}

fn target(session_id: &str) -> SessionRef {
    SessionRef {
        endpoint: endpoint(),
        session_id: session_id.to_owned(),
    }
}

/// One summary as Central's wire spells it.
fn summary(machine: &str, session_id: &str, generation: u64) -> PersonSessionSummary {
    serde_json::from_value(json!({
        "centralSessionId": "01938a3e-7c2d-7a11-8b22-3344556677c1",
        "readAddress": { "machineId": machine, "sessionId": session_id },
        "attachmentGeneration": generation,
        "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
        "agentProgram": "claude",
        "title": null,
        "sessionState": "active",
        "registeredAt": "2026-12-10T00:00:00.000Z",
        "settledAt": null,
    }))
    .unwrap()
}

fn machine() -> workspace_ids::MachineId {
    MACHINE.parse().unwrap()
}

// Leave machine isolation entirely to the address table.
struct PermissiveResolver;

impl SessionEndpointResolver for PermissiveResolver {
    fn endpoint_for(
        &self,
        _: &PersonSessionSummary,
        _: &workspace_ids::MachineId,
    ) -> Option<EndpointRef> {
        Some(endpoint())
    }

    fn endpoint_for_session_id(&self, _: &str) -> Option<EndpointRef> {
        Some(endpoint())
    }
}

#[test]
fn the_table_filters_foreign_sessions_even_when_the_resolver_accepts_them() {
    let table = ReplaceableLinkSessions::default();
    let resolver = PermissiveResolver;

    table.replace_from_summaries(
        &resolver,
        &machine(),
        &[
            summary(MACHINE, "s-local", 3),
            summary(OTHER_MACHINE, "s-foreign", 1),
        ],
        true,
    );

    assert_eq!(table.link_session(&target("s-foreign")), None);
    assert_eq!(
        table.readable_sessions(),
        vec![(
            target("s-local"),
            LinkSessionRef {
                session_id: "s-local".to_owned(),
                history: 3,
            },
        )]
    );

    table.replace_from_summaries(
        &resolver,
        &machine(),
        &[summary(MACHINE, "s-shared", 5)],
        true,
    );
    table.replace_from_summaries(
        &resolver,
        &machine(),
        &[summary(OTHER_MACHINE, "s-shared", 9)],
        false,
    );

    assert_eq!(
        table.link_session(&target("s-shared")),
        Some(LinkSessionRef {
            session_id: "s-shared".to_owned(),
            history: 5,
        })
    );
}

#[test]
fn a_complete_list_becomes_the_table_with_only_the_far_macs_sessions_at_their_generations() {
    // Arrange: the config seeded a session Central no longer lists.
    let table = ReplaceableLinkSessions::new([(
        target("s-stale"),
        LinkSessionRef {
            session_id: "s-stale".to_owned(),
            history: 1,
        },
    )]);

    // Act
    table.replace_from_summaries(
        &routes(),
        &machine(),
        &[
            summary(MACHINE, "s-forty", 3),
            summary(OTHER_MACHINE, "s-elsewhere", 1),
        ],
        true,
    );

    // Assert
    assert_eq!(
        table.link_session(&target("s-forty")),
        Some(LinkSessionRef {
            session_id: "s-forty".to_owned(),
            history: 3,
        })
    );
    assert_eq!(table.link_session(&target("s-elsewhere")), None);
    assert_eq!(table.link_session(&target("s-stale")), None);
    assert_eq!(table.readable_sessions().len(), 1);
}

#[test]
fn a_filtered_list_updates_what_it_names_and_keeps_the_rest() {
    // Arrange
    let table = ReplaceableLinkSessions::default();
    table.replace_from_summaries(
        &routes(),
        &machine(),
        &[
            summary(MACHINE, "s-forty", 1),
            summary(MACHINE, "s-quiet", 1),
        ],
        true,
    );

    // Act: a title-filtered list names forty reattached at generation 2.
    table.replace_from_summaries(
        &routes(),
        &machine(),
        &[summary(MACHINE, "s-forty", 2)],
        false,
    );

    // Assert
    assert_eq!(
        table
            .link_session(&target("s-forty"))
            .map(|link| link.history),
        Some(2)
    );
    assert_eq!(
        table
            .link_session(&target("s-quiet"))
            .map(|link| link.history),
        Some(1)
    );
    assert_eq!(
        table.known_addresses(),
        HashSet::from([
            (machine(), "s-forty".to_owned()),
            (machine(), "s-quiet".to_owned()),
        ])
    );
}

#[test]
fn loading_is_not_denial_and_a_late_walk_cannot_undo_a_fork_or_archive() {
    let table = ReplaceableLinkSessions::default();
    table.start_loading();
    table.begin_walk();
    let parent = target("parent");
    let child = target("child");
    assert!(matches!(
        table.resolve(&parent),
        Err(SessionSourceError::Unavailable)
    ));
    let id = summary(MACHINE, "parent", 1).central_session_id;
    table.upsert_created(parent.clone(), machine(), Some(id.clone()));
    table.record_ending(
        &parent,
        &json!({"kind":"forked","child":{"sessionId":"child","centralSessionId":id}}),
        123,
    );
    table.record_ending(&parent, &json!({"kind":"archived"}), 124);
    table.replace_from_machines(
        &routes(),
        |m| m == &machine(),
        &[],
        true,
        Some(vec![]),
        CentralAnchorUpdate::Replace,
    );
    assert_eq!(table.resolve(&child).unwrap().history, 1);
    assert_eq!(table.central_session_id(&child), Some(id));
    let (rows, state) = table.cached();
    assert_eq!(state, DirectoryLoadState::Complete);
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|r| r.session_id == "parent" && r.session_state.as_deref() == Some("ended"))
    );
    table.begin_walk();
    table.replace_from_machines(
        &routes(),
        |m| m == &machine(),
        &[],
        true,
        Some(vec![]),
        CentralAnchorUpdate::Replace,
    );
    assert_eq!(table.lookup_state(&child), AddressLookup::Denied);
    table.replace_from_machines(
        &routes(),
        |m| m == &machine(),
        &[],
        false,
        Some(vec![]),
        CentralAnchorUpdate::Keep,
    );
    assert_eq!(table.lookup_state(&child), AddressLookup::Denied);
    assert_eq!(
        table.lookup_state(&target("unknown")),
        AddressLookup::Denied
    );
}

#[tokio::test]
async fn first_page_waits_for_a_published_address_and_honours_cancellation() {
    use crate::ports::task_spawner::tests::TestSpawner;
    use crate::remote::link_session_source::LinkSessionSource;
    use crate::session::session_source::{
        SessionSource, SourcePageRequest, SourcePageSelector, SourceReadError,
    };
    use agentstudio_link_core::GatewayCommand;
    use tokio_util::sync::CancellationToken;
    let table = Arc::new(ReplaceableLinkSessions::default());
    table.start_loading();
    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let source = LinkSessionSource::<TestSpawner>::new(
        Arc::new(move |command| {
            let _ = tx.send(command);
        }),
        futures_util::stream::pending(),
        table.clone(),
    );
    let request = |id| SourcePageRequest {
        target: target(id),
        selector: SourcePageSelector::Newest,
        item_limit: 10,
        max_bytes: 4096,
    };
    let cancel = CancellationToken::new();
    let mut cancelled = Box::pin(source.read_page(request("cancelled"), cancel.clone()));
    assert!(futures_util::poll!(&mut cancelled).is_pending());
    cancel.cancel();
    assert!(matches!(cancelled.await, Err(SourceReadError::Cancelled)));

    let mut waiting = Box::pin(source.read_page(request("first"), CancellationToken::new()));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    assert!(commands.try_recv().is_err());
    table.upsert_created(target("other"), machine(), None);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    assert!(commands.try_recv().is_err());
    table.replace_from_summaries(&routes(), &machine(), &[summary(MACHINE, "first", 7)], true);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let GatewayCommand::RequestPage(page) = commands.try_recv().unwrap() else {
        panic!("missing page")
    };
    assert_eq!(
        page.session,
        LinkSessionRef {
            session_id: "first".into(),
            history: 7
        }
    );
    assert!(commands.try_recv().is_err());
    assert!(matches!(
        source
            .read_page(request("absent"), CancellationToken::new())
            .await,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
}

#[test]
fn known_addresses_tracks_only_central_confirmed_unfiltered_anchors() {
    let table = ReplaceableLinkSessions::default();
    let local_machine = machine();
    // Initial complete unfiltered Central walk establishes the anchor set.
    table.replace_from_summaries(
        &routes(),
        &local_machine,
        &[summary(MACHINE, "s-anchor", 1)],
        true,
    );
    assert_eq!(
        table.known_addresses(),
        HashSet::from([(local_machine.clone(), "s-anchor".to_owned())])
    );

    // Local creations, forks, and archives never enter known_addresses.
    table.upsert_created(target("s-upsert"), local_machine.clone(), None);
    table.record_created(
        target("s-record"),
        local_machine.clone(),
        None,
        Some("ws".into()),
        Some(10),
    );
    table.record_ending(
        &target("s-anchor"),
        &json!({"kind":"forked","child":{"sessionId":"s-fork"}}),
        11,
    );
    table.record_ending(&target("s-anchor"), &json!({"kind":"archived"}), 12);
    assert_eq!(
        table.known_addresses(),
        HashSet::from([(local_machine.clone(), "s-anchor".to_owned())])
    );

    // Filtered/partial updates (Keep) never add anchors.
    table.replace_from_summaries(
        &routes(),
        &local_machine,
        &[summary(MACHINE, "s-filtered", 2)],
        false,
    );
    assert_eq!(
        table.known_addresses(),
        HashSet::from([(local_machine.clone(), "s-anchor".to_owned())])
    );

    // A bridged unfiltered catch-up (Extend) adds Central-confirmed rows.
    table.replace_from_machines(
        &routes(),
        |m| m == &local_machine,
        &[
            summary(MACHINE, "s-upsert", 3),
            summary(MACHINE, "s-new", 4),
            summary(MACHINE, "s-anchor", 1),
        ],
        false,
        None,
        CentralAnchorUpdate::Extend,
    );
    assert_eq!(
        table.known_addresses(),
        HashSet::from([
            (local_machine.clone(), "s-anchor".to_owned()),
            (local_machine.clone(), "s-upsert".to_owned()),
            (local_machine.clone(), "s-new".to_owned()),
        ])
    );

    // A complete unfiltered walk (Replace) replaces the anchor set wholesale.
    table.replace_from_summaries(
        &routes(),
        &local_machine,
        &[summary(MACHINE, "s-only", 5)],
        true,
    );
    assert_eq!(
        table.known_addresses(),
        HashSet::from([(local_machine, "s-only".to_owned())])
    );
}

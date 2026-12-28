use super::*;
#[test]
fn snapshot_is_atomic_and_deltas_are_contiguous() {
    let client = RouterWorkspaceBindingClient::default();
    let epoch = agentstudio_router_broker::fresh_id(1000);
    let binding = Binding {
        service_id: "service".into(),
        endpoint_id: "codex-local".into(),
        session_id: "session".into(),
        workspace_id: Some(epoch),
        attachment_generation: 7,
    };
    let session = SessionRef {
        session_id: "session".into(),
        history: 7,
    };
    let apply = |event| client.table.write().unwrap().apply(event);
    let chunk = |chunk_index, last, bindings| Event::SnapshotChunk {
        broker_epoch: epoch,
        revision: 1,
        chunk_index,
        last,
        bindings,
    };
    apply(chunk(0, false, vec![binding.clone()])).unwrap();
    assert_eq!(
        client.follow_binding(&session),
        WorkspaceBinding::Unavailable
    );
    assert!(client.workspace_of(&session).is_none());
    apply(chunk(1, true, vec![])).unwrap();
    assert_eq!(
        client.workspace_of(&session).unwrap().as_bytes(),
        epoch.as_bytes()
    );
    let change = |revision| Event::BindingChanged {
        broker_epoch: epoch,
        revision,
        binding: Binding {
            workspace_id: None,
            ..binding.clone()
        },
    };
    assert!(apply(change(3)).is_err());
    apply(change(2)).unwrap();
    assert_eq!(
        client.follow_binding(&session),
        WorkspaceBinding::Ready(None)
    );
    assert!(client.workspace_of(&session).is_none());
    client.clear();
    assert_eq!(
        client.follow_binding(&session),
        WorkspaceBinding::Unavailable
    );
    assert!(client.workspace_of(&session).is_none());
}

#[test]
fn ambiguous_provider_addresses_and_stale_attachments_are_not_admitted() {
    let client = RouterWorkspaceBindingClient::default();
    let epoch = agentstudio_router_broker::fresh_id(1000);
    let binding = Binding {
        service_id: "service".into(),
        endpoint_id: "codex-local".into(),
        session_id: "same".into(),
        workspace_id: Some(epoch),
        attachment_generation: 1,
    };
    let mut table = client.table.write().unwrap();
    table
        .apply(Event::SnapshotChunk {
            broker_epoch: epoch,
            revision: 1,
            chunk_index: 0,
            last: true,
            bindings: vec![
                binding.clone(),
                Binding {
                    endpoint_id: "another".into(),
                    ..binding
                },
            ],
        })
        .unwrap();
    drop(table);
    for history in [1, 2] {
        assert!(
            client
                .workspace_of(&SessionRef {
                    session_id: "same".into(),
                    history
                })
                .is_none()
        );
    }
}

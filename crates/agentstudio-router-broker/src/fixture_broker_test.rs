use super::*;
#[test]
fn snapshot_chunks_respect_encoded_bytes_count_and_total() {
    let id = fresh_id(1000);
    let row = Binding {
        service_id: id.to_string(),
        endpoint_id: "codex-local".into(),
        session_id: "x".into(),
        attachment_generation: 1,
        workspace_id: Some(id),
    };
    for text in ["x".to_owned(), "x".repeat(4096), "\n".repeat(4096)] {
        let rows = vec![
            Binding {
                session_id: text,
                ..row.clone()
            };
            300
        ];
        let frames = feeds::chunks(id, 3, rows.clone()).unwrap();
        assert!(frames.len() > 1);
        let mut got = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            assert!(serde_json::to_vec(frame).unwrap().len() <= 200_000);
            let Workspace::SnapshotChunk {
                chunk_index,
                last,
                bindings,
                ..
            } = frame
            else {
                panic!()
            };
            assert_eq!(usize::try_from(*chunk_index).unwrap(), index);
            assert_eq!(*last, index + 1 == frames.len());
            assert!(bindings.len() <= 256);
            got.extend_from_slice(bindings);
        }
        assert_eq!(got, rows);
    }
    assert!(matches!(
        feeds::chunks(id, 3, vec![row; 16385]).unwrap().as_slice(),
        [Workspace::Refused {
            reason: FeedRefusal::Unavailable,
            ..
        }]
    ));
}
#[test]
fn accept_tokens_refill_only_on_the_injected_clock() {
    let mut bucket = Bucket {
        last: 0,
        credit: 10000,
        limits: MINT,
    };
    for _ in 0..10 {
        assert!(bucket.admit(0));
    }
    assert!(!bucket.admit(499));
    assert!(bucket.admit(500));
    assert!(!bucket.admit(500));
}

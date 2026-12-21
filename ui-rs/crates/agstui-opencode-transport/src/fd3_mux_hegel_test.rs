use super::{Fd3MuxClient, RelayError, lock};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{TestCase, generators as gen_case};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

fn wire(id: u32, tag: u8, body: &[u8]) -> Vec<u8> {
    let mut bytes = id.to_le_bytes().to_vec();
    bytes.push(tag);
    bytes.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes.extend(body);
    bytes
}
async fn control(peer: &mut DuplexStream, id: u32, tag: u8) {
    let mut bytes = [0; 9];
    peer.read_exact(&mut bytes).await.unwrap();
    assert_eq!(bytes.as_slice(), wire(id, tag, &[]));
}

async fn history(case: TestCase, reach: &mut ReachTracker) {
    let count = case.draw(gen_case::integers::<usize>().min_value(1).max_value(8));
    let split = case.draw(gen_case::integers::<usize>().min_value(1).max_value(64));
    let limit = case.draw(gen_case::integers::<usize>().min_value(1).max_value(256));
    let (io, mut peer) = duplex(split);
    let (client, driver) = Fd3MuxClient::with_buffer_limit(io, limit);
    let job = tokio::spawn(driver);
    let mut receivers = Vec::new();
    let mut expected = vec![Vec::new(); count];
    let mut endings = vec![None; count];
    for id in 1..=count {
        receivers.push(client.request(&[]).await.unwrap());
        control(&mut peer, u32::try_from(id).unwrap(), 1).await;
    }
    if count == 8 {
        assert_eq!(
            client.request(&[]).await.err(),
            Some(RelayError::StreamLimit)
        );
        reach.mark("ninth refused");
    }
    for _ in 0..case.draw(gen_case::integers::<u8>().min_value(1).max_value(28)) {
        let slot = case.draw(gen_case::integers::<usize>().max_value(count - 1));
        let id = u32::try_from(slot + 1).unwrap();
        let payload = case.draw(gen_case::integers::<u64>()).to_le_bytes();
        let action = case.draw(gen_case::integers::<u8>().max_value(7));
        let (tag, bytes) = match action {
            0 => (3, Vec::new()),
            1 => (4, Vec::new()),
            2 => (2, vec![payload[0]; limit + 1]),
            3 => (2, vec![payload[0]; limit]),
            4 => (2, vec![]),
            _ => (2, payload.to_vec()),
        };
        let frame = wire(id, tag, &bytes);
        let cut = case.draw(gen_case::integers::<usize>().max_value(frame.len()));
        peer.write_all(&frame[..cut]).await.unwrap();
        peer.write_all(&frame[cut..]).await.unwrap();
        if endings[slot].is_some() {
            continue;
        }
        match tag {
            2 => {
                expected[slot].extend(bytes);
                if expected[slot].len() > limit {
                    control(&mut peer, id, 4).await;
                    endings[slot] = Some(Err(RelayError::BufferLimit));
                }
            }
            3 => endings[slot] = Some(Ok(())),
            _ => endings[slot] = Some(Err(RelayError::Reset)),
        }
    }
    for (slot, end) in endings.iter_mut().enumerate() {
        if end.is_none() {
            peer.write_all(&wire(u32::try_from(slot + 1).unwrap(), 3, &[]))
                .await
                .unwrap();
            *end = Some(Ok(()));
        }
    }
    for (slot, receiver) in receivers.iter_mut().enumerate() {
        let mut actual = Vec::new();
        let result = loop {
            match receiver.recv().await {
                Ok(Some(bytes)) => actual.extend(bytes),
                Ok(None) => break Ok(()),
                Err(err) => break Err(err),
            }
        };
        assert_eq!(Some(result), endings[slot]);
        match result {
            Ok(()) => {
                assert_eq!(actual, expected[slot]);
                reach.mark("EOF exact bytes");
            }
            Err(RelayError::BufferLimit) => reach.mark("overflow reset"),
            Err(RelayError::Reset) => reach.mark("peer reset"),
            Err(other) => panic!("{other}"),
        }
    }
    assert!(lock(&client.shared).streams.is_empty());
    reach.mark("clean");
    if split == 1 {
        reach.mark("single byte")
    }
    if count > 1 {
        reach.mark("multiple")
    }
    let next = u32::try_from(count + 1).unwrap();
    let fresh = client.request(&[]).await.unwrap();
    control(&mut peer, next, 1).await;
    drop(fresh);
    control(&mut peer, next, 4).await;
    peer.write_all(&wire(next, 2, b"late")).await.unwrap();
    let mut another = client.request(&[]).await.unwrap();
    control(&mut peer, next + 1, 1).await;
    peer.write_all(&wire(next + 1, 2, b"z")).await.unwrap();
    assert_eq!(another.recv().await.unwrap().unwrap(), &b"z"[..]);
    reach.mark("late after drop");
    drop(another);
    control(&mut peer, next + 1, 4).await;
    drop(receivers);
    drop(client);
    job.await.unwrap().unwrap();
}

#[test]
fn generated_histories_match_independent_byte_queues() {
    let mut reach = ReachTracker::new(&[
        "clean",
        "multiple",
        "single byte",
        "EOF exact bytes",
        "peer reset",
        "ninth refused",
        "overflow reset",
        "late after drop",
    ]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    hegel::Hegel::new(|case| runtime.block_on(history(case, &mut reach)))
        .settings(campaign_settings("fd3 streams", 1000))
        .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn malformed_frames_fail_all_channels() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut reach = ReachTracker::new(&["future", "zero", "opcode", "control size", "oversize"]);
    hegel::Hegel::new(|case| {
        let tag = case.draw(gen_case::integers::<u8>());
        let size = case.draw(gen_case::integers::<u32>().min_value(1));
        let (id, op, len, label) = match case.draw(gen_case::integers::<u8>().max_value(4)) {
            0 => (
                case.draw(gen_case::integers::<u32>().min_value(3)),
                2,
                0,
                "future",
            ),
            1 => (0, 2, 0, "zero"),
            2 => (1, if (2..=4).contains(&tag) { 1 } else { tag }, 0, "opcode"),
            3 => (2, 3 + tag % 2, size, "control size"),
            _ => (
                1,
                2,
                case.draw(gen_case::integers::<u32>().min_value(16385)),
                "oversize",
            ),
        };
        runtime.block_on(async {
            let (io, mut peer) = duplex(32);
            let (client, driver) = Fd3MuxClient::new(io);
            let mut first = client.request(&[]).await.unwrap();
            let mut second = client.request(&[]).await.unwrap();
            let job = tokio::spawn(driver);
            // Drain both OPENs so dropping the peer cannot race a pending write.
            control(&mut peer, 1, 1).await;
            control(&mut peer, 2, 1).await;
            peer.write_u32_le(id).await.unwrap();
            peer.write_u8(op).await.unwrap();
            peer.write_u32_le(len).await.unwrap();
            let _ = peer.shutdown().await;
            drop(peer);
            assert_eq!(job.await.unwrap(), Err(RelayError::Malformed));
            assert_eq!(first.recv().await, Err(RelayError::Malformed));
            assert_eq!(second.recv().await, Err(RelayError::Malformed));
            assert_eq!(client.request(&[]).await.err(), Some(RelayError::Malformed));
            reach.mark(label);
        });
    })
    .settings(campaign_settings("fd3 invalid", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[tokio::test]
async fn outbound_chunks_and_truncated_inbound() {
    for size in [0, 1, 16383, 16384, 16385, 131073] {
        let (io, mut peer) = duplex(113);
        let (mux, driver) = Fd3MuxClient::new(io);
        let job = tokio::spawn(driver);
        let input = (0..size)
            .map(|n| u8::try_from(n % 251).unwrap())
            .collect::<Vec<_>>();
        let (stream, ()) = tokio::join!(mux.request(&input), async {
            control(&mut peer, 1, 1).await;
            for chunk in input.chunks(16384) {
                let mut bytes = vec![0; chunk.len() + 9];
                peer.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes, wire(1, 2, chunk));
            }
        });
        let mut stream = stream.unwrap();
        peer.write_all(&[1, 0, 0, 0, 2, 2, 0, 0, 0, 42])
            .await
            .unwrap();
        peer.shutdown().await.unwrap();
        assert_eq!(stream.recv().await, Err(RelayError::Closed));
        assert_eq!(job.await.unwrap(), Err(RelayError::Closed));
    }
}
#[tokio::test]
async fn last_id_is_usable_once_and_driver_drop_wakes_readers() {
    let (io, _peer) = duplex(1);
    let (client, driver) = Fd3MuxClient::new(io);
    lock(&client.shared).high_water = u32::MAX - 1;
    let mut stream = client.request(&[]).await.unwrap();
    assert_eq!(stream.id, u32::MAX);
    assert_eq!(
        client.request(&[]).await.err(),
        Some(RelayError::StreamLimit)
    );
    drop(driver);
    assert_eq!(stream.recv().await, Err(RelayError::Closed));
}

#[tokio::test]
async fn cancellation_during_backpressure_still_sends_reset() {
    let (io, mut peer) = duplex(1);
    let (client, driver) = Fd3MuxClient::new(io);
    let bytes = vec![37; 16384 * 10];
    let mut request = Box::pin(client.request(&bytes));
    assert!(futures_util::poll!(&mut request).is_pending());
    drop(request);
    let job = tokio::spawn(driver);
    control(&mut peer, 1, 1).await;
    control(&mut peer, 1, 4).await;
    let mut next = client.request(&[]).await.unwrap();
    control(&mut peer, 2, 1).await;
    peer.write_all(&wire(2, 3, &[])).await.unwrap();
    assert_eq!(next.recv().await.unwrap(), None);
    drop(next);
    drop(client);
    job.await.unwrap().unwrap();
}

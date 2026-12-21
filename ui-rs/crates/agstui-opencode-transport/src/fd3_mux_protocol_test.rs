use super::{Op, RelayError, header, read_frame};
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn little_endian_header_survives_every_split() {
    let wire = [4, 3, 2, 1, 2, 3, 0, 0, 0, 9, 8, 7];
    assert_eq!(header(0x01020304, Op::Data, 3).unwrap(), wire[..9]);
    for split in 1..wire.len() {
        let (mut tx, mut rx) = tokio::io::duplex(1);
        let ((), frame) = tokio::join!(
            async {
                tx.write_all(&wire[..split]).await.unwrap();
                tx.write_all(&wire[split..]).await.unwrap()
            },
            read_frame(&mut rx, || 0x01020304)
        );
        assert_eq!(frame.unwrap(), (0x01020304, Op::Data, vec![9, 8, 7]));
    }
}
#[tokio::test]
async fn malformed_headers_fail_before_waiting_for_payload() {
    for (id, op, n) in [
        (0u32, 2, 0u32),
        (1, 1, 0),
        (1, 2, 16385),
        (1, 3, 1),
        (1, 4, 1),
        (1, 5, 0),
    ] {
        let wire = [&id.to_le_bytes()[..], &[op], &n.to_le_bytes()].concat();
        assert_eq!(
            read_frame(&mut wire.as_slice(), || 1).await,
            Err(RelayError::Malformed)
        );
    }
}
#[tokio::test]
async fn unissued_id_rejected_from_header_alone() {
    let wire = [2, 0, 0, 0, 2, 3, 0, 0, 0];
    let (io, mut peer) = tokio::io::duplex(32);
    let (client, driver) = crate::Fd3MuxClient::new(io);
    let mut stream = client.request(&[]).await.unwrap();
    peer.write_all(&wire).await.unwrap();
    peer.shutdown().await.unwrap();
    assert_eq!(driver.await, Err(RelayError::Malformed));
    assert_eq!(stream.recv().await, Err(RelayError::Malformed));
}

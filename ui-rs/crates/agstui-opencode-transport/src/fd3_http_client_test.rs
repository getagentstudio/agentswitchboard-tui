use super::{BodyMode, Fd3HttpClient, MAX_HEADER_BYTES, Method, decode_head, request_bytes};
use crate::{Fd3MuxClient, RelayError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn rejects_ambiguous_framing_and_header_injection() {
    for fields in [
        "Transfer-Encoding: chunked\r\nContent-Length: 0",
        "Content-Length: -1",
        "Transfer-Encoding: gzip",
        "Content-Length: 2\r\ncontent-length: 2",
        "Content-Length : 1",
    ] {
        assert!(decode_head(format!("HTTP/1.1 200 OK\r\n{fields}").as_bytes()).is_err());
    }
    let mut head = "HTTP/1.1 200 OK\r\nX-Long: ".to_owned();
    head.push_str(&"x".repeat(MAX_HEADER_BYTES - head.len()));
    assert!(decode_head(head.as_bytes()).is_ok());
    head.push('x');
    assert!(decode_head(head.as_bytes()).is_err());
    assert!(request_bytes(Method::Post, &[("accept", "ok\r\nX: y")], &[]).is_err());
    let wire = request_bytes(Method::Get, &[("authorization", "forbidden")], &[]).unwrap();
    assert_eq!(wire,b"GET /mcp HTTP/1.1\r\nHost: agentstudio-gateway.invalid\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    assert!(matches!(
        decode_head(b"HTTP/1.1 500 Error\r\nContent-Length: 7")
            .unwrap()
            .2,
        BodyMode::Fixed(7)
    ));
}

async fn serve(payload: &[u8]) -> Result<Vec<(String, String)>, RelayError> {
    let (io, mut peer) = tokio::io::duplex(16);
    let (mux, driver) = Fd3MuxClient::new(io);
    let task = tokio::spawn(driver);
    let response = async {
        let mut reply = Fd3HttpClient::new(mux).send(Method::Post, &[], b"").await?;
        let mut events = Vec::new();
        while let Some(event) = reply.next_event().await? {
            events.push(event)
        }
        Ok(events)
    };
    let server = async {
        let mut head = [0; 18];
        peer.read_exact(&mut head).await.unwrap();
        let mut req =
            vec![0; usize::try_from(u32::from_le_bytes(head[14..].try_into().unwrap())).unwrap()];
        peer.read_exact(&mut req).await.unwrap();
        peer.write_all(&[1, 0, 0, 0, 2]).await.unwrap();
        peer.write_u32_le(u32::try_from(payload.len()).unwrap())
            .await
            .unwrap();
        peer.write_all(payload).await.unwrap();
    };
    let (result, ()) = tokio::join!(response, server);
    drop(peer);
    let _ = task.await;
    result
}

#[tokio::test]
async fn decodes_length_and_chunked_trailers_with_multiple_events() {
    let events = "event: item\ndata: a\ndata: b\n\nevent: ended\r\ndata: c\r\n\r\n";
    for reply in [
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{events}",
            events.len()
        ),
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x};x=y\r\n{events}\r\n0\r\nX-Ok: yes\r\n\r\n",
            events.len()
        ),
    ] {
        assert_eq!(
            serve(reply.as_bytes()).await.unwrap(),
            [("item".into(), "a\nb".into()), ("ended".into(), "c".into())]
        );
    }
    assert_eq!(
        serve(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nbad\r\n\r\n").await,
        Err(RelayError::Http)
    );
}
#[tokio::test]
async fn multiline_events_keep_empty_lines() {
    let events = "event: item\ndata:\ndata: x\ndata:\n\n";
    let wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{events}",
        events.len()
    );
    assert_eq!(
        serve(wire.as_bytes()).await.unwrap(),
        [("item".into(), "\nx\n".into())]
    );
}

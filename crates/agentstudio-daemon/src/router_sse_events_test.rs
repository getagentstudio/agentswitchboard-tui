use super::*;

#[test]
fn events_split_across_reads_come_out_whole_and_in_order() {
    // Arrange: two events, the first cut mid-payload, the second mid-separator.
    let mut decoder = SseEventDecoder::new(1024);

    // Act
    let first = decoder.feed(b"data: {\"a\":").unwrap();
    let second = decoder.feed(b"1}\n\ndata: {\"b\":2}\n").unwrap();
    let third = decoder.feed(b"\n").unwrap();

    // Assert
    assert!(first.is_empty());
    assert_eq!(second, vec!["{\"a\":1}".to_owned()]);
    assert_eq!(third, vec!["{\"b\":2}".to_owned()]);
    assert_eq!(decoder.held_bytes(), 0);
}

#[test]
fn comments_and_crlf_separators_are_read_as_the_router_may_send_them() {
    let mut decoder = SseEventDecoder::new(1024);

    let events = decoder
        .feed(b": keep-alive\r\n\r\ndata: one\r\ndata: two\r\n\r\n")
        .unwrap();

    assert_eq!(events, vec!["one\ntwo".to_owned()]);
}

#[test]
fn an_event_past_its_bound_is_refused_not_grown() {
    let mut decoder = SseEventDecoder::new(8);

    let refused = decoder.feed(b"data: 0123456789");

    assert_eq!(refused, Err(SseDecodeError::EventTooLarge { limit: 8 }));
}

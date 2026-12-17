use super::canonical_uuid;
#[test]
fn only_canonical_uuidv7() {
    let valid = "01905563-9acd-7123-a923-456789abcdef";
    assert!(canonical_uuid(valid));
    for (position, original) in valid.bytes().enumerate() {
        for byte in 0..=127 {
            let mut candidate = valid.as_bytes().to_vec();
            candidate[position] = byte;
            let expected = match position {
                14 => byte == b'7',
                19 => b"89ab".contains(&byte),
                _ if original == b'-' => byte == b'-',
                _ => b"0123456789abcdef".contains(&byte),
            };
            assert_eq!(
                canonical_uuid(std::str::from_utf8(&candidate).unwrap()),
                expected
            );
        }
    }
    assert!(!canonical_uuid(valid.get(1..).unwrap()));
    assert!(!canonical_uuid(&format!("{valid}0")));
}

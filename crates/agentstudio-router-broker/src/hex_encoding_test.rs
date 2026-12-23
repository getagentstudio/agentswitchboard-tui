use super::{decode_hex, lowercase_hex};

#[test]
fn lowercase_hex_round_trips_exact_lengths() {
    let bytes = [0x00, 0x0f, 0xa5, 0xff];
    assert_eq!(lowercase_hex(&bytes), "000fa5ff");
    assert_eq!(decode_hex::<4>("000fa5ff"), Some(bytes));
}

#[test]
fn decode_refuses_uppercase_wrong_length_and_non_hex() {
    for text in [
        "000FA5FF",
        "000fa5f",
        "000fa5ff00",
        "000fa5fg",
        "+00fa5ff",
        "",
    ] {
        assert_eq!(decode_hex::<4>(text), None, "{text:?}");
    }
}

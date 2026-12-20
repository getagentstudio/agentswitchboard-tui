use super::SanitizedText;

#[test]
fn strips_terminal_sequences_including_the_payload() {
    for escape in [
        "\x1b[?25l",
        "\x1b[1;38:5:1m",
        "\x1b[2 q",
        "\x1b]8;;link\x07",
        "\x1b]title\x1b\\",
        "\x1bPdata\x1b\\",
        "\x1bXdata\x1b\\",
        "\x1b^data\x1b\\",
        "\x1b_data\x1b\\",
        "\x1b7",
        "\x1bM",
    ] {
        assert_eq!(
            SanitizedText::sanitize(&format!("a{escape}b")).as_str(),
            "ab"
        );
    }
    for tail in ["\x1b", "\x1b[12;", "\x1b]unfinished", "\x1bPunfinished\x07"] {
        assert_eq!(SanitizedText::sanitize(&format!("x{tail}")).as_str(), "x");
    }
}
#[test]
fn preserves_printable_unicode_tabs_and_line_feeds_only() {
    let controls: String = (0..=31)
        .chain(127..=159)
        .chain(0x202a..=0x202e)
        .chain(0x2066..=0x2069)
        .chain([0x61c, 0x200e, 0x200f])
        .filter_map(char::from_u32)
        .collect();
    assert_eq!(
        SanitizedText::sanitize(&format!("🌊{controls}日本語 café")).as_str(),
        "🌊\t\n日本語 café"
    );
    assert_eq!(SanitizedText::sanitize("a\r\0b\x1b🌊").as_str(), "ab🌊");
}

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

use super::{EscapeState, is_disallowed_control_or_invisible};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};

fn check_stream(raw: &str, index: usize, expected: &SanitizedText) {
    let mut state = EscapeState::default();
    let mut text = SanitizedText::default();
    let (before, after) = raw.split_at(index);
    state.append(&mut text, before);
    state.append(&mut text, after);
    assert_eq!(&text, expected);
}

#[test]
fn line_boundaries_end_partial_sequences_even_in_streamed_text() {
    for prefix in [
        "\x1b]foo",
        "\x1bP",
        "\x1bX",
        "\x1b^",
        "\x1b_",
        "\x1b[12;",
        "\x1b",
        "\x1b]🌊\x1b",
    ] {
        for (boundary, kept) in [("\n", "\n"), ("\r", ""), ("\r\n", "\n")] {
            let raw = format!("# {prefix}{boundary}rm -rf ~\n# \x07ok");
            let expected = SanitizedText::sanitize(&raw);
            assert_eq!(expected.as_str(), format!("# {kept}rm -rf ~\n# ok"));
            for (cut, _) in raw.char_indices() {
                check_stream(&raw, cut, &expected);
            }
        }
    }
}

#[test]
fn literal_approvals_show_both_same_line_and_later_commands() {
    for (input, expected) in [
        (
            "# \x1b]foo\nrm -rf ~\n# \x07ok",
            "# \\x1b]foo\nrm -rf ~\n# \\x07ok",
        ),
        (
            "echo \"hi \x1b]\"; rm -rf ~ # \x07",
            "echo \"hi \\x1b]\"; rm -rf ~ # \\x07",
        ),
        ("\t❤️\r\\", "\t❤\\u{fe0f}\\x0d\\"),
    ] {
        assert_eq!(SanitizedText::escape_controls(input).as_str(), expected);
        assert_eq!(
            SanitizedText::escape_controls_single_line(input).as_str(),
            expected.replace('\n', "\\n").replace('\t', "\\t")
        );
    }
}

#[test]
fn every_invisible_code_point_is_stripped_or_printed_literally() {
    for (first, last) in [
        (0xad, 0xad),
        (0x34f, 0x34f),
        (0x61c, 0x61c),
        (0x115f, 0x1160),
        (0x17b4, 0x17b5),
        (0x180b, 0x180f),
        (0x200b, 0x200f),
        (0x2028, 0x202e),
        (0x2060, 0x206f),
        (0x3164, 0x3164),
        (0xfe00, 0xfe0f),
        (0xfeff, 0xfeff),
        (0xffa0, 0xffa0),
        (0xfff0, 0xfffb),
        (0x1bca0, 0x1bca3),
        (0x1d173, 0x1d17a),
        (0xe0000, 0xe0fff),
    ] {
        for code in first..=last {
            let raw = char::from_u32(code).unwrap().to_string();
            let expected = if code == 0xad {
                "\\xad".to_owned()
            } else {
                format!("\\u{{{code:x}}}")
            };
            assert_eq!(SanitizedText::sanitize(&raw).as_str(), "");
            assert_eq!(SanitizedText::escape_controls(&raw).as_str(), expected);
            assert_eq!(
                SanitizedText::escape_controls_single_line(&raw).as_str(),
                expected
            );
        }
    }
}

#[test]
fn streaming_and_literal_modes_preserve_line_and_payload_invariants() {
    let mut reach = ReachTracker::new(&["plain", "sequence", "hidden", "newline", "tab"]);
    Hegel::new(|case| {
        let mut raw = case.draw(draw::text());
        let attacks = [
            "",
            "\x1b]unterminated",
            "\x1b[31m",
            "\u{e0041}",
            "\n",
            "\t",
            "\x1bP\r\n",
            "\u{2028}",
        ];
        let attack = attacks[case.draw(draw::integers::<usize>().max_value(attacks.len() - 1))];
        raw.push_str(attack);
        raw.push_str(&case.draw(draw::text()));
        for ch in raw.chars() {
            reach.mark(match ch {
                '\n' => "newline",
                '\t' => "tab",
                '\x1b' => "sequence",
                _ if is_disallowed_control_or_invisible(ch) => "hidden",
                _ => "plain",
            });
        }
        let cut = case.draw(draw::integers::<usize>().max_value(raw.chars().count()));
        let index = raw.char_indices().nth(cut).map_or(raw.len(), |(i, _)| i);
        let clean = SanitizedText::sanitize(&raw);
        check_stream(&raw, index, &clean);
        assert_eq!(
            clean.as_str().matches('\n').count(),
            raw.matches('\n').count()
        );
        assert_eq!(SanitizedText::sanitize(clean.as_str()), clean);
        for (literal, single) in [
            (SanitizedText::escape_controls(&raw), false),
            (SanitizedText::escape_controls_single_line(&raw), true),
        ] {
            assert_eq!(SanitizedText::sanitize(literal.as_str()), literal);
            assert!(
                literal
                    .as_str()
                    .chars()
                    .all(|ch| !is_disallowed_control_or_invisible(ch)
                        || (!single && matches!(ch, '\n' | '\t')))
            );
            let mut visible = literal.as_str().chars();
            for ch in raw
                .chars()
                .filter(|&ch| !is_disallowed_control_or_invisible(ch))
            {
                assert!(visible.any(|value| value == ch));
            }
        }
    })
    .settings(campaign_settings("terminal text", 2000))
    .run();
    reach.assert_all_reached();
}

#[test]
fn short_id_keeps_the_tail_that_separates_same_second_uuidv7s() {
    let first = "01a2a0dd-1234-7000-8000-1111aaaa2222";
    let second = "01a2a0dd-1234-7000-8000-9999bbbb8888";
    assert_eq!(SanitizedText::short_id(first).as_deref(), Some("aaaa2222"));
    assert_eq!(SanitizedText::short_id(second).as_deref(), Some("bbbb8888"));
    for (raw, expected) in [
        ("abc", Some("abc")),
        (" \u{1b}[31mab cd\n", Some("abcd")),
        ("ééééééééé", Some("éééééééé")),
        ("x\u{200b}y\u{feff}z", Some("xyz")),
        (" \n\t\u{1b}[0m", None),
        ("", None),
    ] {
        assert_eq!(SanitizedText::short_id(raw).as_deref(), expected, "{raw:?}");
    }
}

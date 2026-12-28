use super::*;
use agstui_projection::SanitizedText;

fn output(value: &str) -> ProjectedBoundedText {
    ProjectedBoundedText {
        text: SanitizedText::sanitize(value),
        cut: false,
        full_bytes: None,
    }
}

#[test]
fn unwraps_only_the_outer_lines_of_a_single_complete_result() {
    for (raw, expected) in [
        (
            "```console\nL01\nSTEP7-ALLOW-OK\n```",
            "L01\nSTEP7-ALLOW-OK",
        ),
        (
            "```\nUser refused permission to run tool\n```",
            "User refused permission to run tool",
        ),
        (
            "\r\n````rust\r\n  ```\r\ncode  \r\n```\r\n````\r\n",
            "  ```\r\ncode  \r\n```",
        ),
        ("\n```\n\n  café \n\n```\n\n", "\n  café \n"),
        ("```\n```", ""),
        ("```console\n\n```", ""),
    ] {
        assert_eq!(fenced_body(raw), Some(expected), "{raw:?}");
    }
    assert_eq!(displayed_output(&output("```\n```"), true), None);
}

#[test]
fn plain_partial_and_multiple_blocks_keep_their_content_except_trailing_space() {
    for raw in [
        "plain output  \n",
        "before\n```\nwords\n```\nafter",
        "```\nwords\n```\nafter",
        "before\n```\nwords\n```",
        "```console\nfirst\n```\n```\nsecond\n```",
        "```sh\nunfinished\n",
        "```\ninline```",
        "``\nshort\n``",
        "````\nshort closer\n```",
        "```\nlong closer\n````",
        " ```\nindented\n```",
        "```\ntrailing space\n``` ",
        "```console more\nwords\n```",
        "```\n",
    ] {
        assert_eq!(
            displayed_output(&output(raw), true).as_deref(),
            Some(raw.trim_end()),
            "{raw:?}"
        );
    }
}

#[test]
fn no_reinterpretation_while_running_or_when_the_result_was_cut() {
    let raw = "```console\nhello\n```";
    let mut value = output(raw);
    assert_eq!(displayed_output(&value, false).as_deref(), Some(raw));
    assert_eq!(displayed_output(&value, true).as_deref(), Some("hello"));
    assert_eq!(value.text.as_str(), raw);
    value.cut = true;
    value.full_bytes = Some(100);
    assert_eq!(
        displayed_output(&value, true),
        Some(format!("{raw}\n[output cut; 100 bytes in full]"))
    );
}

#[test]
fn output_ends_at_the_last_content_line_even_before_a_cut_note() {
    for raw in ["  hello\n\nworld\n", "```sh\n  hello\n\nworld  \n\n```\n"] {
        assert_eq!(
            displayed_output(&output(raw), true).as_deref(),
            Some("  hello\n\nworld")
        );
    }
    let mut cut = output("hello\n");
    cut.cut = true;
    cut.full_bytes = Some(123);
    assert_eq!(
        displayed_output(&cut, true).as_deref(),
        Some("hello\n[output cut; 123 bytes in full]")
    );
}

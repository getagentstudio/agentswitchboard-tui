use super::Grid;
use crate::fixture::text;
use opencode_plugin_abi::{Measure, Read, Rgba, ThemeMode};

struct TerminalMetrics;

impl Read for TerminalMetrics {
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
    fn measure(&self, text: &str) -> Measure {
        let mut measured = Measure::default();
        for ch in text.chars() {
            measured.graphemes += 1;
            measured.cells += if ch == '界' { 2 } else { 1 };
        }
        measured
    }
}

#[test]
fn wrapping_keeps_words_and_whitespace_and_splits_only_overlong_words() {
    let grid = Grid {
        width: 6,
        rows: 4,
        read: &TerminalMetrics,
    };
    for (input, expected) in [
        ("two dogs", vec!["two ", "dogs"]),
        ("a  dogs", vec!["a  ", "dogs"]),
        ("abc 界界", vec!["abc ", "界界"]),
        ("abc\tdog", vec!["abc ", "dog"]),
        ("abcd abcdefg", vec!["abcd a", "bcdefg"]),
        ("abc\n\ndef", vec!["abc", "", "def"]),
        ("\x1b[31mtwo dogs", vec!["two ", "dogs"]),
    ] {
        assert_eq!(grid.wrap(input), expected, "{input:?}");
    }
    assert_eq!(text(&grid.row("preview", "two dogs", false)), "two…");
}

#[test]
fn overflow_marks_only_truncated_rows_and_respects_wide_cells() {
    let grid = Grid {
        width: 5,
        rows: 1,
        read: &TerminalMetrics,
    };
    for (input, expected) in [
        ("abcde", "abcde"),
        ("abcdef", "abcd…"),
        ("abc界", "abc界"),
        ("abc界x", "abc…"),
        ("界界界", "界界…"),
        ("ab\ncd", "ab…"),
    ] {
        let row = text(&grid.row("sample", input, false));
        assert_eq!(row, expected);
        assert!(usize::try_from(grid.read.measure(&row).cells).unwrap() <= grid.width);
    }
}

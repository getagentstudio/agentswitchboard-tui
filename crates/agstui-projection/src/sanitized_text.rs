fn is_disallowed_control_or_invisible(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00ad}'                   // SOFT HYPHEN
            | '\u{034f}'                 // COMBINING GRAPHEME JOINER
            | '\u{061c}'                 // ARABIC LETTER MARK
            | '\u{115f}'..='\u{1160}'    // HANGUL CHOSEONG/JUNGSEONG FILLER
            | '\u{17b4}'..='\u{17b5}'    // KHMER VOWEL INHERENT AQ/AA
            | '\u{180b}'..='\u{180f}'    // MONGOLIAN FVS / VOWEL SEPARATOR
            | '\u{200b}'..='\u{200f}'    // ZWSP, ZWNJ, ZWJ, LRM, RLM
            | '\u{2028}'..='\u{202e}'    // LINE/PARAGRAPH SEP + BIDI EMBED/OVERRIDE
            | '\u{2060}'..='\u{206f}'    // WORD JOINER, INVISIBLE OPS, BIDI ISOLATES, DEPRECATED FORMAT
            | '\u{3164}'                 // HANGUL FILLER
            | '\u{fe00}'..='\u{fe0f}'    // VARIATION SELECTORS
            | '\u{feff}'                 // BOM / ZWNBSP
            | '\u{ffa0}'                 // HALFWIDTH HANGUL FILLER
            | '\u{fff0}'..='\u{fffb}'    // INTERLINEAR ANNOTATION / SPECIALS
            | '\u{1bca0}'..='\u{1bca3}'  // SHORTHAND FORMAT CONTROLS
            | '\u{1d173}'..='\u{1d17a}'  // MUSICAL SYMBOL FORMAT CONTROLS
            | '\u{e0000}'..='\u{e0fff}'  // UNICODE PLANE 14 DEFAULT IGNORABLE (TAGS + VARIATION SELECTORS SUPPLEMENT)
        )
}

/// Text safe to render in a terminal. Only tabs and line feeds survive among controls.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct SanitizedText(String);

impl SanitizedText {
    pub fn sanitize(raw: &str) -> Self {
        let mut text = Self::default();
        EscapeState::default().append(&mut text, raw);
        text
    }
    /// The last eight printable characters of an identifier, for a label with no title.
    /// UUIDv7s minted in the same second share their leading timestamp, so only their
    /// tails tell them apart. `None` when nothing printable remains.
    pub fn short_id(raw: &str) -> Option<String> {
        const SHOWN: usize = 8;
        let clean = Self::sanitize(raw);
        let chars: Vec<char> = clean.0.chars().filter(|c| !c.is_whitespace()).collect();
        let skipped = chars.len().saturating_sub(SHOWN);
        let tail: String = chars.into_iter().skip(skipped).collect();
        (!tail.is_empty()).then_some(tail)
    }
    /// Show provider text literally, including the payload of terminal sequences.
    pub fn escape_controls(raw: &str) -> Self {
        Self::escape_with(raw, true)
    }

    /// For single-line bridge fields (`approval_forms.rs`), also escapes `\n` and `\t`
    /// so single-line truncation in OpenCode's native prompt cannot hide later lines.
    pub fn escape_controls_single_line(raw: &str) -> Self {
        Self::escape_with(raw, false)
    }

    fn escape_with(raw: &str, allow_multiline_ws: bool) -> Self {
        use std::fmt::Write;
        let mut out = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if (allow_multiline_ws && matches!(ch, '\n' | '\t'))
                || !is_disallowed_control_or_invisible(ch)
            {
                out.push(ch);
            } else if ch == '\n' {
                out.push_str("\\n");
            } else if ch == '\t' {
                out.push_str("\\t");
            } else if (u32::from(ch)) <= 0xff {
                let _ = write!(out, "\\x{:02x}", u32::from(ch));
            } else {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(ch));
            }
        }
        Self(out)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Keep the parser state between live additions, including a split string terminator.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum EscapeState {
    #[default]
    Plain,
    Escape,
    Csi,
    StringControl {
        osc: bool,
        escaped: bool,
    },
}

impl EscapeState {
    pub(crate) fn append(&mut self, text: &mut SanitizedText, raw: &str) {
        for ch in raw.chars() {
            if matches!(ch, '\n' | '\r') {
                *self = Self::Plain;
                if ch == '\n' {
                    text.0.push(ch);
                }
                continue;
            }
            *self = match *self {
                Self::StringControl { osc, escaped } => {
                    if (osc && ch == '\x07') || (escaped && ch == '\\') || ch == '\u{9c}' {
                        Self::Plain
                    } else {
                        Self::StringControl {
                            osc,
                            escaped: ch == '\x1b',
                        }
                    }
                }
                _ if ch == '\x1b' => Self::Escape,
                Self::Escape if ch == '[' => Self::Csi,
                Self::Escape if matches!(ch, ']' | 'P' | 'X' | '^' | '_') => Self::StringControl {
                    osc: ch == ']',
                    escaped: false,
                },
                Self::Escape if (' '..='~').contains(&ch) => Self::Plain,
                Self::Csi if (' '..='?').contains(&ch) => Self::Csi,
                Self::Csi if ('@'..='~').contains(&ch) => Self::Plain,
                _ => {
                    if ch == '\t' || !is_disallowed_control_or_invisible(ch) {
                        text.0.push(ch);
                    }
                    Self::Plain
                }
            };
        }
    }
}

#[cfg(test)]
#[path = "sanitized_text_test.rs"]
mod tests;

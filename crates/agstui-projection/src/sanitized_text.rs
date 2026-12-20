/// Text safe to render in a terminal. Only tabs and line feeds survive among controls.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct SanitizedText(String);

impl SanitizedText {
    pub fn sanitize(raw: &str) -> Self {
        let mut text = Self::default();
        EscapeState::default().append(&mut text, raw);
        text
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
                    if matches!(ch, '\n' | '\t')
                        || !(ch.is_control()
                            || matches!(ch,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
                    {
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

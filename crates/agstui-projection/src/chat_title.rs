use crate::SanitizedText;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatTitle {
    manual: Option<String>,
    reported: Option<String>,
    first: Option<String>,
    folder: Option<String>,
}

pub enum NameSource<'a> {
    Manual(&'a str),
    Reported(&'a str),
    Prompt(&'a str),
    Folder(&'a str, &'a str),
}

pub fn title_line(text: &str) -> Option<String> {
    let safe = SanitizedText::sanitize(text.lines().find(|line| !line.trim().is_empty())?);
    let line = safe
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!line.is_empty()).then(|| line.chars().take(240).collect())
}

impl ChatTitle {
    pub fn best(&self) -> Option<&str> {
        self.manual
            .as_deref()
            .or(self.reported.as_deref())
            .or(self.first.as_deref())
            .or(self.folder.as_deref())
    }
}

impl ChatTitle {
    pub fn learn(&mut self, source: NameSource<'_>) -> Option<String> {
        let name = self;
        let old = name.best().map(str::to_owned);
        match source {
            NameSource::Manual(title) => name.manual = Some(title_line(title)?),
            NameSource::Reported(title) => name.reported = Some(title_line(title)?),
            NameSource::Prompt(text) => {
                if name.first.is_none() {
                    name.first = title_line(text);
                }
            }
            NameSource::Folder(path, agent) => {
                let folder = std::path::Path::new(path).file_name()?.to_str()?;
                name.folder = Some(format!("{} · {agent}", title_line(folder)?));
            }
        }
        let current = name.best()?;
        (Some(current) != old.as_deref()).then(|| current.to_owned())
    }

    pub fn has_prompt(&self) -> bool {
        self.first.is_some()
    }
}

//! Cursorless follow text. Raw offsets count the original UTF-8, including removed escapes.
use crate::{EphemeralLivePart, ObservationDelta, SanitizedText, sanitized_text::EscapeState};
use agentstudio_gateway_contract::observation_records::RawRouterFollowFrame;
use switchboard_session_calls::FollowFrame;

#[derive(Default, Debug, Eq, PartialEq)]
pub(crate) struct LiveParts(Vec<(EphemeralLivePart, EscapeState)>);
impl LiveParts {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &EphemeralLivePart> {
        self.0.iter().map(|(part, _)| part)
    }
    pub fn remove(&mut self, id: &str) {
        self.0.retain(|(part, _)| part.item_id != id);
    }
    pub fn apply(
        &mut self,
        raw: RawRouterFollowFrame,
        limit: usize,
    ) -> Result<ObservationDelta, &'static str> {
        let frame = serde_json::from_str(raw.as_str()).map_err(|_| "invalid live frame")?;
        let (item_id, part_id, revision, offset, text, full_bytes) = match frame {
            FollowFrame::OpenText {
                item_id,
                part_id,
                part_revision,
                text,
                ..
            } => (
                item_id,
                part_id,
                part_revision,
                None,
                text.text().to_owned(),
                text.full_bytes().map(|n| n.get()),
            ),
            FollowFrame::TextAddition {
                item_id,
                part_id,
                part_revision,
                from_byte,
                text,
                ..
            } => (item_id, part_id, part_revision, Some(from_byte), text, None),
            FollowFrame::Baseline { .. } => return Ok(ObservationDelta::Ignored),
            FollowFrame::WaitingListChanged { .. }
            | FollowFrame::Event { .. }
            | FollowFrame::End { .. } => {
                return Err("unexpected live frame");
            }
        };
        let item_id: String = item_id.into();
        let part_id: String = part_id.into();
        let existing = self
            .iter()
            .position(|p| p.item_id == item_id && p.part_id == part_id);
        let used = self.iter().map(|p| p.raw_byte_len).sum::<usize>();
        if let Some(from) = offset {
            // A fresh cut can clear the part while its stream continues.
            let Some((part, parser)) = existing.and_then(|idx| self.0.get_mut(idx)) else {
                return Ok(ObservationDelta::Ignored);
            };
            if used + text.len() > limit {
                return Err("live piece budget exceeded");
            }
            if revision != part.part_revision
                || usize::try_from(from).ok() != Some(part.raw_byte_len)
                || part.cut
            {
                return Err("live piece offset or revision mismatch");
            }
            parser.append(&mut part.text, &text);
            part.raw_byte_len += text.len();
        } else {
            let previous = existing.and_then(|idx| self.0.get(idx)).map(|(p, _)| p);
            let replacement = previous.map_or(0, |p| p.raw_byte_len);
            // Empty parts also consume space. Bound their number independently of text length.
            if used - replacement + text.len() > limit
                || (existing.is_none()
                    && self.0.len() >= limit.div_ceil(std::mem::size_of::<EphemeralLivePart>()))
            {
                return Err("live piece budget exceeded");
            }
            if previous.is_some_and(|p| revision < p.part_revision) {
                return Err("obsolete live revision");
            }
            let mut parser = EscapeState::default();
            let mut sanitized = SanitizedText::default();
            parser.append(&mut sanitized, &text);
            let entry = (
                EphemeralLivePart {
                    item_id: item_id.clone(),
                    part_id: part_id.clone(),
                    part_revision: revision,
                    text: sanitized,
                    raw_byte_len: text.len(),
                    cut: full_bytes.is_some(),
                    full_bytes,
                },
                parser,
            );
            if let Some(old) = existing.and_then(|idx| self.0.get_mut(idx)) {
                *old = entry;
            } else {
                self.0.push(entry);
            }
        }
        Ok(ObservationDelta::LivePieceUpdated { item_id, part_id })
    }
}

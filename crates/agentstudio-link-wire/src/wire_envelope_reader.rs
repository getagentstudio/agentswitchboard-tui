//! Reading one envelope's fields in order, each refused as malformed when
//! the envelope ends early or a field breaks its bound. A child of
//! `wire_frame_decoder`.

use super::FramingError;
use crate::wire_messages::{MAX_SESSION_ID_BYTES, ScreenFocus, SessionRef, SwitchNumber};

pub(super) struct EnvelopeReader<'bytes> {
    pub(super) bytes: &'bytes [u8],
}

impl<'bytes> EnvelopeReader<'bytes> {
    fn take(&mut self, count: usize) -> Result<&'bytes [u8], FramingError> {
        let (taken, rest) = self
            .bytes
            .split_at_checked(count)
            .ok_or(FramingError::MalformedEnvelope("envelope ends early"))?;
        self.bytes = rest;
        Ok(taken)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], FramingError> {
        let (taken, rest) = self
            .bytes
            .split_first_chunk::<N>()
            .ok_or(FramingError::MalformedEnvelope("envelope ends early"))?;
        self.bytes = rest;
        Ok(*taken)
    }
    pub(super) fn u8(&mut self) -> Result<u8, FramingError> {
        Ok(u8::from_be_bytes(self.array()?))
    }
    pub(super) fn u16(&mut self) -> Result<u16, FramingError> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    pub(super) fn u32(&mut self) -> Result<u32, FramingError> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    pub(super) fn u64(&mut self) -> Result<u64, FramingError> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    pub(super) fn text(&mut self, max_bytes: usize) -> Result<String, FramingError> {
        let len = usize::from(self.u16()?);
        if len > max_bytes {
            return Err(FramingError::MalformedEnvelope("text field too long"));
        }
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|_| FramingError::MalformedEnvelope("text field is not UTF-8"))
    }
    pub(super) fn session(&mut self) -> Result<SessionRef, FramingError> {
        Ok(SessionRef {
            session_id: self.text(MAX_SESSION_ID_BYTES)?,
            history: self.u64()?,
        })
    }
    pub(super) fn focus(&mut self) -> Result<ScreenFocus, FramingError> {
        Ok(ScreenFocus {
            switch_number: SwitchNumber(self.u64()?),
            session: self.session()?,
        })
    }
}

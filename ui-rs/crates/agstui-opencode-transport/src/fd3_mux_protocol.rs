use tokio::io::{AsyncRead, AsyncReadExt};

pub const MAX_CHUNK_BYTES: usize = 16_384;
pub const MAX_CONCURRENT_STREAMS: usize = 8;
pub const MAX_STREAM_BUFFER_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum RelayError {
    #[error("invalid relay frame")]
    Malformed,
    #[error("relay closed or truncated")]
    Closed,
    #[error("relay stream limit reached")]
    StreamLimit,
    #[error("gateway reset stream")]
    Reset,
    #[error("relay unread body exceeds byte budget")]
    BufferLimit,
    #[error("invalid HTTP framing")]
    Http,
    #[error("invalid event stream")]
    Event,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Op {
    Open = 1,
    Data = 2,
    Eof = 3,
    Reset = 4,
}

pub(crate) fn header(id: u32, op: Op, len: usize) -> Result<[u8; 9], RelayError> {
    if id == 0 || len > MAX_CHUNK_BYTES || (op != Op::Data && len != 0) {
        return Err(RelayError::Malformed);
    }
    let [a, b, c, d] = id.to_le_bytes();
    let [e, f, g, h] = u32::try_from(len)
        .map_err(|_| RelayError::Malformed)?
        .to_le_bytes();
    Ok([a, b, c, d, op as u8, e, f, g, h])
}

pub(crate) async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
    last_opened: impl FnOnce() -> u32,
) -> Result<(u32, Op, Vec<u8>), RelayError> {
    let mut head = [0; 9];
    reader
        .read_exact(&mut head)
        .await
        .map_err(|_| RelayError::Closed)?;
    let [a, b, c, d, tag, e, f, g, h] = head;
    let id = u32::from_le_bytes([a, b, c, d]);
    let size =
        usize::try_from(u32::from_le_bytes([e, f, g, h])).map_err(|_| RelayError::Malformed)?;
    let op = match tag {
        2 => Op::Data,
        3 => Op::Eof,
        4 => Op::Reset,
        _ => return Err(RelayError::Malformed),
    };
    header(id, op, size)?;
    if id > last_opened() {
        return Err(RelayError::Malformed);
    }
    let mut data = vec![0; size];
    reader
        .read_exact(&mut data)
        .await
        .map_err(|_| RelayError::Closed)?;
    Ok((id, op, data))
}
#[cfg(test)]
#[path = "fd3_mux_protocol_test.rs"]
mod tests;

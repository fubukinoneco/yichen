use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};

pub(crate) const MAX_HEADER: usize = 262_144;
pub(crate) const MAX_BYTES: usize = 1_048_576;
const MAGIC: [u8; 4] = *b"YFW1";

pub(crate) struct Frame<H> {
    pub header: H,
    pub bytes: Vec<u8>,
}
impl<H> Frame<H> {
    pub fn control(header: H) -> Self {
        Self {
            header,
            bytes: Vec::new(),
        }
    }
}

pub(crate) fn read_frame<H: DeserializeOwned>(
    input: &mut impl Read,
) -> io::Result<Option<Frame<H>>> {
    let mut prefix = [0u8; 12];
    loop {
        match input.read(&mut prefix[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    input.read_exact(&mut prefix[1..])?;
    if prefix[..4] != MAGIC {
        return Err(invalid());
    }
    let header_len = u32::from_le_bytes(prefix[4..8].try_into().map_err(|_| invalid())?) as usize;
    let bytes_len = u32::from_le_bytes(prefix[8..12].try_into().map_err(|_| invalid())?) as usize;
    if header_len == 0 || header_len > MAX_HEADER || bytes_len > MAX_BYTES {
        return Err(invalid());
    }
    let mut header = vec![0; header_len];
    input.read_exact(&mut header)?;
    let header = serde_json::from_slice(&header).map_err(|_| invalid())?;
    let mut bytes = vec![0; bytes_len];
    input.read_exact(&mut bytes)?;
    Ok(Some(Frame { header, bytes }))
}

pub(crate) fn write_frame<H: Serialize>(
    output: &mut impl Write,
    frame: &Frame<H>,
) -> io::Result<()> {
    let header = serde_json::to_vec(&frame.header).map_err(|_| invalid())?;
    if header.is_empty() || header.len() > MAX_HEADER || frame.bytes.len() > MAX_BYTES {
        return Err(invalid());
    }
    output.write_all(&MAGIC)?;
    output.write_all(&(header.len() as u32).to_le_bytes())?;
    output.write_all(&(frame.bytes.len() as u32).to_le_bytes())?;
    output.write_all(&header)?;
    output.write_all(&frame.bytes)?;
    output.flush()
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid native worker frame")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_bytes_roundtrip_and_bounds() {
        let frame = Frame {
            header: (7u64, "write"),
            bytes: vec![0, 255, 128, 0],
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &frame).expect("encode");
        let decoded: Frame<(u64, String)> = read_frame(&mut wire.as_slice())
            .expect("decode")
            .expect("frame");
        assert_eq!(decoded.bytes, frame.bytes);
        assert_eq!(decoded.header, (7, "write".into()));
        let frame = Frame {
            header: 1u8,
            bytes: vec![0; MAX_BYTES + 1],
        };
        assert!(write_frame(&mut Vec::new(), &frame).is_err());
        let mut oversized = b"YFW1".to_vec();
        oversized.extend_from_slice(&(MAX_HEADER as u32 + 1).to_le_bytes());
        oversized.extend_from_slice(&0u32.to_le_bytes());
        assert!(read_frame::<u8>(&mut oversized.as_slice()).is_err());
    }
}

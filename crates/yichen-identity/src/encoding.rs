use base64ct::{Base64UrlUnpadded, Encoding};

pub(crate) fn encode(bytes: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(bytes)
}

pub(crate) fn decode(value: &str) -> Result<Vec<u8>, ()> {
    Base64UrlUnpadded::decode_vec(value).map_err(|_| ())
}

pub(crate) fn decode_array<const N: usize>(value: &str) -> Result<[u8; N], ()> {
    decode(value)?.try_into().map_err(|_| ())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

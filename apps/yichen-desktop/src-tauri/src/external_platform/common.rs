//! Shared crypto / HTTP / JSON helpers for the external platform adapters.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::Engine as _;
use md5::Digest as _;

use super::ExternalPlatformError;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

const RANDOM_CHARS: &[u8] = b"1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ";

#[must_use]
pub fn md5_hex(data: &[u8]) -> String {
    hex::encode(md5::Md5::digest(data))
}

#[must_use]
pub fn md5_hex_str(data: &str) -> String {
    md5_hex(data.as_bytes())
}

#[must_use]
pub fn random_alnum(length: usize) -> String {
    let mut bytes = [0_u8; 64];
    let mut out = String::with_capacity(length);
    for _ in 0..length {
        let _ = getrandom::fill(&mut bytes);
        let index = usize::from(bytes[0]) % RANDOM_CHARS.len();
        out.push(char::from(RANDOM_CHARS[index]));
    }
    out
}

#[must_use]
pub fn random_uuid_v4() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hexed = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hexed[0..8],
        &hexed[8..12],
        &hexed[12..16],
        &hexed[16..20],
        &hexed[20..32]
    )
}

#[must_use]
pub fn random_u64_decimal() -> String {
    let mut bytes = [0_u8; 8];
    let _ = getrandom::fill(&mut bytes);
    let value = u64::from_be_bytes(bytes);
    value.to_string()
}

pub fn audio_mime_type_from_url(value: &str) -> &'static str {
    let path = value.split(['?', '#']).next().unwrap_or(value);
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("aac") => "audio/aac",
        Some("flac") => "audio/flac",
        Some("m4a" | "mp4") => "audio/mp4",
        Some("oga" | "ogg" | "opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        _ => "audio/mpeg",
    }
}

pub fn aes_cbc_encrypt_hex(
    plaintext: &[u8],
    key: &[u8],
    iv: &[u8],
) -> Result<String, ExternalPlatformError> {
    Ok(hex::encode(aes_cbc_encrypt_raw(plaintext, key, iv)?))
}

pub fn aes_cbc_encrypt_raw(
    plaintext: &[u8],
    key: &[u8],
    iv: &[u8],
) -> Result<Vec<u8>, ExternalPlatformError> {
    let cipher = Aes128CbcEnc::new_from_slices(key, iv).map_err(|_| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "AES 参数无效")
    })?;
    Ok(cipher.encrypt_padded_vec_mut::<Pkcs7>(plaintext))
}

pub fn aes_cbc_decrypt_hex(
    hex_data: &str,
    key: &[u8],
    iv: &[u8],
) -> Result<Vec<u8>, ExternalPlatformError> {
    let data = hex::decode(hex_data).map_err(|_| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "AES 密文不是有效 hex")
    })?;
    aes_cbc_decrypt(&data, key, iv)
}

pub fn aes_cbc_decrypt(
    data: &[u8],
    key: &[u8],
    iv: &[u8],
) -> Result<Vec<u8>, ExternalPlatformError> {
    let cipher = Aes128CbcDec::new_from_slices(key, iv).map_err(|_| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "AES 参数无效")
    })?;
    cipher
        .decrypt_padded_vec_mut::<Pkcs7>(data)
        .map_err(|_| ExternalPlatformError::new("external_platform.crypto_invalid", "AES 解密失败"))
}

/// 酷狗使用的“零填充 + 裸 RSA”加密：消息左补零到密钥长度后做模幂，输出大写 hex。
pub fn rsa_raw_encrypt_hex(
    data: &[u8],
    public_key_pem: &str,
) -> Result<String, ExternalPlatformError> {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::traits::PublicKeyParts;
    let key = rsa::RsaPublicKey::from_public_key_pem(public_key_pem).map_err(|_| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "RSA 公钥无效")
    })?;
    let key_len = key.n().bits().div_ceil(8);
    if data.len() > key_len {
        return Err(ExternalPlatformError::new(
            "external_platform.crypto_invalid",
            "RSA 消息过长",
        ));
    }
    let mut padded = vec![0_u8; key_len];
    padded[key_len - data.len()..].copy_from_slice(data);
    let message = rsa::BigUint::from_bytes_be(&padded);
    let encrypted = message.modpow(key.e(), key.n());
    let bytes = encrypted.to_bytes_be();
    let mut out = vec![0_u8; key_len];
    out[key_len - bytes.len()..].copy_from_slice(&bytes);
    Ok(hex::encode_upper(out))
}

/// 标准 RSA PKCS#1 v1.5 加密，输出小写 hex（网易云 weapi 使用）。
pub fn rsa_pkcs1_encrypt_hex(
    data: &[u8],
    public_key_pem: &str,
) -> Result<String, ExternalPlatformError> {
    use rsa::pkcs8::DecodePublicKey;
    let key = rsa::RsaPublicKey::from_public_key_pem(public_key_pem).map_err(|_| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "RSA 公钥无效")
    })?;
    let mut rng = rand::rngs::OsRng;
    let encrypted = key
        .encrypt(&mut rng, rsa::pkcs1v15::Pkcs1v15Encrypt, data)
        .map_err(|_| {
            ExternalPlatformError::new("external_platform.crypto_invalid", "RSA 加密失败")
        })?;
    Ok(hex::encode(encrypted))
}

pub fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn base64_decode(data: &str) -> Result<Vec<u8>, ExternalPlatformError> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| {
            ExternalPlatformError::new("external_platform.decode_invalid", "Base64 解码失败")
        })
}

/// 酷狗 MID：把 MD5 hex 视为 16 进制大整数，转十进制字符串。
#[must_use]
pub fn calculate_mid(guid_md5_hex: &str) -> String {
    num_bigint::BigUint::parse_bytes(guid_md5_hex.as_bytes(), 16)
        .map(|value| value.to_str_radix(10))
        .unwrap_or_else(|| "0".to_owned())
}

#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

#[must_use]
pub fn now_unix_secs() -> u64 {
    now_unix_ms() / 1000
}

pub fn json_str(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    match current {
        serde_json::Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

pub fn json_i64(value: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    match current {
        serde_json::Value::Number(number) => number.as_i64(),
        serde_json::Value::String(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

/// Array-safe variant of ``json_i64``.
///
/// ``serde_json::Value::get(&str)`` only indexes objects; a numeric string
/// such as ``"0"`` cannot address an array element, which made Bilibili's
/// ``data.pages[0].cid`` always resolve to ``None``. This helper treats a
/// numeric key as an array index when the current value is an array, and
/// otherwise keeps the object lookup semantics.
pub fn json_i64_path(value: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    let mut current = value;
    for key in keys {
        current = match current {
            serde_json::Value::Array(items) => {
                key.parse::<usize>().ok().and_then(|index| items.get(index))
            }
            _ => current.get(*key),
        }?;
    }
    match current {
        serde_json::Value::Number(number) => number.as_i64(),
        serde_json::Value::String(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

pub fn json_bool(value: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    current.as_bool()
}

pub fn json_array<'a>(
    value: &'a serde_json::Value,
    keys: &[&str],
) -> Option<&'a Vec<serde_json::Value>> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    current.as_array()
}

#[must_use]
pub fn cookie_header(cookies: &[(String, String)]) -> String {
    cookies
        .iter()
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Splits raw ``Set-Cookie`` header values into individual cookie
/// assignments.
///
/// HTTP/2 coalesces multiple ``Set-Cookie`` headers into one header value
/// separated by ``, ``. A naive ``split(';').next()`` would only keep the
/// first cookie, silently dropping the rest. The splitter starts a new cookie
/// at every ``, `` that is immediately followed by a cookie-name assignment
/// (``name=``), which also avoids splitting inside ``Expires`` dates such as
/// ``Mon, 04 Aug 2026 ...``.
#[must_use]
pub fn split_set_cookie_headers(set_cookie_headers: &[String]) -> Vec<String> {
    let mut cookies = Vec::new();
    for header in set_cookie_headers {
        let mut rest = header.as_str();
        let mut cursor = 0_usize;
        let bytes = header.as_bytes();
        while cursor < bytes.len() {
            let mut end = bytes.len();
            for index in cursor..bytes.len() {
                if bytes[index] == b','
                    && index + 1 < bytes.len()
                    && bytes[index + 1] == b' '
                    && looks_like_cookie_name_start(&header[index + 2..])
                {
                    end = index;
                    break;
                }
            }
            let part = &rest[..end - cursor];
            let part = part.trim();
            if !part.is_empty() {
                cookies.push(part.to_owned());
            }
            if end == bytes.len() {
                break;
            }
            cursor = end + 2;
            rest = &header[cursor..];
        }
    }
    cookies
}

fn looks_like_cookie_name_start(value: &str) -> bool {
    let Some((name, _)) = value.split_once('=') else {
        return false;
    };
    let name = name.trim();
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// 从 `Set-Cookie` 响应头列表中提取指定 cookie 的值。
#[must_use]
pub fn cookie_value(set_cookie_headers: &[String], name: &str) -> Option<String> {
    for cookie in split_set_cookie_headers(set_cookie_headers) {
        for part in cookie.split(';') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once('=') {
                if key.trim().eq_ignore_ascii_case(name) {
                    return Some(value.trim().to_owned());
                }
            }
        }
    }
    None
}

/// 提取全部 Set-Cookie 的 `name=value` 对。
#[must_use]
pub fn cookie_pairs(set_cookie_headers: &[String]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for cookie in split_set_cookie_headers(set_cookie_headers) {
        if let Some((key, value)) = cookie
            .split(';')
            .next()
            .and_then(|part| part.trim().split_once('='))
        {
            let key = key.trim().to_owned();
            let value = value.trim().to_owned();
            if !key.is_empty() {
                pairs.push((key, value));
            }
        }
    }
    pairs
}

/// Merges an existing ``name=value; ...`` cookie header with raw
/// ``Set-Cookie`` response headers. New values replace same-name cookies in
/// place and brand-new cookies are appended, so a QR login session can carry
/// device cookies (buvid3/buvid4) together with the final login cookies.
#[must_use]
pub fn merge_cookie_header(current: &str, set_cookie_headers: &[String]) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in current.split(';') {
        if let Some((key, value)) = part.trim().split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() && !value.is_empty() {
                pairs.push((key.to_owned(), value.to_owned()));
            }
        }
    }
    // A response may expose multiple Set-Cookie fields as one HTTP/2-combined
    // header.  Always normalize it through the same splitter used by
    // `cookie_pairs`; otherwise only the first assignment survives the login
    // hand-off (notably dropping Netease's final MUSIC_U cookie).
    for header in split_set_cookie_headers(set_cookie_headers) {
        if let Some((key, value)) = header
            .split(';')
            .next()
            .and_then(|part| part.trim().split_once('='))
        {
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() || value.is_empty() {
                continue;
            }
            if let Some(existing) = pairs
                .iter_mut()
                .find(|(current_key, _)| current_key.eq_ignore_ascii_case(key))
            {
                existing.1 = value.to_owned();
            } else {
                pairs.push((key.to_owned(), value.to_owned()));
            }
        }
    }
    cookie_header(&pairs)
}

/// 将响应头中的 Set-Cookie 提取为字符串列表。
#[must_use]
pub fn extract_set_cookie_headers(response: &reqwest::Response) -> Vec<String> {
    response
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_i64_path_indexes_arrays_with_numeric_strings() {
        let value = json!({"data": {"pages": [{"cid": 42}, {"cid": 43}]}});
        assert_eq!(
            json_i64_path(&value, &["data", "pages", "0", "cid"]),
            Some(42)
        );
        assert_eq!(
            json_i64_path(&value, &["data", "pages", "1", "cid"]),
            Some(43)
        );
        assert_eq!(json_i64_path(&value, &["data", "pages", "9", "cid"]), None);
        assert_eq!(json_i64_path(&json!({"a": {"b": 7}}), &["a", "b"]), Some(7));
        assert_eq!(json_i64_path(&json!({"a": "12"}), &["a"]), Some(12));
        // The legacy helper intentionally keeps its object-only semantics.
        assert_eq!(json_i64(&value, &["data", "pages", "0", "cid"]), None);
    }

    #[test]
    fn set_cookie_split_handles_http2_combined_headers_and_expires_dates() {
        let headers = vec![
            "NMTID=abc123; Max-Age=315360000; Expires=Mon, 04 Aug 2026 00:00:00 GMT; Path=/; Domain=music.163.com, MUSIC_U=xyz789; Path=/; HttpOnly".to_owned(),
        ];
        let cookies = split_set_cookie_headers(&headers);
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0].starts_with("NMTID=abc123"));
        assert!(cookies[1].starts_with("MUSIC_U=xyz789"));

        let pairs = cookie_pairs(&headers);
        assert!(
            pairs
                .iter()
                .any(|(key, value)| key == "NMTID" && value == "abc123")
        );
        assert!(
            pairs
                .iter()
                .any(|(key, value)| key == "MUSIC_U" && value == "xyz789")
        );
        assert_eq!(cookie_value(&headers, "MUSIC_U").as_deref(), Some("xyz789"));
        assert_eq!(cookie_value(&headers, "NMTID").as_deref(), Some("abc123"));
        assert_eq!(cookie_value(&headers, "missing"), None);
    }

    #[test]
    fn set_cookie_split_keeps_single_http1_headers() {
        let headers = vec!["qrsig=abcd; Path=/; Domain=ptlogin2.qq.com".to_owned()];
        let pairs = cookie_pairs(&headers);
        assert!(
            pairs
                .iter()
                .any(|(key, value)| key == "qrsig" && value == "abcd")
        );
        assert_eq!(cookie_value(&headers, "qrsig").as_deref(), Some("abcd"));
    }

    #[test]
    fn cookie_merge_keeps_every_cookie_from_a_combined_header() {
        let headers = vec![
            "NMTID=new-device; Expires=Mon, 04 Aug 2026 00:00:00 GMT; Path=/, MUSIC_U=login-token; Path=/; HttpOnly".to_owned(),
        ];

        let merged = merge_cookie_header("NMTID=old-device; os=pc", &headers);

        assert!(merged.contains("NMTID=new-device"));
        assert!(merged.contains("MUSIC_U=login-token"));
        assert!(merged.contains("os=pc"));
        assert!(!merged.contains("NMTID=old-device"));
    }
}

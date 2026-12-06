use std::collections::HashSet;
use std::fmt;

use serde::de::{DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES;

pub const REMOTE_JSON_MAX_DEPTH: usize = 32;
pub const REMOTE_JSON_MAX_NODES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrictJsonError {
    FrameTooLarge,
    InvalidJson,
}

/// Check the original bytes before Value or a typed map can erase duplicate keys.
pub fn decode_strict_json<T: DeserializeOwned>(payload: &[u8]) -> Result<T, StrictJsonError> {
    if payload.is_empty() || payload.len() > REMOTE_CONTROL_MAX_FRAME_BYTES {
        return Err(StrictJsonError::FrameTooLarge);
    }
    let text = std::str::from_utf8(payload).map_err(|_| StrictJsonError::InvalidJson)?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let mut nodes = 0;
    JsonValue {
        depth: 0,
        nodes: &mut nodes,
    }
    .deserialize(&mut deserializer)
    .and_then(|()| deserializer.end())
    .map_err(|_| StrictJsonError::InvalidJson)?;
    serde_json::from_str(text).map_err(|_| StrictJsonError::InvalidJson)
}

struct JsonValue<'a> {
    depth: usize,
    nodes: &'a mut usize,
}

impl<'de> DeserializeSeed<'de> for JsonValue<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        if self.depth > REMOTE_JSON_MAX_DEPTH || *self.nodes >= REMOTE_JSON_MAX_NODES {
            return Err(serde::de::Error::custom("bounded remote JSON exceeded"));
        }
        *self.nodes += 1;
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for JsonValue<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded strict JSON")
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        while sequence
            .next_element_seed(JsonValue {
                depth: self.depth + 1,
                nodes: &mut *self.nodes,
            })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("duplicate remote JSON key"));
            }
            map.next_value_seed(JsonValue {
                depth: self.depth + 1,
                nodes: &mut *self.nodes,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn original_bytes_reject_duplicates_utf8_non_json_and_trailing_data() {
        for invalid in [
            br#"{"a":1,"a":2}"#.as_slice(),
            br#"{"a":1,"\u0061":2}"#,
            b"{\"x\":\"\xff\"}",
            br#"{"x":[{"a":1,"a":2}]}"#,
            b"{} {}",
            b"{x:1}",
            br#"{"x":"\ud800"}"#,
            b"{\"x\":NaN}",
        ] {
            assert_eq!(
                decode_strict_json::<Value>(invalid),
                Err(StrictJsonError::InvalidJson)
            );
        }
        assert_eq!(
            decode_strict_json::<Value>(br#"{"x":[true,null,{"a":1}]}"#).unwrap()["x"][2]["a"],
            1
        );
    }

    #[test]
    fn depth_and_nodes_are_bounded_independently_of_frame_bytes() {
        let deep = format!(
            "{}0{}",
            "[".repeat(REMOTE_JSON_MAX_DEPTH + 1),
            "]".repeat(REMOTE_JSON_MAX_DEPTH + 1)
        );
        assert_eq!(
            decode_strict_json::<Value>(deep.as_bytes()),
            Err(StrictJsonError::InvalidJson)
        );
        let many = format!("[{}0]", "0,".repeat(REMOTE_JSON_MAX_NODES));
        assert!(many.len() < REMOTE_CONTROL_MAX_FRAME_BYTES);
        assert_eq!(
            decode_strict_json::<Value>(many.as_bytes()),
            Err(StrictJsonError::InvalidJson)
        );
        assert_eq!(
            decode_strict_json::<Value>(&vec![b' '; REMOTE_CONTROL_MAX_FRAME_BYTES + 1]),
            Err(StrictJsonError::FrameTooLarge)
        );
    }
}

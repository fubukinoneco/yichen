use super::*;
use serde::{Deserializer, Serializer};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BoundSinkDestination {
    pub root: RootBinding,
    pub parent: BoundEntry,
    pub target: Option<BoundEntry>,
    pub expected_target_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SinkDestination {
    BoundRoot(BoundSinkDestination),
    NativeOwnerSelectedDestination(selected_destination::SelectedDestination),
}
impl SinkDestination {
    pub(super) fn bound(&self) -> Result<&BoundSinkDestination, FileError> {
        match self {
            Self::BoundRoot(value) => Ok(value),
            Self::NativeOwnerSelectedDestination(_) => Err(FileError::Denied),
        }
    }
    pub(super) fn root_id(&self) -> Option<&str> {
        match self {
            Self::BoundRoot(value) => Some(&value.root.root_id),
            Self::NativeOwnerSelectedDestination(_) => None,
        }
    }
    pub(super) fn selected(&self) -> Option<&selected_destination::SelectedDestination> {
        match self {
            Self::BoundRoot(_) => None,
            Self::NativeOwnerSelectedDestination(value) => Some(value),
        }
    }
}

// Bound destinations keep the exact old flat JSON. No root is synthesized for
// a selected destination, and a hybrid/missing-proof object is never accepted.
impl Serialize for SinkDestination {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::BoundRoot(value) => value.serialize(serializer),
            Self::NativeOwnerSelectedDestination(value) => {
                #[derive(Serialize)]
                struct Selected<'a> { selected_destination: &'a selected_destination::SelectedDestination }
                Selected { selected_destination: value }.serialize(serializer)
            }
        }
    }
}
impl<'de> Deserialize<'de> for SinkDestination {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get("selected_destination").is_some() {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Selected { selected_destination: selected_destination::SelectedDestination }
            let selected: Selected = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
            selected.selected_destination.validate().map_err(serde::de::Error::custom)?;
            Ok(Self::NativeOwnerSelectedDestination(selected.selected_destination))
        } else {
            serde_json::from_value(value).map(Self::BoundRoot).map_err(serde::de::Error::custom)
        }
    }
}

#[cfg(test)]
#[path = "sink_destination_tests.rs"]
mod tests;

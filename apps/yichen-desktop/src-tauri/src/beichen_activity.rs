use serde::Deserialize;
use yichen_contracts::{BeichenActivitySnapshot, BeichenChannelActivity};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityPayload {
    revision: u64,
    channels: Vec<BeichenChannelActivity>,
}

#[derive(Default)]
pub(crate) struct ActivityCache {
    owner_id: String,
    stream_id: String,
    snapshot: Option<BeichenActivitySnapshot>,
}

impl ActivityCache {
    pub(crate) fn configure(&mut self, owner_id: &str, stream_id: &str) {
        self.owner_id = owner_id.to_owned();
        self.stream_id = stream_id.to_owned();
        self.snapshot = None;
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn publish(
        &mut self,
        stream_id: &str,
        value: serde_json::Value,
        now: u64,
    ) -> Result<bool, &'static str> {
        if self.stream_id != stream_id || self.owner_id.is_empty() {
            return Err("beichen.activity_scope_mismatch");
        }
        let payload: ActivityPayload =
            serde_json::from_value(value).map_err(|_| "beichen.activity_invalid")?;
        let snapshot = BeichenActivitySnapshot {
            owner_id: self.owner_id.clone(),
            workspace_id: "host-private".to_owned(),
            stream_id: self.stream_id.clone(),
            revision: payload.revision,
            updated_at_unix_ms: now,
            channels: payload.channels,
        };
        snapshot
            .validate()
            .map_err(|_| "beichen.activity_invalid")?;
        if self
            .snapshot
            .as_ref()
            .is_some_and(|prior| prior.revision >= snapshot.revision)
        {
            return Ok(false);
        }
        self.snapshot = Some(snapshot);
        Ok(true)
    }

    pub(crate) fn snapshot(
        &self,
        owner_id: &str,
        workspace_id: &str,
    ) -> Option<BeichenActivitySnapshot> {
        if self.owner_id != owner_id {
            return None;
        }
        self.snapshot.clone().map(|mut snapshot| {
            snapshot.workspace_id = workspace_id.to_owned();
            snapshot
        })
    }

    pub(crate) fn stream_for(&self, owner_id: &str) -> Option<String> {
        (self.owner_id == owner_id && !self.stream_id.is_empty()).then(|| self.stream_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_cache_fences_owner_stream_and_order_without_content() {
        let mut cache = ActivityCache::default();
        cache.configure("owner", "worker1");
        let payload =
            serde_json::json!({"revision":2,"channels":[{"channel":"qq","phase":"thinking"}]});
        assert!(cache.publish("worker1", payload.clone(), 100).unwrap());
        assert!(!cache.publish("worker1", payload.clone(), 200).unwrap());
        assert!(cache.snapshot("guest", "personal").is_none());
        assert_eq!(
            cache
                .snapshot("owner", "personal")
                .unwrap()
                .updated_at_unix_ms,
            100
        );
        cache.configure("owner", "worker2");
        assert!(cache.publish("worker1", payload, 300).is_err());
        assert!(cache.snapshot("owner", "personal").is_none());
        assert!(
            cache
                .publish(
                    "worker2",
                    serde_json::json!({"revision":1,"channels":[],"text":"private"}),
                    300
                )
                .is_err()
        );
        assert!(
            cache
                .publish(
                    "worker2",
                    serde_json::json!({"revision":1,"channels":[]}),
                    300
                )
                .unwrap()
        );
        cache.clear();
        assert!(cache.snapshot("owner", "personal").is_none());
    }
}

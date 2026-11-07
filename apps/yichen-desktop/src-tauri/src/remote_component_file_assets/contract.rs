use serde::Deserialize;
use yichen_contracts::UnifiedTransferIdentity;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentAssetReferenceRequest {
    pub(crate) contract_version: u32,
    pub(crate) instance_id: String,
    pub(crate) asset_id: String,
    pub(crate) transfer_identity: UnifiedTransferIdentity,
}

impl ComponentAssetReferenceRequest {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.contract_version != 1
            || !valid_identifier(&self.instance_id)
            || !valid_identifier(&self.asset_id)
            || self.transfer_identity.validate().is_err()
        {
            return Err("component.file_asset_request_invalid");
        }
        Ok(())
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preparation_accepts_only_an_original_transfer_identity_and_asset() {
        let request = json!({
            "contract_version": 1,
            "instance_id": "instance-1",
            "asset_id": "input-1",
            "transfer_identity": {
                "protocol_version": 1,
                "source_id": "host-1",
                "transfer_id": "transfer-1",
                "idempotency_key": "operation-1"
            }
        });
        serde_json::from_value::<ComponentAssetReferenceRequest>(request.clone())
            .unwrap()
            .validate()
            .unwrap();
        for (key, value) in [
            ("owner", json!("owner-1")),
            ("member_id", json!("member-1")),
            ("source_path", json!("I:\\chosen.txt")),
            ("bytes", json!([1, 2, 3])),
        ] {
            let mut forged = request.clone();
            forged[key] = value;
            assert!(serde_json::from_value::<ComponentAssetReferenceRequest>(forged).is_err());
        }
        let mut invalid = request;
        invalid["asset_id"] = json!("../not-an-asset");
        assert!(serde_json::from_value::<ComponentAssetReferenceRequest>(invalid)
            .unwrap()
            .validate()
            .is_err());
    }
}

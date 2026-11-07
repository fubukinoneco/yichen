use super::*;
use crate::native_files::media_port::{CanonicalFileMediaRequest, capture_file_media};
use yichen_contracts::{MediaSourceFingerprintRequest, MediaSourceOpenRequest, MediaSourceReleaseRequest};

impl ToolPortState {
    fn begin_media(&self, call_id: &str, args: &Value) -> Result<ToolOperation<'_>, ClientError> {
        let mut intents = self.intents.try_lock().map_err(|_| "remote.control_busy")?;
        let intent = if let Some(intent) = intents.get(call_id) {
            if intent.method != "canonicalFileMediaOpen" || intent.args != *args {
                return Err("remote.idempotency_conflict".into());
            }
            Arc::clone(intent)
        } else {
            if intents.len() >= MAX_OPERATION_INTENTS {
                retire_complete_userdata(&mut intents);
            }
            if intents.len() >= MAX_OPERATION_INTENTS {
                return Err("remote.control_busy".into());
            }
            let intent = Arc::new(ToolIntent {
                method: "canonicalFileMediaOpen".into(),
                args: args.clone(),
                invocation: OnceLock::new(),
                userdata: Mutex::new(None),
                media: Mutex::new(None),
                inflight: AtomicBool::new(false),
                uncertain: AtomicBool::new(false),
                terminal_error: AtomicU8::new(0),
            });
            intents.insert(call_id.to_owned(), Arc::clone(&intent));
            intent
        };
        if intent.inflight.swap(true, Ordering::AcqRel) {
            return Err("component.port_request_pending".into());
        }
        Ok(ToolOperation { owner: self, request_id: call_id.to_owned(), intent })
    }
}

pub(in crate::component_projection) fn execute_media(
    port: &Arc<PortLease>,
    method: &str,
    args: &Value,
    work: &mut Option<NativeWork>,
    config: crate::native_files::NativeFileConfig,
) -> Result<Value, ClientError> {
    if !port.is_current() {
        return Err("remote.request_context_changed".into());
    }
    let result = match method {
        "localMediaOpen" => {
            let request: MediaSourceOpenRequest = decode(args)?;
            serialize(port.media_sources.open(port.clone(), &port.file_assets, request))
        }
        "localMediaRelease" => {
            let request: MediaSourceReleaseRequest = decode(args)?;
            serialize(port.media_sources.release(port.clone(), request,
                work.as_ref().ok_or("remote.control_busy")?))
        }
        "localMediaFingerprint" => {
            let request: MediaSourceFingerprintRequest = decode(args)?;
            serialize(port.media_sources.fingerprint(port.clone(), request,
                work.as_ref().ok_or("remote.control_busy")?))
        }
        "canonicalFileMediaOpen" => {
            let request: CanonicalFileMediaRequest = decode(args)?;
            validate_call_id(&request.call_id)?;
            let operation = port.tool_state.begin_media(&request.call_id, args)?;
            // This lock is per original call, not the port's intent registry.
            // Keep the capture after every outcome, including unknown delivery.
            let mut captured = operation.intent.media.try_lock().map_err(|_| "remote.control_busy")?;
            let explicit_resume = captured.is_some();
            if captured.is_none() {
                *captured = Some(capture_file_media(port, request,
                    work.as_ref().ok_or("remote.control_busy")?)?);
            }
            let result = serialize(port.media_sources.open_canonical(port.clone(),
                captured.as_ref().ok_or("media_source.reference_invalid")?,
                work.take().ok_or("remote.control_busy")?, config, explicit_resume));
            if result.is_err() {
                operation.intent.uncertain.store(true, Ordering::Release);
            }
            result
        }
        _ => Err("component.tool_unsupported".into()),
    };
    if !port.locally_live() {
        let _ = port.media_sources.cleanup_retired(work.as_ref());
    }
    result
}

fn serialize(value: Result<impl Serialize, ClientError>) -> Result<Value, ClientError> {
    serde_json::to_value(value?).map_err(|_| "media_source.response_invalid".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_capture_uses_the_original_bounded_intent_and_never_recaptures_changed_args() {
        let owner = ToolPortState::default();
        let args = json!({"call_id":"original","entry_ref":"one"});
        let original = owner.begin_media("original", &args).unwrap();
        assert!(original.intent.media.lock().unwrap().is_none());
        assert!(owner.begin_media("original", &args).is_err());
        let retained = original.intent.clone();
        original.intent.uncertain.store(true, Ordering::Release);
        drop(original);
        let resumed = owner.begin_media("original", &args).unwrap();
        assert!(Arc::ptr_eq(&retained, &resumed.intent));
        drop(resumed);
        assert!(owner.begin_media("original", &json!({"call_id":"original","entry_ref":"two"})).is_err());
        for index in 1..MAX_OPERATION_INTENTS {
            drop(owner.begin_media(&format!("call-{index}"), &json!({"index":index})).unwrap());
        }
        assert!(owner.begin_media("overflow", &json!({})).is_err());
        assert_eq!(owner.intents.lock().unwrap().len(), MAX_OPERATION_INTENTS);
    }
}

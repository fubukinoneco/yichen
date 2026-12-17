use std::sync::Arc;

use serde_json::{Value, json};
use yichen_resource::content_catalogue::WORKSHEET_OPERATION;

use crate::auth::DesktopIdentityState;
use crate::module_llm_workbench::ModuleWorkbenchDeclaration;
use crate::private_tool_host::PrivateToolBinding;
use crate::private_tool_runtime::readonly_input::{
    NativeReadonlyInputGrant, NativeReadonlyInputLimits, NativeReadonlyInputListPage,
    NativeReadonlyInputOperationKind, NativeReadonlyInputSource, NativeReadonlyInputTextPage,
};

use super::{DENIED, INVALID};

const PACKAGE: &str = "system.resource_manager.content";
const WORKER: &str = "system.resource_manager.content_worksheet";
const RESOURCE: &str = "resource.content.worksheet";
const HOST_OPERATION: &str = "llm.workbench.tool_packages.call";
const RESULT_BYTES: u64 = 60 * 1024;
const CAPTURE_BYTES: u64 = 240 * 1024;
const TIMEOUT: u64 = 15_000;

pub(super) fn declaration(
    module: &str,
    version: &str,
    reference: &str,
    slices: &[&str],
    task: &str,
) -> Result<ModuleWorkbenchDeclaration, &'static str> {
    ModuleWorkbenchDeclaration::new(module, version, reference, slices, &[task], Some(json!({
        "schema_version":"1.0",
        "packages":[{"package_id":PACKAGE,"package_version":1,
            "tools":[{
                "name":WORKSHEET_OPERATION,"version":"1.0.0","handler_ref":WORKSHEET_OPERATION,
                "description":"For the selected rows of this package, read the requested catalogue branch, retrieval fields, and already observed technical specs. This tool has no file or network access.",
                "argument_schema":{"type":"object","properties":{"rows":{"type":"array","minItems":1,"maxItems":128,
                    "items":{"type":"object","properties":{"row_ref":{"type":"string","pattern":"^r[1-9][0-9]*$","maxLength":8},
                        "template":{"type":"string","minLength":1,"maxLength":128}},
                        "required":["row_ref","template"],"additionalProperties":false}}},
                    "required":["rows"],"additionalProperties":false},
                "host_operation":HOST_OPERATION,"max_calls_per_step":8,"timeout_ms":TIMEOUT,
                "max_result_bytes":RESULT_BYTES,"required_capabilities":[],"exposure_scope":"resource.content_index",
                "activation_instruction":"Select only row_ref values present in this Task and use catalogue terms as suggestions, not evidence."
            }],
            "reservations":[{"handler_ref":WORKSHEET_OPERATION,"reservation":{
                "wall_time_ms":TIMEOUT,"active_time_ms":TIMEOUT,"tool_cost_units":1,
                "model_projection_bytes":RESULT_BYTES,"step_working_set_bytes":1024 * 1024
            }}]
        }]
    })))?.with_readonly_input_worker(WORKER)
}

pub(super) struct Worksheet(Value);

impl Worksheet {
    pub(super) fn capture(material: &Value) -> Result<Self, &'static str> {
        let rows = material["rows"].as_array().ok_or(INVALID)?.iter().map(|row| {
            let local = row["local"].as_array().into_iter().flatten()
                .filter(|cell| matches!(cell["id"].as_str(), Some("extent" | "file_extension" | "kind")))
                .collect::<Vec<_>>();
            json!({"row_ref":row["row_ref"], "local":local, "media":row["local_evidence"]["media"]})
        }).collect::<Vec<_>>();
        let value = json!({"field_table_revision":material["field_table_revision"],
            "rows": rows, "templates": material["templates"], "terms":material["terms"],
            "formats": material["formats"], "subject_choices":material["subject_choices"],
            "source_hints":material["source_hints"],"common":material["common"]});
        if serde_json::to_vec(&value).map_err(|_| INVALID)?.len() as u64 > CAPTURE_BYTES {
            return Err("resource.content_index.worksheet_too_large");
        }
        Ok(Self(value))
    }

    pub(super) fn grant(
        self: Arc<Self>,
        bindings: &[PrivateToolBinding],
    ) -> Result<NativeReadonlyInputGrant, &'static str> {
        let [binding] = bindings else {
            return Err(DENIED);
        };
        if binding.package_id != PACKAGE
            || binding.package_version != 1
            || binding.handler_ref != WORKSHEET_OPERATION
            || binding.host_operation != HOST_OPERATION
            || binding.max_result_bytes != RESULT_BYTES
        {
            return Err(DENIED);
        }
        NativeReadonlyInputGrant::new(
            RESOURCE,
            self,
            vec![(
                binding.clone(),
                vec![NativeReadonlyInputOperationKind::Describe],
            )],
            NativeReadonlyInputLimits {
                max_list_items: 1,
                max_text_page_bytes: 1,
                max_json_result_bytes: CAPTURE_BYTES,
            },
        )
    }
}

impl NativeReadonlyInputSource for Worksheet {
    fn describe(&self, _identity: &DesktopIdentityState) -> Result<Value, &'static str> {
        Ok(self.0.clone())
    }
    fn list(
        &self,
        _identity: &DesktopIdentityState,
        _offset: u64,
        _limit: u32,
    ) -> Result<NativeReadonlyInputListPage, &'static str> {
        Err(DENIED)
    }
    fn read_text_page(
        &self,
        _identity: &DesktopIdentityState,
        _entry_ref: &str,
        _offset: u64,
        _limit: u32,
    ) -> Result<NativeReadonlyInputTextPage, &'static str> {
        Err(DENIED)
    }
}

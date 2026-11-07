use std::path::Path;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, SystemResourceSaveResult,
    SystemSaveFileCommandRequest,
};
use yichen_files::resource_save::{ResourceDataRoot, ResourceSaveError};

pub struct DesktopResourceSaveState(Result<ResourceDataRoot, ResourceSaveError>);

impl DesktopResourceSaveState {
    pub fn initialize(installation_root: &Path) -> Self {
        Self(ResourceDataRoot::initialize(installation_root))
    }

    pub(crate) fn is_available(&self) -> bool {
        self.0.is_ok()
    }

    pub fn save(
        &self,
        request: CommandEnvelope<SystemSaveFileCommandRequest>,
        person_id: &str,
    ) -> Result<CommandResponseEnvelope<SystemResourceSaveResult>, &'static str> {
        request
            .validate()
            .map_err(|_| "desktop.invalid_command_envelope")?;
        if request.command != "system_file_picker.save_resource_file" {
            return Err("desktop.invalid_command_name");
        }
        request
            .payload
            .validate()
            .map_err(|_| "file_picker.save_file_request_invalid")?;
        let root = self
            .0
            .as_ref()
            .map_err(|_| "file_picker.resource_directory_unavailable")?;
        let producer = request
            .payload
            .component_scope
            .as_ref()
            .map_or("workspace", |scope| scope.component_id.as_str());
        let result = root
            .save(person_id, producer, &request.payload.file)
            .map_err(|error| match error {
                ResourceSaveError::Invalid => "file_picker.resource_target_invalid",
                ResourceSaveError::Unavailable => "file_picker.resource_directory_unavailable",
                ResourceSaveError::Conflict => "file_picker.resource_file_conflict",
                ResourceSaveError::EffectUncertain => "file_picker.resource_save_effect_uncertain",
            })?;
        result
            .file
            .validate()
            .map_err(|_| "file_picker.save_file_result_invalid")?;
        let trace = request
            .trace
            .child(crate::ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }
}

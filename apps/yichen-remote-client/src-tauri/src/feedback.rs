use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use crate::RemoteClient;

impl RemoteClient {
    /// Only the native save picker supplies this path; the renderer cannot choose one.
    pub fn export_feedback_to_selected_file(&self, selected: &Path) -> Result<(), &'static str> {
        let _work = self.admit()?;
        let bytes = serde_json::to_vec_pretty(&self.core.diagnostics.package()?)
            .map_err(|_| "client.diagnostics_unavailable")?;
        if bytes.len() > 65_536 { return Err("client.diagnostics_unavailable"); }
        let mut file = OpenOptions::new().write(true).create_new(true).open(selected)
            .map_err(|_| "client.feedback_save_failed")?;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| "client.feedback_save_failed")
    }
}

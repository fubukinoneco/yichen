use super::*;

impl NativeDirectory {
    /// One layer, after host private-name filtering. Each item retains the
    /// original bound open and posterior same-handle metadata proof.
    pub fn metadata_batch(
        &self,
        names: &[OsString],
    ) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError> {
        if names.len() > 256 {
            return Err(NativeError::LimitExceeded);
        }
        if self.is_browse_read_only() {
            return self.with_browse_read(|scope| scope.metadata_batch(names));
        }
        Ok(names.iter().map(|name| self.metadata(name)).collect())
    }
}

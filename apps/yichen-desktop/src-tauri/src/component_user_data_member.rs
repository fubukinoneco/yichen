use std::sync::TryLockError;

use super::*;
use crate::component_member_data_scope::MemberComponentDataScope;

impl DesktopComponentUserDataState {
    pub(crate) fn list_member(
        &self,
        scope: &MemberComponentDataScope,
        relative_path: &str,
    ) -> Result<ComponentUserDataListResult, &'static str> {
        relative_segments(relative_path, true)?;
        let _operation = self.operation.try_lock().map_err(member_lock_error)?;
        let root = scope.user_data_root(&self.identities_root, false)?;
        list_from_root(root.as_deref(), relative_path)
    }

    pub(crate) fn read_member(
        &self,
        scope: &MemberComponentDataScope,
        relative_path: &str,
    ) -> Result<ComponentUserDataReadResult, &'static str> {
        relative_segments(relative_path, false)?;
        let _operation = self.operation.try_lock().map_err(member_lock_error)?;
        let root = scope.user_data_root(&self.identities_root, false)?;
        read_from_root(root.as_deref(), relative_path)
    }

    pub(crate) fn atomic_replace_member(
        &self,
        scope: &MemberComponentDataScope,
        relative_path: &str,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("component.user_data_file_too_large");
        }
        relative_segments(relative_path, false)?;
        let _operation = self.operation.try_lock().map_err(member_lock_error)?;
        let root = scope
            .user_data_root(&self.identities_root, true)?
            .ok_or("component.member_data_write_failed")?;
        atomic_replace_in_root(&root, relative_path, bytes)
    }

    pub(crate) fn delete_member(
        &self,
        scope: &MemberComponentDataScope,
        relative_path: &str,
    ) -> Result<(), &'static str> {
        relative_segments(relative_path, false)?;
        let _operation = self.operation.try_lock().map_err(member_lock_error)?;
        let root = scope.user_data_root(&self.identities_root, false)?;
        delete_from_root(root.as_deref(), relative_path)
    }
}

fn member_lock_error<T>(error: TryLockError<T>) -> &'static str {
    match error {
        TryLockError::WouldBlock => "component.user_data_busy",
        TryLockError::Poisoned(_) => "component.user_data_state_unavailable",
    }
}

#[cfg(test)]
#[path = "component_user_data_member_tests.rs"]
mod tests;

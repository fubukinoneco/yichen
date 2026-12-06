use super::*;

fn descriptor_text(file: &File) -> Result<String, NativeError> {
    let information = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut descriptor = null_mut();
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: retained READ_CONTROL handle, bounded information flags and
    // initialized outputs; the returned descriptor has one LocalFree owner.
    let error = unsafe { GetSecurityInfo(file.as_raw_handle(), SE_FILE_OBJECT, information,
        null_mut(), null_mut(), null_mut(), null_mut(), &mut descriptor) };
    let descriptor = LocalAllocation(descriptor);
    if error != NO_ERROR { return Err(network_profile::required_identity_error(error)); }
    if descriptor.0.is_null() { return Err(NativeError::Unavailable); }
    let mut text = null_mut();
    let mut length = 0;
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: live server descriptor and owned string/length outputs. Windows
    // serializes every requested ACE field without application normalization.
    let converted = unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor.0,
        SDDL_REVISION_1, information, &mut text, &mut length) };
    let text = LocalAllocation(text.cast());
    if converted == 0 { return Err(network_profile::required_identity_error(unsafe { GetLastError() })); }
    if text.0.is_null() || length == 0 || length > 262_144 { return Err(NativeError::Unavailable); }
    // SAFETY: API-reported bounded WCHAR allocation, including its terminator.
    let raw = unsafe { std::slice::from_raw_parts(text.0.cast::<u16>(), length as usize) };
    let end = raw.iter().position(|part| *part == 0).ok_or(NativeError::Unavailable)?;
    String::from_utf16(&raw[..end]).map_err(|_| NativeError::Unavailable)
}

impl NativeDirectory {
    /// Diagnostic-only complete OWNER/GROUP/DACL text of this retained entity
    /// or one no-follow relative child. No body, ACL write or path API is used.
    pub fn diagnostic_security_descriptor(&self, name: Option<&OsStr>) -> Result<String, NativeError> {
        self.require_strict()?;
        let named = name.map(|name| nt_open_with_access(Some(self.handle()?), &existing_name(name)?,
            FILE_OPEN, false, FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())).transpose()?;
        let file = named.as_ref().unwrap_or(self.strict_file()?);
        let before = snapshot_with_provider(file, self.0.scheme, &self.0.provider)?;
        let text = descriptor_text(file)?;
        if snapshot_with_provider(file, self.0.scheme, &self.0.provider)? != before {
            return Err(NativeError::VersionConflict);
        }
        Ok(text)
    }
}

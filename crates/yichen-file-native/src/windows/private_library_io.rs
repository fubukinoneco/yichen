use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Created,
    ReadyForReclaim,
    Unresolved,
    Finished,
}

struct DirectoryProof {
    directory: NativeDirectory,
    identity: ObjectIdentity,
    creation_time: i64,
}

/// One newly created private library target. No path getter, ordinary file IO,
/// or serialization is provided. Only a trusted local library worker may use
/// its generated path while the real data/ancestor witnesses remain alive.
pub struct NativePrivateLibraryTarget {
    writer: Option<File>,
    witness: Option<File>,
    parent: NativePrivateDirectory,
    name: String,
    original: ObjectSnapshot,
    ancestors: Vec<DirectoryProof>,
    nt_path: Vec<u16>,
    max_bytes: u64,
    phase: Phase,
    worker_completed: bool,
}

impl NativePrivateDirectory {
    pub fn create_private_library_target(
        &self,
        name: &str,
        max_bytes: u64,
    ) -> Result<NativePrivateLibraryTarget, NativeError> {
        self.0.require_strict()?;
        validate_new_name(name)?;
        if max_bytes == 0 || max_bytes > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        verify_private(self.0.strict_file()?)?;
        if self.0.identity_scheme() != WindowsIdentityScheme::WindowsFileId128 {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        local_nt_path(self.0.strict_file()?)?;
        let ancestors = capture_ancestors(&self.0)?;
        let writer = open_library_file(&self.0, name, OpenKind::CreateWriter)?;
        // A successful create followed by failed proof can leave a private
        // remnant. The operation owner must retain its creation reservation.
        let proof = (|| {
            let original = snapshot(&writer)?;
            if original.directory || original.length != 0 {
                return Err(NativeError::UnsafeObject);
            }
            verify_private(&writer)?;
            let witness = open_library_file(&self.0, name, OpenKind::MetadataWitness)?;
            if snapshot(&witness)?.identity != original.identity {
                return Err(NativeError::VersionConflict);
            }
            let nt_path = local_nt_path(&writer)?;
            verify_ancestors(&ancestors)?;
            Ok((original, witness, nt_path))
        })()
        .map_err(|_| NativeError::EffectUncertain)?;
        Ok(NativePrivateLibraryTarget {
            writer: Some(writer),
            witness: Some(proof.1),
            parent: NativePrivateDirectory(self.0.clone()),
            name: name.into(),
            original: proof.0,
            ancestors,
            nt_path: proof.2,
            max_bytes,
            phase: Phase::Created,
            worker_completed: false,
        })
    }
}

impl NativePrivateLibraryTarget {
    pub fn original_identity(&self) -> ObjectIdentity {
        self.original.identity
    }

    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        if self.phase == Phase::Finished {
            return Err(NativeError::Conflict);
        }
        self.check_witness()
    }

    /// Exactly one trusted worker invocation. A failure never reclassifies a
    /// partially written file as a new empty target. Return DTOs must not expose
    /// this path; the worker must close all library connections before returning.
    pub fn with_library_writer(
        &mut self,
        worker: impl FnOnce(&Path) -> Result<(), NativeError>,
    ) -> Result<(), NativeError> {
        self.parent.0.require_strict()?;
        if self.phase != Phase::Created || self.writer.is_none() {
            return Err(NativeError::Conflict);
        }
        self.phase = Phase::Unresolved;
        self.check_witness()?;
        let mut raw: Vec<u16> = r"\\?\GLOBALROOT".encode_utf16().collect();
        raw.extend(&self.nt_path);
        let path = PathBuf::from(OsString::from_wide(&raw));
        worker(&path)?;
        self.check_witness()?;
        self.worker_completed = true;
        self.phase = Phase::ReadyForReclaim;
        Ok(())
    }

    /// A reported library close is not proof. A new real handle must exclude
    /// live readers/writers, match the original entity/birth and fit the budget.
    /// Failures retain this target for the original operation's recovery/cleanup.
    pub fn try_finish_into_staging(&mut self) -> Result<PrivateStagingFile, NativeError> {
        self.parent.0.require_strict()?;
        if !self.worker_completed || self.phase == Phase::Finished {
            return Err(NativeError::EffectUncertain);
        }
        self.phase = Phase::Unresolved;
        self.check_witness()?;
        self.writer.take();
        let file = self.reclaim(true)?;
        file.sync_all().map_err(io_error)?;
        self.check_file(&file)?;
        let stage = PrivateStagingFile::from_owned_library(
            NativeFile {
                file,
                _parent: self.parent.0.clone(),
                movable: true,
                private_stage: Some(self.name.clone().into()),
                read_only: false,
            },
            self.original,
            self.max_bytes,
        )?;
        self.witness.take();
        self.phase = Phase::Finished;
        Ok(stage)
    }

    /// Retire only the expected original entity through a verified held handle.
    /// A moved original/same-name replacement stays unresolved and is not deleted.
    pub fn try_remove_owned(&mut self) -> Result<(), NativeError> {
        self.parent.0.require_strict()?;
        if self.phase == Phase::Finished {
            return Err(NativeError::Conflict);
        }
        self.phase = Phase::Unresolved;
        verify_ancestors(&self.ancestors)?;
        self.writer.take();
        let file = self.reclaim(false)?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the strict fixed handle has DELETE and its actual original
        // identity/birth were checked. No effect is performed on a pathname.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(NativeError::EffectUncertain);
        }
        self.witness.take();
        self.phase = Phase::Finished;
        Ok(())
    }

    fn reclaim(&self, enforce_budget: bool) -> Result<File, NativeError> {
        verify_ancestors(&self.ancestors)?;
        let held = snapshot(self.witness.as_ref().ok_or(NativeError::Conflict)?)?;
        if held.identity != self.original.identity
            || held.creation_time != self.original.creation_time
        {
            return Err(NativeError::VersionConflict);
        }
        verify_private(self.parent.0.strict_file()?)?;
        let file = open_library_file(&self.parent.0, &self.name, OpenKind::Reclaim)?;
        if enforce_budget {
            self.check_file(&file)?;
        } else {
            self.check_exact_file(&file)?;
        }
        Ok(file)
    }

    fn check_witness(&self) -> Result<ObjectSnapshot, NativeError> {
        verify_ancestors(&self.ancestors)?;
        self.check_file(self.witness.as_ref().ok_or(NativeError::Conflict)?)
    }

    fn check_file(&self, file: &File) -> Result<ObjectSnapshot, NativeError> {
        let actual = self.check_exact_file(file)?;
        if actual.length > self.max_bytes {
            return Err(NativeError::LimitExceeded);
        }
        Ok(actual)
    }

    fn check_exact_file(&self, file: &File) -> Result<ObjectSnapshot, NativeError> {
        let actual = snapshot(file)?;
        if actual.identity != self.original.identity
            || actual.creation_time != self.original.creation_time
        {
            return Err(NativeError::VersionConflict);
        }
        if actual.directory {
            return Err(NativeError::UnsafeObject);
        }
        verify_private(file)?;
        if local_nt_path(file)? != self.nt_path {
            return Err(NativeError::VersionConflict);
        }
        Ok(actual)
    }
}

fn capture_ancestors(directory: &NativeDirectory) -> Result<Vec<DirectoryProof>, NativeError> {
    let mut next = Some(directory.clone());
    let mut proofs = Vec::new();
    while let Some(directory) = next {
        if proofs.len() == 512 {
            return Err(NativeError::LimitExceeded);
        }
        let actual = directory.snapshot()?;
        next = directory.0._parent.clone();
        proofs.push(DirectoryProof {
            directory,
            identity: actual.identity,
            creation_time: actual.creation_time,
        });
    }
    Ok(proofs)
}

fn verify_ancestors(proofs: &[DirectoryProof]) -> Result<(), NativeError> {
    for proof in proofs {
        let actual = proof.directory.snapshot()?;
        if !actual.directory
            || actual.identity != proof.identity
            || actual.creation_time != proof.creation_time
        {
            return Err(NativeError::VersionConflict);
        }
    }
    Ok(())
}

fn local_nt_path(file: &File) -> Result<Vec<u16>, NativeError> {
    let mut raw = vec![0u16; 32768];
    // SAFETY: live fixed handle and initialized bounded writable UTF-16 buffer.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            raw.as_mut_ptr(),
            raw.len() as u32,
            FILE_NAME_OPENED | VOLUME_NAME_NT,
        )
    } as usize;
    if length == 0 || length >= raw.len() {
        return Err(NativeError::Unavailable);
    }
    raw.truncate(length);
    let prefix: Vec<_> = r"\Device\HarddiskVolume".encode_utf16().collect();
    let tail = raw
        .strip_prefix(prefix.as_slice())
        .ok_or(NativeError::Unavailable)?;
    let separator = tail
        .iter()
        .position(|value| *value == b'\\' as u16)
        .ok_or(NativeError::Unavailable)?;
    if separator == 0
        || !tail[..separator]
            .iter()
            .all(|value| (b'0' as u16..=b'9' as u16).contains(value))
        || tail.len() == separator + 1
    {
        return Err(NativeError::Unavailable);
    }
    Ok(raw)
}

enum OpenKind {
    CreateWriter,
    MetadataWitness,
    Reclaim,
}

fn open_library_file(
    parent: &NativeDirectory,
    name: &str,
    kind: OpenKind,
) -> Result<File, NativeError> {
    parent.require_strict()?;
    validate_new_name(name)?;
    let mut raw: Vec<_> = name.encode_utf16().collect();
    let mut unicode = UNICODE_STRING {
        Length: (raw.len() * 2) as u16,
        MaximumLength: (raw.len() * 2) as u16,
        Buffer: raw.as_mut_ptr(),
    };
    let create = matches!(kind, OpenKind::CreateWriter);
    let descriptor = if create {
        Some(owner_only_descriptor()?)
    } else {
        None
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.handle()?,
        ObjectName: &mut unicode,
        Attributes: OBJ_DONT_REPARSE,
        SecurityDescriptor: descriptor.as_ref().map_or(null(), |value| value.0.cast()),
        SecurityQualityOfService: null_mut(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    let access = FILE_READ_ATTRIBUTES
        | READ_CONTROL
        | SYNCHRONIZE
        | match kind {
            OpenKind::CreateWriter => FILE_READ_DATA | FILE_WRITE_DATA,
            OpenKind::MetadataWitness => 0,
            OpenKind::Reclaim => FILE_READ_DATA | FILE_WRITE_DATA | DELETE,
        };
    let sharing = if matches!(kind, OpenKind::Reclaim) {
        0
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    };
    // SAFETY: one validated relative filename and live retained native parent;
    // all inputs stay alive for synchronous no-reparse NtCreateFile.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            sharing,
            if create { FILE_CREATE } else { FILE_OPEN },
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    let io_status = unsafe { io.Anonymous.Status };
    if status < 0 || status == STATUS_PENDING || io_status < 0 {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(handle);
            }
        }
        return Err(match status {
            STATUS_OBJECT_NAME_COLLISION | STATUS_SHARING_VIOLATION => NativeError::Conflict,
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => NativeError::NotFound,
            STATUS_ACCESS_DENIED => NativeError::AccessDenied,
            STATUS_REPARSE_POINT_ENCOUNTERED | STATUS_REPARSE_POINT_NOT_RESOLVED => {
                NativeError::UnsafeObject
            }
            _ => NativeError::Unavailable,
        });
    }
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(NativeError::Unavailable);
    }
    // SAFETY: successful synchronous call returned this uniquely owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

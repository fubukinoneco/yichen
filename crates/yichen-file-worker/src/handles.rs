use crate::{
    host::{NativeWorker, ReadView, Reply},
    protocol::{Cap, Command, Header, Kind, Value},
    wire,
};
use std::{
    ffi::{OsStr, OsString},
    sync::Arc,
};
use yichen_file_native::{
    NativeEntry, NativeError, ObjectIdentity, ObjectSnapshot, WindowsIdentityScheme, OBSERVED_LIST_PAGE_LIMIT,
    WindowsRootContinuityEvidence,
};

mod recycle_purge;
pub use recycle_purge::RemotePurgeCursor;
mod move_file_streams;
mod move_directory;
mod available_space;
mod new_file_publication;
pub use move_file_streams::{RemoteMoveFilePublicationReady, RemoteMoveFileSource, RemoteMoveFileStage};

struct Held {
    worker: Arc<NativeWorker>,
    cap: Cap,
    scheme: WindowsIdentityScheme,
}
impl Drop for Held {
    fn drop(&mut self) {
        self.worker.release(&self.cap);
    }
}
#[derive(Clone)]
pub struct RemoteDirectory {
    held: Arc<Held>,
    view: Option<ReadView>,
    browse_read_only: bool,
}
pub struct RemoteDisplayCursor {
    held: Arc<Held>,
    view: ReadView,
}
pub struct RemoteMemberNameSnapshot {
    held: Arc<Held>,
    view: ReadView,
    viewed: bool,
}
pub struct RemotePrivateDirectory {
    held: Arc<Held>,
}
pub struct RemoteFile {
    held: Arc<Held>,
}
pub struct RemoteOwnedStaging {
    held: Arc<Held>,
}
pub struct RemoteOverwrite {
    held: Arc<Held>,
}

fn opened(
    worker: Arc<NativeWorker>,
    mut response: Reply,
    kind: Kind,
) -> Result<Arc<Held>, NativeError> {
    let (cap, scheme) = match &response.frame.header {
        Header::Reply {
            result: Ok(Value::Opened { cap, scheme }),
            ..
        } if cap.kind == kind => (cap.clone(), (*scheme).into()),
        _ => return Err(NativeError::Unavailable),
    };
    let held = Arc::new(Held {
        worker,
        cap,
        scheme,
    });
    response.claim_opened();
    Ok(held)
}
fn snapshot(reply: Reply) -> Result<ObjectSnapshot, NativeError> {
    match &reply.frame.header {
        Header::Reply {
            result: Ok(Value::Snapshot { snapshot }),
            ..
        } => Ok((*snapshot).into()),
        _ => Err(NativeError::Unavailable),
    }
}
fn unit(reply: Reply) -> Result<(), NativeError> {
    match &reply.frame.header {
        Header::Reply {
            result: Ok(Value::Unit),
            ..
        } => Ok(()),
        _ => Err(NativeError::EffectUncertain),
    }
}

impl RemoteDirectory {
    pub(crate) fn from_response(
        worker: Arc<NativeWorker>,
        response: Reply,
        view: Option<ReadView>,
    ) -> Result<Self, NativeError> {
        Ok(Self {
            held: opened(worker, response, Kind::Directory)?,
            browse_read_only: view.is_some(),
            view,
        })
    }
    fn call(&self, command: Command) -> Result<Reply, NativeError> {
        self.held
            .worker
            .call(command, Vec::new(), self.view.as_ref())
    }
    fn effect(&self, command: Command) -> Result<Reply, NativeError> {
        self.require_strict()?;
        self.held.worker.call(command, Vec::new(), None)
    }
    pub fn is_browse_read_only(&self) -> bool {
        self.browse_read_only
    }
    pub(crate) fn require_strict(&self) -> Result<(), NativeError> {
        if self.browse_read_only { Err(NativeError::AccessDenied) } else { Ok(()) }
    }
    pub fn identity_scheme(&self) -> WindowsIdentityScheme {
        self.held.scheme
    }
    pub fn with_read_view(&self, next: &ReadView) -> Result<Self, NativeError> {
        if !self.browse_read_only { return Err(NativeError::AccessDenied); }
        let previous = self.view.as_ref().ok_or(NativeError::Unavailable)?;
        self.held.worker.validate_directory_read_view(&self.held.cap, previous, next)?;
        Ok(Self { held: self.held.clone(), view: Some(next.clone()), browse_read_only: true })
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.call(Command::Snapshot {
            cap: self.held.cap.clone(),
        })?)
    }
    pub fn continuity_evidence(&self) -> Result<WindowsRootContinuityEvidence, NativeError> {
        let reply = self.call(Command::Continuity {
            cap: self.held.cap.clone(),
        })?;
        match &reply.frame.header {
            Header::Reply {
                result: Ok(Value::Continuity { evidence }),
                ..
            } if evidence.validate(self.held.scheme) => Ok(evidence.clone().into()),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn open_directory(&self, name: &OsStr) -> Result<Self, NativeError> {
        Self::from_response(
            self.held.worker.clone(),
            self.call(Command::OpenDirectory {
                cap: self.held.cap.clone(),
                name: wire::wide(name),
            })?,
            self.view.clone(),
        )
    }
    pub fn open_file(&self, name: &OsStr, movable: bool) -> Result<RemoteFile, NativeError> {
        self.require_strict()?;
        Ok(RemoteFile {
            held: opened(
                self.held.worker.clone(),
                self.call(Command::OpenFile {
                    cap: self.held.cap.clone(),
                    name: wire::wide(name),
                    movable,
                })?,
                Kind::File,
            )?,
        })
    }
    pub fn rename_child_directory(&self, name: &OsStr, expected: ObjectSnapshot,
        new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.effect(Command::RenameDirectory { cap: self.held.cap.clone(),
            name: wire::wide(name), expected: expected.into(), new_name: new_name.into() })?)
    }
    pub fn move_child_directory(&self, name: &OsStr, expected: ObjectSnapshot,
        parent: &Self, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        snapshot(self.effect(Command::MoveDirectory { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), name: wire::wide(name),
            expected: expected.into(), new_name: new_name.into() })?)
    }
    pub fn list_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<OsString>, bool), NativeError> {
        let reply = self.call(Command::List {
            cap: self.held.cap.clone(),
            skip,
            limit,
        })?;
        match &reply.frame.header {
            Header::Reply {
                result: Ok(Value::Names { names, more }),
                ..
            } => Ok((names.iter().map(|v| wire::os(v)).collect(), *more)),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn open_display_cursor(&self) -> Result<RemoteDisplayCursor, NativeError> {
        if !self.browse_read_only { return Err(NativeError::AccessDenied); }
        let view = self.view.clone().ok_or(NativeError::AccessDenied)?;
        let held = opened(self.held.worker.clone(), self.call(Command::OpenDisplayCursor {
            cap: self.held.cap.clone() })?, Kind::DisplayCursor)?;
        Ok(RemoteDisplayCursor { held, view })
    }
    pub fn capture_member_names(&self, start: usize) -> Result<RemoteMemberNameSnapshot, NativeError> {
        let view = self.view.clone().unwrap_or_else(|| self.held.worker.open_view());
        // For a strict directory this nonce is local to the two names-only
        // commands. It does not change the directory cap's ordinary purpose.
        let response = self.held.worker.call(Command::CaptureMemberNames {
            cap: self.held.cap.clone(), start,
        }, Vec::new(), Some(&view))?;
        let held = opened(self.held.worker.clone(), response, Kind::MemberNameSnapshot)?;
        Ok(RemoteMemberNameSnapshot { held, view, viewed: self.browse_read_only })
    }
    pub fn member_names_page(&self, snapshot: &RemoteMemberNameSnapshot, offset: usize, limit: usize)
        -> Result<Option<(Vec<OsString>, bool)>, NativeError> {
        if self.browse_read_only != snapshot.viewed || !Arc::ptr_eq(&self.held.worker, &snapshot.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        let view = self.view.as_ref().unwrap_or(&snapshot.view);
        let response = self.held.worker.call(Command::ReadMemberNames {
            cap: snapshot.held.cap.clone(), directory: self.held.cap.clone(), offset, limit,
        }, Vec::new(), Some(view))?;
        match &response.frame.header {
            Header::Reply { result: Ok(Value::Names { names, more }), .. }
                if response.frame.bytes.is_empty() && names.len() <= limit =>
                Ok(Some((names.iter().map(|name| wire::os(name)).collect(), *more))),
            Header::Reply { result: Ok(Value::MemberNamesMiss), .. } if response.frame.bytes.is_empty() => Ok(None),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn list_observed_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        if self.held.scheme != WindowsIdentityScheme::WindowsFileIndex64 {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        if limit == 0 || limit > OBSERVED_LIST_PAGE_LIMIT || skip > 1_000_000 {
            return Err(NativeError::LimitExceeded);
        }
        let reply = self.call(Command::ListObserved {
            cap: self.held.cap.clone(), skip, limit,
        })?;
        match &reply.frame.header {
            Header::Reply {
                result: Ok(Value::ObservedEntries { entries, more }),
                ..
            } if reply.frame.bytes.is_empty() && entries.len() <= limit =>
                Ok((crate::list_observed_wire::decode_entries(entries.clone())?, *more)),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn metadata_batch(
        &self,
        names: &[OsString],
    ) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError> {
        if names.len() > crate::protocol::BATCH_LIMIT {
            return Err(NativeError::LimitExceeded);
        }
        let reply = self.call(Command::Metadata {
            cap: self.held.cap.clone(),
            names: names.iter().map(|v| wire::wide(v)).collect(),
        })?;
        match &reply.frame.header {
            Header::Reply {
                result: Ok(Value::Metadata { snapshots }),
                ..
            } if snapshots.len() == names.len() => Ok(snapshots
                .iter()
                .map(|v| (*v).map(Into::into).map_err(Into::into))
                .collect()),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn metadata(&self, name: &OsStr) -> Result<ObjectSnapshot, NativeError> {
        self.metadata_batch(&[name.to_owned()])?
            .into_iter()
            .next()
            .ok_or(NativeError::Unavailable)?
    }
    pub fn create_file(&self, name: &str) -> Result<RemoteFile, NativeError> {
        Ok(RemoteFile {
            held: opened(
                self.held.worker.clone(),
                self.effect(Command::CreateFile {
                    cap: self.held.cap.clone(),
                    name: name.into(),
                })?,
                Kind::File,
            )?,
        })
    }
    pub fn create_directory(&self, name: &str) -> Result<Self, NativeError> {
        Self::from_response(
            self.held.worker.clone(),
            self.effect(Command::CreateDirectory {
                cap: self.held.cap.clone(),
                name: name.into(),
            })?,
            None,
        )
    }
    pub fn create_private_directory(
        &self,
        name: &str,
    ) -> Result<RemotePrivateDirectory, NativeError> {
        self.require_strict()?;
        Ok(RemotePrivateDirectory {
            held: opened(
                self.held.worker.clone(),
                self.effect(Command::CreatePrivate {
                    cap: self.held.cap.clone(),
                    name: name.into(),
                })?,
                Kind::PrivateDirectory,
            )?,
        })
    }
    pub fn open_private_directory(
        &self,
        name: &OsStr,
        expected: ObjectIdentity,
    ) -> Result<RemotePrivateDirectory, NativeError> {
        self.require_strict()?;
        Ok(RemotePrivateDirectory {
            held: opened(
                self.held.worker.clone(),
                self.call(Command::OpenPrivate {
                    cap: self.held.cap.clone(),
                    name: wire::wide(name),
                    expected: expected.into(),
                })?,
                Kind::PrivateDirectory,
            )?,
        })
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_read_delay(&self, delay_ms: u64) -> Result<(), NativeError> {
        self.call(Command::ProofReadDelay {
            cap: self.held.cap.clone(),
            delay_ms,
            slow: true,
        })?;
        Ok(())
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_fast_read_delay(&self, delay_ms: u64) -> Result<(), NativeError> {
        self.call(Command::ProofReadDelay {
            cap: self.held.cap.clone(),
            delay_ms,
            slow: false,
        })?;
        Ok(())
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_create_then_exit(&self, name: &str) -> Result<(), NativeError> {
        self.effect(Command::ProofCreateThenExit {
            cap: self.held.cap.clone(),
            name: name.into(),
        })?;
        Err(NativeError::EffectUncertain)
    }
}

impl RemoteDisplayCursor {
    pub fn next_page(&mut self, limit: usize) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        if limit == 0 || limit > yichen_file_native::DISPLAY_LIST_PAGE_LIMIT { return Err(NativeError::LimitExceeded); }
        let reply = self.held.worker.call(Command::NextDisplayPage { cap: self.held.cap.clone(), limit },
            Vec::new(), Some(&self.view))?;
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::DisplayEntries { entries, more }), .. }
                if reply.frame.bytes.is_empty() && entries.len() <= limit =>
                Ok((crate::list_observed_wire::decode_display_entries(entries.clone())?, *more)),
            _ => Err(NativeError::Unavailable),
        }
    }
}
impl RemotePrivateDirectory {
    pub fn restore_file(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &RemoteDirectory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) || parent.browse_read_only {
            return Err(NativeError::AccessDenied);
        }
        snapshot(self.held.worker.call(Command::RestoreFile { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), recycle_name: wire::wide(recycle_name), expected: expected.into(),
            new_name: new_name.into() }, Vec::new(), None)?)
    }

    pub fn consume_live_owned_staging(&self, name: &OsStr, file: RemoteFile,
        expected: ObjectSnapshot, max_bytes: u64) -> Result<RemoteOwnedStaging, NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &file.held.worker) || self.held.cap.root != file.held.cap.root {
            return Err(NativeError::AccessDenied);
        }
        let response = self.held.worker.call(Command::ConsumeLiveOwnedStaging { cap: self.held.cap.clone(),
            file: file.held.cap.clone(), name: wire::wide(name), expected: expected.into(), max_bytes }, Vec::new(), None)?;
        Ok(RemoteOwnedStaging { held: opened(self.held.worker.clone(), response, Kind::OwnedStaging)
            .map_err(|_| NativeError::EffectUncertain)? })
    }

    pub fn open_owned_staging(&self, name: &OsStr, expected: ObjectIdentity,
        birth: i64, max_bytes: u64) -> Result<RemoteOwnedStaging, NativeError> {
        Ok(RemoteOwnedStaging { held: opened(self.held.worker.clone(), self.held.worker.call(
            Command::OpenOwnedStaging { cap: self.held.cap.clone(), name: wire::wide(name),
                expected: expected.into(), birth, max_bytes }, Vec::new(), None)?, Kind::OwnedStaging)? })
    }
    pub fn begin_overwrite(
        &self, parent: &RemoteDirectory, stage: &RemoteFile, name: &OsStr,
        expected: ObjectSnapshot, expected_original: [u8; 32], expected_stage: ObjectSnapshot,
        expected_new: [u8; 32], backup_name: &str, max_backup_bytes: u64,
    ) -> Result<RemoteOverwrite, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker)
            || !Arc::ptr_eq(&self.held.worker, &stage.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        Ok(RemoteOverwrite { held: opened(self.held.worker.clone(), self.held.worker.call(
            Command::BeginOverwrite { cap: self.held.cap.clone(), parent: parent.held.cap.clone(),
                stage: stage.held.cap.clone(), name: wire::wide(name), expected: expected.into(),
                expected_original, expected_stage: expected_stage.into(), expected_new,
                backup_name: backup_name.into(), max_backup_bytes }, Vec::new(), None)?, Kind::Overwrite)? })
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.held.worker.call(
            Command::Snapshot {
                cap: self.held.cap.clone(),
            },
            Vec::new(),
            None,
        )?)
    }
    pub fn identity(&self) -> Result<ObjectIdentity, NativeError> {
        Ok(self.snapshot()?.identity)
    }
    pub fn create_staging(&self, name: &str) -> Result<RemoteFile, NativeError> {
        Ok(RemoteFile {
            held: opened(
                self.held.worker.clone(),
                self.held.worker.call(
                    Command::CreateStaging {
                        cap: self.held.cap.clone(),
                        name: name.into(),
                    },
                    Vec::new(),
                    None,
                )?,
                Kind::File,
            )?,
        })
    }
    pub fn open_staging(&self, name: &OsStr) -> Result<RemoteFile, NativeError> {
        Ok(RemoteFile {
            held: opened(
                self.held.worker.clone(),
                self.held.worker.call(
                    Command::OpenStaging {
                        cap: self.held.cap.clone(),
                        name: wire::wide(name),
                    },
                    Vec::new(),
                    None,
                )?,
                Kind::File,
            )?,
        })
    }
    pub fn receive(&self, file: &RemoteFile, name: &str) -> Result<ObjectSnapshot, NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &file.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        snapshot(self.held.worker.call(
            Command::Receive {
                cap: self.held.cap.clone(),
                file: file.held.cap.clone(),
                name: name.into(),
            },
            Vec::new(),
            None,
        )?)
    }
    pub fn receive_directory(&self, parent: &RemoteDirectory, name: &OsStr,
        expected: ObjectSnapshot, recycle_name: &str) -> Result<ObjectSnapshot, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) { return Err(NativeError::AccessDenied); }
        snapshot(self.held.worker.call(Command::ReceiveDirectory { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), name: wire::wide(name), expected: expected.into(),
            recycle_name: recycle_name.into() }, Vec::new(), None)?)
    }
    pub fn restore_directory(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &RemoteDirectory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) { return Err(NativeError::AccessDenied); }
        snapshot(self.held.worker.call(Command::RestoreDirectory { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), recycle_name: wire::wide(recycle_name), expected: expected.into(),
            new_name: new_name.into() }, Vec::new(), None)?)
    }
}
impl RemoteOwnedStaging {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.held.worker.call(Command::Snapshot { cap: self.held.cap.clone() },
            Vec::new(), None)?)
    }
    pub fn remove_owned(&mut self) -> Result<(), NativeError> {
        unit(self.held.worker.call(Command::RemoveOwnedStaging { cap: self.held.cap.clone() },
            Vec::new(), None)?)
    }
}
impl RemoteOverwrite {
    fn call(&self, command: Command) -> Result<Reply, NativeError> {
        self.held.worker.call(command, Vec::new(), None)
    }
    fn info_reply(reply: Reply) -> Result<yichen_file_native::OverwriteInfo, NativeError> {
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::Overwrite { info }), .. } => Ok((*info).into()),
            _ => Err(NativeError::EffectUncertain),
        }
    }
    pub fn info(&self) -> Result<yichen_file_native::OverwriteInfo, NativeError> {
        Self::info_reply(self.call(Command::OverwriteInfo { cap: self.held.cap.clone() })?)
    }
    pub fn step(&mut self, step: yichen_file_native::OverwriteStep)
        -> Result<yichen_file_native::OverwriteInfo, NativeError> {
        Self::info_reply(self.call(Command::OverwriteStep { cap: self.held.cap.clone(), step: step.into() })?)
    }
    pub fn retire_backup(&mut self) -> Result<(), NativeError> {
        unit(self.call(Command::RetireOverwriteBackup { cap: self.held.cap.clone() })?)
    }
}
impl RemoteFile {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.held.worker.call(
            Command::Snapshot {
                cap: self.held.cap.clone(),
            },
            Vec::new(),
            None,
        )?)
    }
    pub fn read_range(
        &mut self,
        expected: ObjectSnapshot,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, NativeError> {
        let mut reply = self.held.worker.call(
            Command::Read {
                cap: self.held.cap.clone(),
                expected: expected.into(),
                offset,
                length,
            },
            Vec::new(),
            None,
        )?;
        match &reply.frame.header {
            Header::Reply {
                result: Ok(Value::Bytes { length: actual }),
                ..
            } if *actual == length => Ok(std::mem::take(&mut reply.frame.bytes)),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn write_range(&mut self, offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        unit(self.held.worker.call(
            Command::Write {
                cap: self.held.cap.clone(),
                offset,
            },
            bytes.to_vec(),
            None,
        )?)
    }
    pub fn sync(&self) -> Result<(), NativeError> {
        unit(self.held.worker.call(
            Command::Sync {
                cap: self.held.cap.clone(),
            },
            Vec::new(),
            None,
        )?)
    }
    #[cfg(feature = "worker-proof")]
    pub fn proof_sync_delay(&self, delay_ms: u64) -> Result<(), NativeError> {
        unit(self.held.worker.call(
            Command::ProofSyncDelay { cap: self.held.cap.clone(), delay_ms },
            Vec::new(),
            None,
        )?)
    }
    pub fn rename_to(
        &self,
        parent: &RemoteDirectory,
        name: &str,
    ) -> Result<ObjectSnapshot, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        snapshot(self.held.worker.call(
            Command::Rename {
                cap: self.held.cap.clone(),
                parent: parent.held.cap.clone(),
                name: name.into(),
            },
            Vec::new(),
            None,
        )?)
    }
    pub fn preserve_replacement_security(&self, source: &RemoteFile) -> Result<(), NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &source.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        unit(self.held.worker.call(
            Command::PreserveSecurity {
                cap: self.held.cap.clone(),
                source_file: source.held.cap.clone(),
            },
            Vec::new(),
            None,
        )?)
    }

    pub fn publish_new_file(&self, parent: &RemoteDirectory, name: &str,
        expected_stage: ObjectSnapshot) -> Result<yichen_file_native::NewFilePublication, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) {
            return Err(NativeError::AccessDenied);
        }
        let response = self.held.worker.call(Command::PublishNewFile { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), name: name.into(), expected_stage: expected_stage.into() },
            Vec::new(), None)?;
        new_file_publication::reply(&response.frame.header, expected_stage)
    }
}

#[cfg(test)]
mod live_owned_tests {
    use super::*;
    use crate::host::{FileWorkerConfig, NativeWorkerLifecycle};
    use std::{path::PathBuf, time::{Duration, Instant}};
    use yichen_file_native::{LogicalDrive, NativeDomainOwnerLease};

    struct Stop(Option<NativeWorkerLifecycle>);
    impl Stop {
        fn stop_until(&mut self, deadline: Instant) -> Option<bool> {
            self.0.take().map(|lifecycle| {
                lifecycle.request_stop();
                let stopped = lifecycle.wait_stopped_until(deadline);
                eprintln!("owned live-cap worker wait_stopped={stopped} lifecycle={:?}", lifecycle.snapshot());
                stopped
            })
        }
    }
    impl Drop for Stop {
        fn drop(&mut self) {
            if let Some(stopped) = self.stop_until(Instant::now() + Duration::from_secs(30)) {
                assert!(stopped, "the owned fixture must observe the actual worker exit");
            }
        }
    }

    #[test]
    #[ignore = "requires the explicitly staged matching normal worker and serialized native slot"]
    fn owner_browse_caps_allow_external_moves_and_never_upgrade_through_none_view_or_targets() {
        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit normal worker"));
        assert!(executable.is_absolute());
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).unwrap();
        let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = workspace.join(".validation").join(format!("file-worker-browse-read-{nonce}"));
        std::fs::create_dir_all(&path).unwrap();
        let path = path.canonicalize().unwrap();
        assert!(path.starts_with(workspace.join(".validation")));
        let root_path = path.join("root");
        std::fs::create_dir(&root_path).unwrap();
        std::fs::create_dir(root_path.join("entered")).unwrap();
        std::fs::write(root_path.join("entered/marker.bin"), b"original entity").unwrap();
        let names: Vec<_> = (0..64).map(|index| OsString::from(format!("sibling-{index:03}.bin"))).collect();
        for name in &names { std::fs::write(root_path.join("entered").join(name), b"owned sibling").unwrap(); }
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&nonce).unwrap());
        let mut stop = None;
        let worker = NativeWorker::launch_observed(FileWorkerConfig::production(executable), lease, |lifecycle| {
            stop = Some(Stop(Some(lifecycle)));
            Ok(())
        }).unwrap();
        worker.wait_running(Duration::from_secs(5)).unwrap();
        let drive = LogicalDrive::from_path(&path).unwrap();
        let mut connected = worker.resolve_drive(drive, None).unwrap();
        assert!(!connected.network, "this fixture never touches a network source");
        connected.path = root_path.clone();
        let view = worker.open_view();
        let root = worker.open_connected(&connected, None, Some(&view)).unwrap();
        let entered = root.open_directory(OsStr::new("entered")).unwrap();
        assert!(root.is_browse_read_only() && entered.is_browse_read_only());
        #[cfg(feature = "read-diagnostics")]
        {
            let (snapshots, observed) = crate::read_diagnostics::observe_worker_reads(|| entered.metadata_batch(&names).unwrap());
            assert_eq!(snapshots.len(), names.len());
            assert!(snapshots.iter().all(Result::is_ok));
            assert_eq!(observed.ipc_requests, 1, "Metadata(N) remains one IPC, not N sibling commands");
        }
        let expected = entered.snapshot().unwrap();
        std::fs::rename(root_path.join("entered"), root_path.join("renamed")).unwrap();
        assert_eq!(entered.snapshot(), Err(NativeError::VersionConflict));
        let next = worker.open_view();
        let rebound = root.with_read_view(&next).unwrap();
        let renamed = rebound.open_directory(OsStr::new("renamed")).unwrap();
        assert_eq!(renamed.snapshot().unwrap().identity, expected.identity);
        std::fs::rename(root_path.join("renamed"), path.join("outside")).unwrap();
        std::fs::write(path.join("outside/outside-only.bin"), b"not an old-ref projection").unwrap();
        assert_eq!(renamed.list_page(0, 16), Err(NativeError::VersionConflict));
        std::fs::create_dir(root_path.join("renamed")).unwrap();
        std::fs::write(root_path.join("renamed/replacement.bin"), b"different entity").unwrap();
        assert_eq!(renamed.snapshot(), Err(NativeError::VersionConflict));
        for command in [
            Command::CreateFile { cap: root.held.cap.clone(), name: "forbidden.bin".into() },
            Command::OpenFile { cap: root.held.cap.clone(), name: wire::wide(OsStr::new("missing.bin")), movable: false },
            Command::OpenPrivate { cap: root.held.cap.clone(), name: wire::wide(OsStr::new("missing")), expected: expected.identity.into() },
        ] {
            assert!(matches!(worker.call(command, Vec::new(), None), Err(NativeError::AccessDenied)),
                "stripping Request.view never upgrades actual native read purpose");
        }
        let strict = worker.open_connected(&connected, None, None).unwrap();
        assert!(!strict.is_browse_read_only());
        let mut file = strict.create_file("strict.bin").unwrap();
        let redirect = Command::Rename { cap: file.held.cap.clone(), parent: root.held.cap.clone(), name: "redirected.bin".into() };
        assert!(matches!(worker.call(redirect, Vec::new(), None), Err(NativeError::AccessDenied)),
            "the secondary destination is checked before the original effect");
        let source = strict.create_directory("strict-source").unwrap();
        let child = source.create_directory("nested").unwrap();
        let source_snapshot = source.snapshot().unwrap();
        drop(source);
        assert_eq!(strict.rename_child_directory(OsStr::new("strict-source"), source_snapshot, "blocked"),
            Err(NativeError::Conflict), "strict live descendants retain their original sharing refusal");
        view.close();
        assert_eq!(root.snapshot(), Err(NativeError::Unavailable));
        assert!(root.with_read_view(&next).is_err(), "a closed original view is not resurrected");
        assert!(rebound.snapshot().is_ok());
        file.write_range(0, b"strict effect remains independent of display close").unwrap();
        next.close();
        assert!(!root_path.join("forbidden.bin").exists());
        assert!(!root_path.join("redirected.bin").exists());
        assert!(path.join("outside/outside-only.bin").exists());
        drop(child); drop(file); drop(strict); drop(renamed); drop(rebound);
        drop(entered); drop(root); drop(worker); drop(stop);
        eprintln!("owned browse-read worker fixture retained at {}", path.display());
    }

    #[test]
    #[ignore = "requires the explicitly prepared live-consume worker and serialized native slot"]
    fn owned_live_stage_transfer_invalidates_old_cap_without_reopening_or_granting_delete() {
        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit worker"));
        assert!(executable.is_absolute());
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).unwrap();
        let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = workspace.join(".validation").join(format!("file-worker-live-owned-{nonce}"));
        std::fs::create_dir_all(&path).unwrap();
        let path = path.canonicalize().unwrap();
        assert!(path.starts_with(workspace.join(".validation")));
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&nonce).unwrap());
        let config = FileWorkerConfig::production(executable);
        let diagnostic_executable = config.executable.clone();
        let mut stop = None;
        let worker = NativeWorker::launch_observed(config, lease, |lifecycle| {
            stop = Some(Stop(Some(lifecycle)));
            Ok(())
        }).inspect_err(|error| {
            eprintln!("owned live-cap launch failed: error={error:?} executable_is_file={} observer_reached={}",
                diagnostic_executable.is_file(), stop.is_some());
            if let Some(guard) = stop.as_mut() {
                if let Some(lifecycle) = guard.0.as_ref() {
                    eprintln!("owned live-cap launch failure lifecycle={:?}", lifecycle.snapshot());
                }
                // Preserve the launch error even if the one bounded stop observation times out.
                let _ = guard.stop_until(Instant::now() + Duration::from_secs(30));
            } else {
                eprintln!("owned live-cap launch observer not reached; no lifecycle snapshot available");
            }
        }).unwrap();
        worker.wait_running(Duration::from_secs(5)).unwrap();
        let drive = LogicalDrive::from_path(&path).expect("owned local drive");
        let mut connected = worker.resolve_drive(drive, None).inspect_err(|error| {
            let lifecycle = worker.lifecycle().snapshot();
            eprintln!("owned live-cap ResolveDrive failed: drive={} error={error:?} lifecycle={lifecycle:?}", drive.label());
            let parent_network = yichen_file_native::resolve_logical_drive(drive).map(|root| root.network);
            eprintln!("owned live-cap same-drive parent_native_network={parent_network:?}");
        }).unwrap();
        connected.path = path.clone();
        let root = worker.open_connected(&connected, None, None).unwrap();
        let private = root.create_private_directory("private").unwrap();

        for size in [0usize, 32_771] {
            let name = format!("live-{size}.body");
            let bytes: Vec<_> = (0..size).map(|index| (index % 251) as u8).collect();
            let mut file = private.create_staging(&name).unwrap();
            file.write_range(0, &bytes).unwrap();
            file.sync().unwrap();
            let expected = file.snapshot().unwrap();
            let old_cap = file.held.cap.clone();
            // A test-only alias observes the original proxy's invalidation and
            // Drop; it adds no native cap or handle and grants no delete access.
            let old_proxy = RemoteFile { held: file.held.clone() };
            let mut owned = private.consume_live_owned_staging(OsStr::new(&name), file, expected, size as u64).unwrap();
            assert_ne!(old_cap.id, owned.held.cap.id);
            assert_eq!(owned.snapshot().unwrap(), expected);
            assert_eq!(old_proxy.snapshot(), Err(NativeError::Unavailable));
            drop(old_proxy);
            assert_eq!(owned.snapshot().unwrap(), expected, "old proxy Drop cannot release the new cap");
            owned.remove_owned().unwrap();
            assert_eq!(root.open_directory(OsStr::new("private")).unwrap().metadata(OsStr::new(&name)),
                Err(NativeError::NotFound));
        }

        let plain = root.open_directory(OsStr::new("private")).unwrap();
        let ordinary = plain.create_file("ordinary.body").unwrap();
        let ordinary_snapshot = ordinary.snapshot().unwrap();
        let ordinary_proxy = RemoteFile { held: ordinary.held.clone() };
        assert!(matches!(private.consume_live_owned_staging(OsStr::new("ordinary.body"), ordinary,
            ordinary_snapshot, 0), Err(NativeError::AccessDenied)));
        assert_eq!(ordinary_proxy.snapshot().unwrap(), ordinary_snapshot, "private ACL alone is not stage provenance");

        let file = private.create_staging("stale.body").unwrap();
        let expected = file.snapshot().unwrap();
        let proxy = RemoteFile { held: file.held.clone() };
        let mut stale = expected;
        stale.change_time += 1;
        assert!(matches!(private.consume_live_owned_staging(OsStr::new("stale.body"), file, stale, 0),
            Err(NativeError::VersionConflict)));
        assert_eq!(proxy.snapshot().unwrap(), expected, "full version mismatch has zero conversion");

        let other = root.create_private_directory("other").unwrap();
        let file = private.create_staging("same-name.body").unwrap();
        let expected = file.snapshot().unwrap();
        let proxy = RemoteFile { held: file.held.clone() };
        let other_file = other.create_staging("same-name.body").unwrap();
        let other_snapshot = other_file.snapshot().unwrap();
        assert!(matches!(other.consume_live_owned_staging(OsStr::new("same-name.body"), file, expected, 0),
            Err(NativeError::VersionConflict)));
        assert_eq!(proxy.snapshot().unwrap(), expected);
        assert_eq!(other_file.snapshot().unwrap(), other_snapshot, "a same-name entity is never adopted or removed");

        let mut file = private.create_staging("bounded.body").unwrap();
        file.write_range(0, b"body").unwrap();
        let expected = file.snapshot().unwrap();
        let bounded_proxy = RemoteFile { held: file.held.clone() };
        assert!(matches!(private.consume_live_owned_staging(OsStr::new("bounded.body"), file, expected, 3),
            Err(NativeError::LimitExceeded)));
        assert_eq!(bounded_proxy.snapshot().unwrap(), expected);

        root.create_directory("other-root").unwrap();
        let mut other_connected = connected.clone();
        other_connected.path = path.join("other-root");
        let other_root = worker.open_connected(&other_connected, None, None).unwrap();
        let foreign = other_root.create_private_directory("foreign").unwrap();
        let file = private.create_staging("different-root.body").unwrap();
        let expected = file.snapshot().unwrap();
        let root_proxy = RemoteFile { held: file.held.clone() };
        assert!(matches!(foreign.consume_live_owned_staging(OsStr::new("different-root.body"), file, expected, 0),
            Err(NativeError::AccessDenied)));
        assert_eq!(root_proxy.snapshot().unwrap(), expected, "different roots are rejected before native dispatch");

        let file = private.create_staging("lost-response.body").unwrap();
        let expected = file.snapshot().unwrap();
        let original_cap = file.held.cap.clone();
        let original_command = Command::ConsumeLiveOwnedStaging { cap: private.held.cap.clone(), file: original_cap.clone(),
            name: "lost-response.body".encode_utf16().collect(), expected: expected.into(), max_bytes: 0 };
        // Discard a real completed response before claiming its new cap. This
        // is not a wire-loss timing test; it proves no old authority revives.
        drop(worker.call(original_command.clone(), Vec::new(), None).unwrap());
        assert_eq!(file.snapshot(), Err(NativeError::Unavailable));
        assert!(matches!(worker.call(original_command, Vec::new(), None), Err(NativeError::AccessDenied)));
        assert_eq!(std::fs::metadata(path.join("private").join("lost-response.body")).unwrap().len(), expected.length,
            "unknown conversion alone never deletes the original bytes");
        drop(file); drop(root_proxy); drop(foreign); drop(other_root); drop(bounded_proxy);
        drop(other_file); drop(proxy); drop(other); drop(ordinary_proxy);
        drop(plain); drop(private); drop(root); drop(worker); drop(stop);
        eprintln!("owned live-cap fixture retained at {}", path.display());
    }
}

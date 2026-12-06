use crate::wire::Snapshot;
use serde::{Deserialize, Serialize};
use yichen_file_native::{OverwriteInfo, OverwritePhase, OverwriteStep};

macro_rules! phase {
    ($name:ident, $native:ident, $($variant:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
        pub(crate) enum $name { $($variant),+ }
        impl From<$native> for $name {
            fn from(value: $native) -> Self { match value { $($native::$variant => Self::$variant),+ } }
        }
        impl From<$name> for $native {
            fn from(value: $name) -> Self { match value { $($name::$variant => Self::$variant),+ } }
        }
    };
}
phase!(Phase, OverwritePhase, BackupCopy, BackupSync, BackupVerify, Ready, Write, Eof,
    Sync, Verify, Applied, RestoreCopy, RestoreEof, RestoreSync, RestoreVerify, Restored);
phase!(Step, OverwriteStep, BackupCopy, BackupSync, BackupVerify, Write, Eof, Sync, Verify,
    StartRestore, RestoreCopy, RestoreEof, RestoreSync, RestoreVerify);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Info {
    phase: Phase,
    offset: u64,
    target: Snapshot,
    backup: Option<Snapshot>,
    write_started: bool,
}
impl From<OverwriteInfo> for Info {
    fn from(value: OverwriteInfo) -> Self {
        Self { phase: value.phase.into(), offset: value.offset, target: value.target.into(),
            backup: value.backup.map(Into::into), write_started: value.write_started }
    }
}
impl From<Info> for OverwriteInfo {
    fn from(value: Info) -> Self {
        Self { phase: value.phase.into(), offset: value.offset, target: value.target.into(),
            backup: value.backup.map(Into::into), write_started: value.write_started }
    }
}

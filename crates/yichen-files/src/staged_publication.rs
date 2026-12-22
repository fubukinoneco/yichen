//! Publication for an adjacent stage created by an authenticated host.
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewPublicationError {
    Rejected,
    EffectUncertain,
}

#[cfg(windows)]
pub use windows::{NewFileStage, NewFileTarget, PublishedNewFile};

#[cfg(windows)]
mod windows {
    use super::{NewPublicationError as Error, Path};
    use yichen_file_native::{NativeDirectory, NativeError, NativeFile, NativeStagedFileWriter, validate_new_name};

    pub struct NewFileTarget {
        parent: NativeDirectory,
        name: String,
    }

    pub struct NewFileStage {
        writer: Option<NativeStagedFileWriter>,
        name: String,
    }

    // Hold the exact published file through the caller's registration.
    pub struct PublishedNewFile { _file: NativeFile }

    impl NewFileTarget {
        pub fn bind(path: &Path) -> Result<Self, Error> {
            let parent = path.parent().ok_or(Error::Rejected)?;
            let name = path.file_name().and_then(|name| name.to_str()).ok_or(Error::Rejected)?;
            validate_new_name(name).map_err(|_| Error::Rejected)?;
            let parent = NativeDirectory::open_trusted(parent).map_err(|_| Error::Rejected)?;
            Ok(Self { parent, name: name.to_owned() })
        }

        pub fn require_vacant(&self) -> Result<(), Error> {
            match self.parent.open_file(self.name.as_ref(), false) {
                Err(NativeError::NotFound) => Ok(()),
                _ => Err(Error::Rejected),
            }
        }

        pub fn stage(&self, length: u64) -> Result<NewFileStage, Error> {
            for _ in 0..8 {
                let mut nonce = [0; 16];
                getrandom::fill(&mut nonce).map_err(|_| Error::Rejected)?;
                let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
                match self.parent.create_staged_file_writer(&format!(".yichen-new-{nonce}.partial"), length) {
                    Ok(writer) => return Ok(NewFileStage { writer: Some(writer), name: self.name.clone() }),
                    Err(NativeError::Conflict) => continue,
                    Err(NativeError::EffectUncertain) => return Err(Error::EffectUncertain),
                    Err(_) => return Err(Error::Rejected),
                }
            }
            Err(Error::Rejected)
        }
    }

    impl NewFileStage {
        pub fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), Error> {
            self.writer.as_mut().ok_or(Error::Rejected)?.write_chunk(bytes).map_err(|_| Error::Rejected)
        }

        pub fn sync(&mut self) -> Result<(), Error> {
            self.writer.as_mut().ok_or(Error::Rejected)?.sync_for_adjacent_publication().map_err(|_| Error::Rejected)
        }

        pub fn publish(mut self) -> Result<PublishedNewFile, Error> {
            self.writer.take().ok_or(Error::Rejected)?.publish_adjacent(&self.name)
                .map(|file| PublishedNewFile { _file: file })
                .map_err(|error| match error {
                    NativeError::EffectUncertain => Error::EffectUncertain,
                    _ => Error::Rejected,
                })
        }
    }

    impl Drop for NewFileStage {
        fn drop(&mut self) {
            if let Some(writer) = self.writer.take() {
                let _ = writer.discard_adjacent();
            }
        }
    }
}

#[cfg(not(windows))]
pub fn publish_adjacent_new_file(stage: &Path, target: &Path) -> Result<(), NewPublicationError> {
    use std::{fs, io};

    if !stage.is_absolute() || stage.parent() != target.parent() || stage == target {
        return Err(NewPublicationError::Rejected);
    }
    fs::hard_link(stage, target).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => NewPublicationError::Rejected,
        _ => NewPublicationError::EffectUncertain,
    })?;
    // The destination is published. Cleanup failure is not permission to retry.
    let _ = fs::remove_file(stage);
    Ok(())
}

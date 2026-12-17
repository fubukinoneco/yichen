use super::{EXPIRED, INVALID, IO, LIMITS, original_photo};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

// Match the shared converter's source limits, before allocating staging space.
pub(super) const MAX_SOURCES: usize = 64;
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BATCH_BYTES: u64 = 160 * 1024 * 1024;
const COPY_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileVersion {
    identity: (u64, u64),
    created: Option<SystemTime>,
    modified: SystemTime,
    size: u64,
}

impl FileVersion {
    fn of(file: &File) -> Result<Self, &'static str> {
        let info = file.metadata().map_err(|_| EXPIRED)?;
        if !info.is_file() {
            return Err(INVALID);
        }
        #[cfg(windows)]
        let identity = {
            let info = winapi_util::file::information(file).map_err(|_| EXPIRED)?;
            if info.file_index() == 0 {
                return Err(EXPIRED);
            }
            (info.volume_serial_number(), info.file_index())
        };
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (info.dev(), info.ino())
        };
        Ok(Self {
            identity,
            created: info.created().ok(),
            modified: info.modified().map_err(|_| IO)?,
            size: info.len(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    canonical: PathBuf,
    version: FileVersion,
}

impl Stamp {
    fn open(path: &Path) -> Result<(Self, File), &'static str> {
        let canonical = fs::canonicalize(path).map_err(|_| EXPIRED)?;
        if !canonical.metadata().map_err(|_| EXPIRED)?.is_file() {
            return Err(INVALID);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(&canonical).map_err(|_| EXPIRED)?;
        let version = FileVersion::of(&file)?;
        Ok((Self { canonical, version }, file))
    }

    fn reopen(&self, path: &Path) -> Result<File, &'static str> {
        let (actual, file) = Self::open(path).map_err(|_| EXPIRED)?;
        if actual != *self {
            return Err(EXPIRED);
        }
        Ok(file)
    }

    fn verify_handle(&self, file: &File) -> Result<(), &'static str> {
        if FileVersion::of(file).map_err(|_| EXPIRED)? != self.version {
            return Err(EXPIRED);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) struct Source {
    path: PathBuf,
    stamp: Stamp,
    sha256: [u8; 32],
}

impl Source {
    // Check the binding without rereading contents after the worker used its own copy.
    pub(super) fn verify_binding(&self) -> Result<(), &'static str> {
        self.stamp.reopen(&self.path).map(drop)
    }

    pub(super) fn photo(&self) -> Result<Vec<u8>, &'static str> {
        let mut file = self.stamp.reopen(&self.path)?;
        let bytes = original_photo::read(&mut file, self.stamp.version.size)?;
        let actual: [u8; 32] = Sha256::digest(&bytes).into();
        if actual != self.sha256 {
            return Err(EXPIRED);
        }
        self.stamp.verify_handle(&file)?;
        self.verify_binding()?;
        Ok(bytes)
    }
}

pub(super) fn stage_selection(
    stage: &Path,
    paths: &[PathBuf],
    current: impl Fn() -> Result<(), &'static str>,
) -> Result<(Vec<Source>, Vec<PathBuf>), &'static str> {
    stage_inputs(stage, paths.iter().map(|p| (p.as_path(), None)), current)
}

pub(super) fn stage_verified(
    stage: &Path,
    sources: &[Source],
    current: impl Fn() -> Result<(), &'static str>,
) -> Result<Vec<PathBuf>, &'static str> {
    let (_, copies) = stage_inputs(
        stage,
        sources.iter().map(|s| (s.path.as_path(), Some(s))),
        current,
    )?;
    Ok(copies)
}

fn stage_inputs<'a>(
    stage: &Path,
    sources: impl ExactSizeIterator<Item = (&'a Path, Option<&'a Source>)>,
    current: impl Fn() -> Result<(), &'static str>,
) -> Result<(Vec<Source>, Vec<PathBuf>), &'static str> {
    if !(1..=MAX_SOURCES).contains(&sources.len()) {
        return Err(LIMITS);
    }
    let mut remaining = MAX_BATCH_BYTES;
    let open = sources
        .map(|(path, expected)| {
            current()?;
            let (stamp, file) = match expected {
                Some(source) => (source.stamp.clone(), source.stamp.reopen(path)?),
                None => Stamp::open(path)?,
            };
            let size = stamp.version.size;
            if size > MAX_SOURCE_BYTES || size > remaining {
                return Err(LIMITS);
            }
            remaining -= size;
            Ok((path, expected, stamp, file))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // The worker opens only these private copies: a rename or rewrite after
    // verification cannot substitute unselected bytes for inspection or export.
    let mut buffer = vec![0; COPY_CHUNK_BYTES];
    open.into_iter()
        .enumerate()
        .map(|(index, (path, expected, stamp, file))| {
            let copy = stage.join(format!("input-{index:04}.bin"));
            let mut writer = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&copy)
                .map_err(|_| IO)?;
            let size = stamp.version.size;
            let mut reader = file.take(size + 1);
            let mut hasher = Sha256::new();
            let mut copied = 0;
            loop {
                current()?;
                let count = reader.read(&mut buffer).map_err(|_| EXPIRED)?;
                if count == 0 {
                    break;
                }
                copied += count as u64;
                if copied > size {
                    return Err(EXPIRED);
                }
                let bytes = &buffer[..count];
                hasher.update(bytes);
                writer.write_all(bytes).map_err(|_| IO)?;
            }
            let sha256 = hasher.finalize().into();
            if copied != size || expected.is_some_and(|source| source.sha256 != sha256) {
                return Err(EXPIRED);
            }
            stamp.verify_handle(reader.get_ref())?;
            stamp.reopen(path)?;
            Ok((
                Source {
                    path: path.to_path_buf(),
                    stamp,
                    sha256,
                },
                copy,
            ))
        })
        .collect::<Result<_, _>>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::FileTimes,
        io::{Seek, SeekFrom},
    };

    const JPEG: &[u8] = b"\xff\xd8\xff\xe1\x00\x18Exif\x00\x00original";

    fn stage(root: &Path) -> tempfile::TempDir {
        tempfile::tempdir_in(root).unwrap()
    }

    fn restore_mtime(path: &Path, modified: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
    }

    #[test]
    fn in_place_tail_rewrite_with_original_size_and_mtime_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("large.jpg");
        fs::write(&path, JPEG).unwrap();
        let size = 12 * 1024 * 1024 + 1;
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(size)
            .unwrap();
        let pick = stage(root.path());
        let (sources, _) =
            stage_selection(pick.path(), std::slice::from_ref(&path), || Ok(())).unwrap();
        let source = &sources[0];
        assert_eq!(source.photo().unwrap().len() as u64, size);
        {
            let mut file = OpenOptions::new().write(true).open(&path).unwrap();
            file.seek(SeekFrom::End(-1)).unwrap();
            file.write_all(b"!").unwrap();
        }
        restore_mtime(&path, source.stamp.version.modified);

        // An identity/metadata-only check would accept this exact same file object.
        assert_eq!(Stamp::open(&path).unwrap().0, source.stamp);
        assert_eq!(source.photo(), Err(EXPIRED));
        let save = stage(root.path());
        assert_eq!(
            stage_verified(save.path(), &sources, || Ok(())),
            Err(EXPIRED)
        );
    }

    #[test]
    fn new_file_at_same_path_is_rejected_even_with_same_bytes_and_mtime() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("chosen.jpg");
        fs::write(&path, JPEG).unwrap();
        let pick = stage(root.path());
        let (sources, _) =
            stage_selection(pick.path(), std::slice::from_ref(&path), || Ok(())).unwrap();
        let original = &sources[0].stamp.version;
        fs::rename(&path, root.path().join("original-kept.jpg")).unwrap();
        fs::write(&path, JPEG).unwrap();
        restore_mtime(&path, original.modified);
        let replacement = Stamp::open(&path).unwrap().0.version;
        assert_ne!(replacement.identity, original.identity);
        assert_eq!(
            (replacement.size, replacement.modified),
            (original.size, original.modified)
        );
        assert_eq!(sources[0].verify_binding(), Err(EXPIRED));
        let save = stage(root.path());
        assert_eq!(
            stage_verified(save.path(), &sources, || Ok(())),
            Err(EXPIRED)
        );
        assert_eq!(fs::read_dir(save.path()).unwrap().count(), 0);
    }

    #[test]
    fn worker_reads_only_verified_bytes_in_requested_order() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("\u{539f}\u{4ef6}.jpg");
        let b = root.path().join("renamed.extension");
        let second = b"\xff\xd8\xff\xe1\x00\x18Exif\x00\x00second";
        fs::write(&a, JPEG).unwrap();
        fs::write(&b, second).unwrap();
        let pick = stage(root.path());
        let (mut sources, inputs) =
            stage_selection(pick.path(), &[a.clone(), b.clone()], || Ok(())).unwrap();
        assert_eq!(fs::read(&inputs[0]).unwrap(), JPEG);
        assert_eq!(fs::read(&inputs[1]).unwrap(), second);
        assert_eq!(sources[0].photo().unwrap(), JPEG);
        sources.reverse();
        let save = stage(root.path());
        let inputs = stage_verified(save.path(), &sources, || Ok(())).unwrap();

        // Simulate a source change between verified staging and the worker opening its inputs.
        fs::write(&a, b"not the selected bytes").unwrap();
        assert_eq!(fs::read(&inputs[0]).unwrap(), second);
        assert_eq!(fs::read(&inputs[1]).unwrap(), JPEG);
        assert_eq!(sources[1].verify_binding(), Err(EXPIRED));
        assert_eq!(fs::read(&b).unwrap(), second);
    }

    #[test]
    fn byte_budgets_are_enforced_before_copying() {
        let root = tempfile::tempdir().unwrap();
        let pick = stage(root.path());
        let oversized = root.path().join("oversized.jpg");
        File::create(&oversized)
            .unwrap()
            .set_len(MAX_SOURCE_BYTES + 1)
            .unwrap();
        assert_eq!(
            stage_selection(pick.path(), &[oversized], || Ok(())).unwrap_err(),
            LIMITS
        );
        let files = (0..3)
            .map(|i| {
                let file = root.path().join(format!("{i}.jpg"));
                File::create(&file)
                    .unwrap()
                    .set_len(MAX_SOURCE_BYTES)
                    .unwrap();
                file
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stage_selection(pick.path(), &files, || Ok(())).unwrap_err(),
            LIMITS
        );
        assert_eq!(fs::read_dir(pick.path()).unwrap().count(), 0);
    }
}

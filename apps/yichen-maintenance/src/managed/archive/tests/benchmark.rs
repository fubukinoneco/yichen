use super::*;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yichen_file_native::NativeFile;

const MIB: usize = 1_048_576;
const VARIANT_BUDGET: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug)]
enum Mode {
    Legacy,
    Staged,
}

enum Writer {
    Legacy { file: NativeFile, offset: u64 },
    Staged(NativeStagedFileWriter),
}

#[derive(Default)]
struct Measurement {
    files: u64,
    bytes: u64,
    chunks: BTreeMap<usize, u64>,
    create: Duration,
    write: Duration,
    finish: Duration,
}

struct MeasuredOutput<'a> {
    writer: Writer,
    measurement: &'a RefCell<Measurement>,
    deadline: Instant,
}

fn within_budget(deadline: Instant) -> Instant {
    let now = Instant::now();
    assert!(
        now < deadline,
        "synthetic variant exceeded its observation budget"
    );
    now
}

impl EntryOutput for MeasuredOutput<'_> {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
        let start = within_budget(self.deadline);
        match &mut self.writer {
            Writer::Legacy { file, offset } => {
                file.write_range(*offset, bytes)?;
                *offset += bytes.len() as u64;
            }
            Writer::Staged(file) => file.write_chunk(bytes)?,
        }
        let elapsed = start.elapsed();
        let mut stats = self.measurement.borrow_mut();
        stats.write += elapsed;
        stats.bytes += bytes.len() as u64;
        *stats.chunks.entry(bytes.len()).or_default() += 1;
        Ok(())
    }

    fn finish(self) -> Result<(), NativeError> {
        let start = within_budget(self.deadline);
        match self.writer {
            Writer::Legacy { file, .. } => file.sync()?,
            Writer::Staged(file) => file.finish()?,
        }
        let elapsed = start.elapsed();
        let mut stats = self.measurement.borrow_mut();
        stats.finish += elapsed;
        stats.files += 1;
        Ok(())
    }
}

type Inventory = BTreeMap<String, (u64, String)>;

fn create_zip(
    path: &Path,
    method: CompressionMethod,
    small: usize,
    large: usize,
    empty: bool,
) -> Inventory {
    let mut zip = ZipWriter::new(File::create_new(path).unwrap());
    let options = SimpleFileOptions::default().compression_method(method);
    let block: Vec<_> = (0..MIB).map(|i| (i % 251) as u8).collect();
    let mut expected = Inventory::new();
    for index in 0..small {
        let name = format!("runtime/small-{index:04}.bin");
        let offset = index % 251;
        let bytes = &block[offset..offset + 4096];
        zip.start_file(&name, options).unwrap();
        zip.write_all(bytes).unwrap();
        expected.insert(name, (bytes.len() as u64, digest(bytes)));
    }
    if large != 0 {
        let name = "runtime/large.bin";
        zip.start_file(name, options).unwrap();
        let mut hash = Sha256::new();
        let mut remaining = large;
        while remaining != 0 {
            let count = remaining.min(block.len());
            zip.write_all(&block[..count]).unwrap();
            hash.update(&block[..count]);
            remaining -= count;
        }
        expected.insert(
            name.into(),
            (large as u64, format!("{:x}", hash.finalize())),
        );
    }
    if empty {
        let name = "runtime/empty.bin";
        zip.start_file(name, options).unwrap();
        expected.insert(name.into(), (0, digest(b"")));
    }
    drop(zip.finish().unwrap());
    expected
}

fn verified_inventory(path: &Path) -> Inventory {
    let inventory = tree::inventory(path, true).unwrap();
    assert_eq!(inventory.directories, ["runtime"]);
    inventory
        .files
        .into_iter()
        .map(|file| {
            let hash = crate::manifest::sha256_file(&path.join(&file.path)).unwrap();
            (file.path, (file.size_bytes, hash))
        })
        .collect()
}

#[test]
#[ignore = "bounded native I/O benchmark creates retained synthetic fixtures under .validation"]
fn bounded_zip_native_writer_comparison() {
    let validation = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
        .join(".validation");
    let validation_native = NativeDirectory::open_trusted(&validation).unwrap();
    assert!(
        validation_native
            .available_to_caller_space()
            .unwrap()
            .available_to_caller
            >= (1024 * MIB) as u64
    );
    let root_name = format!("installer-perf-{}", crate::new_session_id());
    let _retained_root = validation_native.create_directory(&root_name).unwrap();
    let root = validation.join(root_name);
    println!("fixture={}", root.display());

    let samples = [
        ("small", 2048, 0, false),
        ("large", 0, 128 * MIB, false),
        ("mixed", 128, 8 * MIB, true),
    ];
    for (method_index, (label, method)) in [
        ("stored", CompressionMethod::Stored),
        ("deflated", CompressionMethod::Deflated),
    ]
    .into_iter()
    .enumerate()
    {
        for (sample_index, (sample, small, large, empty)) in samples.into_iter().enumerate() {
            let source = root.join(format!("{label}-{sample}.zip"));
            let expected = create_zip(&source, method, small, large, empty);
            let expanded = expected.values().map(|(size, _)| size).sum();
            let archive_sha = crate::manifest::sha256_file(&source).unwrap();
            let modes = if (method_index + sample_index) % 2 == 0 {
                [Mode::Legacy, Mode::Staged]
            } else {
                [Mode::Staged, Mode::Legacy]
            };
            let mut previous_chunks = None;
            for mode in modes {
                let destination = fixture_dir(&root, &format!("{label}-{sample}-{mode:?}"));
                let measurement = RefCell::new(Measurement::default());
                let epoch_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis();
                let started = Instant::now();
                let deadline = started + VARIANT_BUDGET;
                let (archive, entries) =
                    validate_zip(&source, &destination, expanded, &archive_sha).unwrap();
                let extracting = within_budget(deadline);
                extract_entries(archive, &destination, entries, |parent, leaf, size| {
                    let start = within_budget(deadline);
                    let writer = match mode {
                        Mode::Legacy => Writer::Legacy {
                            file: parent.create_file(leaf)?,
                            offset: 0,
                        },
                        Mode::Staged => {
                            Writer::Staged(parent.create_staged_file_writer(leaf, size)?)
                        }
                    };
                    measurement.borrow_mut().create += start.elapsed();
                    Ok(MeasuredOutput {
                        writer,
                        measurement: &measurement,
                        deadline,
                    })
                })
                .unwrap();
                let finished = within_budget(deadline);
                assert_eq!(verified_inventory(&destination), expected);
                let verified = within_budget(deadline);
                let stats = measurement.into_inner();
                assert_eq!(stats.files, expected.len() as u64);
                assert_eq!(stats.bytes, expanded);
                let writes = stats.chunks.values().sum::<u64>();
                // Every successful legacy write_range syncs once. Both paths
                // sync once per completed member, including the empty member.
                let syncs = stats.files
                    + if matches!(mode, Mode::Legacy) {
                        writes
                    } else {
                        0
                    };
                println!(
                    "{label}/{sample}/{mode:?} utc_epoch_ms={epoch_ms} files={} bytes={} writes={writes} syncs={syncs} \
                     validate_ms={} extract_ms={} create_ms={} write_ms={} finish_ms={} readback_ms={} chunks={:?}",
                    stats.files,
                    stats.bytes,
                    (extracting - started).as_millis(),
                    (finished - extracting).as_millis(),
                    stats.create.as_millis(),
                    stats.write.as_millis(),
                    stats.finish.as_millis(),
                    (verified - finished).as_millis(),
                    stats.chunks
                );
                if let Some(previous) = previous_chunks.replace(stats.chunks) {
                    assert_eq!(previous_chunks.as_ref().unwrap(), &previous);
                }
            }
        }
    }
}

use super::*;
use crate::binary_io::{self, MAX_BYTES};

fn reply_body_valid(result: &Result<Value, crate::wire::Error>, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_BYTES {
        return false;
    }
    match result {
        Ok(Value::Bytes { length }) => bytes.len() == *length as usize,
        // The caller's existing codec validates schema, metadata limits and
        // the semantic digest. The reader only admits these bounded blob tags.
        Ok(Value::MoveFileMetadata { .. } | Value::MoveDirectoryMetadata { .. }) => !bytes.is_empty(),
        _ => bytes.is_empty(),
    }
}

pub(super) fn call(
    core: &Arc<Core>,
    command: Command,
    bytes: Vec<u8>,
    view: Option<&ReadView>,
) -> Result<Reply, NativeError> {
    if bytes.len() > MAX_BYTES || (command.effect() && view.is_some()) {
        return Err(NativeError::LimitExceeded);
    }
    if let Some(view) = view {
        if view.is_closed() || !Weak::ptr_eq(&view.inner.core, &Arc::downgrade(core)) {
            return Err(NativeError::Unavailable);
        }
    }
    let effect = command.effect();
    let id = core.next_request.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        return Err(NativeError::LimitExceeded);
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
    if state.process.phase != ProcessPhase::Running
        || state.lost
        || !core.desired_running.load(Ordering::Acquire)
    {
        return Err(NativeError::Unavailable);
    }
    let connection = state.connection.clone().ok_or(NativeError::Unavailable)?;
    for cap in command.primary().into_iter().chain(command.secondary()).chain(command.tertiary()) {
        if !cap.validate(&connection.generation, &core.source) {
            return Err(NativeError::Unavailable);
        }
    }
    if state.pending.len() >= 16 {
        return Err(NativeError::LimitExceeded);
    }
    state.pending.insert(
        id,
        Pending {
            effect,
            written: false,
            effect_progress: effect_progress::Watchdog::for_command(&command),
            root: command.scope(),
            view: view.map(|v| v.inner.clone()),
            reply: tx,
        },
    );
    drop(state);
    let frame = Frame {
        header: Header::Request {
            generation: connection.generation.clone(),
            source: core.source.clone(),
            id,
            view: view.map(|v| v.inner.key.clone()),
            command,
        },
        bytes,
    };
    if connection.data.try_send(frame).is_err() {
        core.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending
            .remove(&id);
        return Err(NativeError::LimitExceeded);
    }
    let _ = connection.wake.try_send(());
    let received = if effect {
        // Only a native reply or confirmed process exit can settle an effect.
        // Pipe errors merely request owned termination; the real fence stays held.
        rx.recv().map_err(|_| NativeError::EffectUncertain)?
    } else {
        match rx.recv_timeout(core.config.read_timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                core.state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pending
                    .remove(&id);
                core.control(Header::Cancel {
                    generation: connection.generation,
                    id,
                });
                return Err(NativeError::Unavailable);
            }
            Err(_) => return Err(NativeError::Unavailable),
        }
    }?;
    if let Header::Reply { counts, .. } = &received.frame.header {
        crate::read_diagnostics::record(counts.as_ref());
    }
    match &received.frame.header {
        Header::Reply {
            result: Err(error), ..
        } => Err((*error).into()),
        Header::Reply { result: Ok(_), .. } => Ok(received),
        _ => Err(if effect {
            NativeError::EffectUncertain
        } else {
            NativeError::Unavailable
        }),
    }
}

pub(super) fn start_reader(
    core: Arc<Core>,
    generation: String,
    mut stdout: std::process::ChildStdout,
) -> Result<std::thread::JoinHandle<()>, NativeError> {
    let ownership = super::thread_ownership::Ownership::acquire(&core, false)?;
    std::thread::Builder::new()
        .name("file-native-reader".into())
        .spawn(move || {
            let _ownership = ownership;
            loop {
                let frame = match binary_io::read_frame::<Header>(&mut stdout) {
                    Ok(Some(value)) => value,
                    _ => {
                        core.lost(&generation);
                        return;
                    }
                };
                match &frame.header {
                    Header::Ready {
                        version,
                        build,
                        generation: frame_generation,
                        source,
                        pid,
                    } if *version == crate::protocol::VERSION
                        && build.matches_host(core.config.require_production_build)
                        && frame_generation == &generation
                        && source == &core.source
                        && frame.bytes.is_empty() =>
                    {
                        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                        if state
                            .connection
                            .as_ref()
                            .is_none_or(|v| v.generation != generation || v.pid != *pid)
                            || state.ready
                            || state.process.phase != ProcessPhase::Starting
                            || state.lost
                            || !core.desired_running.load(Ordering::Acquire)
                        {
                            drop(state);
                            core.lost(&generation);
                            return;
                        }
                        state.ready = true;
                        state.heartbeat = Instant::now();
                        state.process.phase = ProcessPhase::Running;
                        state.process.health = ProcessHealth::Healthy;
                        core.changed.notify_all();
                    }
                    Header::Pong {
                        generation: frame_generation,
                        status,
                    } if frame_generation == &generation
                        && frame.bytes.is_empty()
                        && status.active_reads <= 2
                        && status.active_write != Some(0)
                        && status.queued_reads <= 4
                        && status.queued_writes <= 4
                        && status.retained_objects <= crate::protocol::CAP_LIMIT =>
                    {
                        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                        if state.generation.as_deref() == Some(&generation) {
                            let now = Instant::now();
                            effect_progress::observe_activity(&mut state, status.active_write, now);
                            state.execution = status.clone();
                            state.heartbeat = now;
                            if state.process.phase == ProcessPhase::Running {
                                state.process.health = ProcessHealth::Healthy;
                            }
                        }
                    }
                    Header::Reply {
                        generation: frame_generation,
                        source,
                        id,
                        result,
                        ..
                    } if frame_generation == &generation && source == &core.source => {
                        if !reply_body_valid(result, &frame.bytes) {
                            core.lost(&generation);
                            return;
                        }
                        let cap = result.as_ref().ok().and_then(|v| v.opened()).cloned();
                        let pending = {
                            let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                            if state.generation.as_deref() != Some(&generation) {
                                continue;
                            }
                            if cap.as_ref().is_some_and(|cap| {
                                !cap.validate(&generation, &core.source)
                                    || state.pending.get(id).is_some_and(|p| p.root != cap.root)
                            }) {
                                // An invalid reply never detaches the original effect waiter.
                                drop(state);
                                core.lost(&generation);
                                return;
                            }
                            state.pending.remove(id)
                        };
                        if let Some(pending) = pending {
                            if pending
                                .view
                                .as_ref()
                                .is_some_and(|v| v.closed.load(Ordering::Acquire))
                            {
                                if let Some(cap) = cap {
                                    core.release(&cap);
                                }
                                let _ = pending.reply.try_send(Err(NativeError::Unavailable));
                            } else {
                                // A receiver can time out between removing pending and
                                // sending the reply. RAII releases that orphan too.
                                let reply = Reply {
                                    frame,
                                    core: Arc::downgrade(&core),
                                    orphan: cap,
                                };
                                let _ = pending.reply.try_send(Ok(reply));
                            }
                        } else if let Some(cap) = cap {
                            core.release(&cap);
                        }
                    }
                    _ => {
                        core.lost(&generation);
                        return;
                    }
                }
            }
        })
        .map_err(|_| NativeError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_file_native::{MoveDirectoryMetadata, MoveFileMetadata, MoveFileStream,
        ObjectIdentity, ObjectSnapshot};

    fn directory_metadata() -> MoveDirectoryMetadata {
        MoveDirectoryMetadata {
            source: ObjectSnapshot {
                identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [3; 16] },
                directory: true, length: 0, creation_time: 10, last_write_time: 11,
                change_time: 12, attributes: 0x10,
            },
            last_access_time: 13,
            extended_attributes: Vec::new(),
        }
    }

    fn file_metadata() -> MoveFileMetadata {
        MoveFileMetadata {
            source: ObjectSnapshot { directory: false, length: 3, attributes: 0x80,
                ..directory_metadata().source },
            last_access_time: 13,
            streams: vec![MoveFileStream { name_utf16: Vec::new(), offset: 0, length: 3 }],
            extended_attributes: Vec::new(),
            total_bytes: 3,
        }
    }

    #[test]
    fn reply_body_contract_accepts_both_move_metadata_codecs() {
        let directory = directory_metadata();
        let (directory_bytes, directory_digest) = crate::move_directory::encode(&directory).unwrap();
        assert!(reply_body_valid(&Ok(Value::MoveDirectoryMetadata { digest: directory_digest }),
            &directory_bytes));
        assert_eq!(crate::move_directory::decode(&directory_bytes, directory_digest).unwrap(), directory);

        let file = file_metadata();
        let (file_bytes, file_digest) = crate::move_file_streams::encode_metadata(&file).unwrap();
        assert!(reply_body_valid(&Ok(Value::MoveFileMetadata { digest: file_digest }), &file_bytes));
        assert_eq!(crate::move_file_streams::decode_metadata(&file_bytes, file_digest, 3).unwrap(), file);
    }

    #[test]
    fn reply_body_contract_keeps_tag_length_and_frame_bounds() {
        let (bytes, digest) = crate::move_directory::encode(&directory_metadata()).unwrap();
        for result in [Ok(Value::Unit), Ok(Value::Snapshot { snapshot: directory_metadata().source.into() }),
            Err(crate::wire::Error::Unavailable)] {
            assert!(!reply_body_valid(&result, &bytes));
            assert!(reply_body_valid(&result, &[]));
        }
        for result in [Ok(Value::MoveDirectoryMetadata { digest }), Ok(Value::MoveFileMetadata { digest })] {
            assert!(!reply_body_valid(&result, &[]));
            assert!(!reply_body_valid(&result, &vec![0; MAX_BYTES + 1]));
        }
        assert!(reply_body_valid(&Ok(Value::Bytes { length: 0 }), &[]));
        assert!(reply_body_valid(&Ok(Value::Bytes { length: 3 }), &[0, 1, 2]));
        assert!(!reply_body_valid(&Ok(Value::Bytes { length: 2 }), &[0, 1, 2]));
        assert!(reply_body_valid(&Ok(Value::Bytes { length: MAX_BYTES as u32 }), &vec![0; MAX_BYTES]));
        assert!(!reply_body_valid(&Ok(Value::Bytes { length: (MAX_BYTES + 1) as u32 }),
            &vec![0; MAX_BYTES + 1]));
    }

    #[test]
    fn reply_body_contract_preserves_callee_digest_schema_and_object_limits() {
        let (directory_bytes, directory_digest) = crate::move_directory::encode(&directory_metadata()).unwrap();
        let mut wrong_directory_digest = directory_digest;
        wrong_directory_digest[0] ^= 1;
        assert!(reply_body_valid(&Ok(Value::MoveDirectoryMetadata { digest: wrong_directory_digest }),
            &directory_bytes));
        assert_eq!(crate::move_directory::decode(&directory_bytes, wrong_directory_digest),
            Err(NativeError::VersionConflict));

        let (file_bytes, file_digest) = crate::move_file_streams::encode_metadata(&file_metadata()).unwrap();
        let mut wrong_file_digest = file_digest;
        wrong_file_digest[0] ^= 1;
        assert!(reply_body_valid(&Ok(Value::MoveFileMetadata { digest: wrong_file_digest }), &file_bytes));
        assert_eq!(crate::move_file_streams::decode_metadata(&file_bytes, wrong_file_digest, 3),
            Err(NativeError::VersionConflict));
        assert!(reply_body_valid(&Ok(Value::MoveFileMetadata { digest: file_digest }), &file_bytes));
        assert_eq!(crate::move_file_streams::decode_metadata(&file_bytes, file_digest, 2),
            Err(NativeError::LimitExceeded));

        for (bytes, result) in [(&file_bytes, Ok(Value::MoveDirectoryMetadata { digest: directory_digest })),
            (&directory_bytes, Ok(Value::MoveFileMetadata { digest: file_digest }))] {
            assert!(reply_body_valid(&result, bytes));
        }
        assert_eq!(crate::move_directory::decode(&file_bytes, directory_digest), Err(NativeError::UnsafeObject));
        assert_eq!(crate::move_file_streams::decode_metadata(&directory_bytes, file_digest, 3),
            Err(NativeError::UnsafeObject));

        let mut directory_json: serde_json::Value = serde_json::from_slice(&directory_bytes).unwrap();
        directory_json["unexpected"] = true.into();
        let directory_json = serde_json::to_vec(&directory_json).unwrap();
        assert!(reply_body_valid(&Ok(Value::MoveDirectoryMetadata { digest: directory_digest }), &directory_json));
        assert_eq!(crate::move_directory::decode(&directory_json, directory_digest), Err(NativeError::UnsafeObject));
        let mut file_json: serde_json::Value = serde_json::from_slice(&file_bytes).unwrap();
        file_json["unexpected"] = true.into();
        let file_json = serde_json::to_vec(&file_json).unwrap();
        assert!(reply_body_valid(&Ok(Value::MoveFileMetadata { digest: file_digest }), &file_json));
        assert_eq!(crate::move_file_streams::decode_metadata(&file_json, file_digest, 3),
            Err(NativeError::UnsafeObject));
    }
}

pub(super) fn start_writer(
    core: Arc<Core>,
    generation: String,
    mut stdin: std::process::ChildStdin,
    controls: mpsc::Receiver<Header>,
    data: mpsc::Receiver<Frame<Header>>,
    wake: mpsc::Receiver<()>,
) -> Result<std::thread::JoinHandle<()>, NativeError> {
    let ownership = super::thread_ownership::Ownership::acquire(&core, false)?;
    std::thread::Builder::new()
        .name("file-native-writer".into())
        .spawn(move || {
            let _ownership = ownership;
            while wake.recv().is_ok() {
                loop {
                    while let Ok(header) = controls.try_recv() {
                        if binary_io::write_frame(&mut stdin, &Frame::control(header)).is_err() {
                            core.lost(&generation);
                            return;
                        }
                    }
                    let release = {
                        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                        if state.generation.as_deref() != Some(&generation) {
                            return;
                        }
                        let ids: Vec<_> = state.release.keys().copied().take(64).collect();
                        ids.into_iter()
                            .filter_map(|id| state.release.remove(&id))
                            .collect::<Vec<_>>()
                    };
                    let released = !release.is_empty();
                    if released
                        && binary_io::write_frame(
                            &mut stdin,
                            &Frame::control(Header::Release {
                                generation: generation.clone(),
                                caps: release,
                            }),
                        )
                        .is_err()
                    {
                        core.lost(&generation);
                        return;
                    }
                    let frame = match data.try_recv() {
                        Ok(v) => v,
                        Err(_) if released => continue,
                        Err(_) => break,
                    };
                    let Header::Request { id, .. } = &frame.header else {
                        core.lost(&generation);
                        return;
                    };
                    let send = {
                        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                        if state.generation.as_deref() != Some(&generation) || state.lost {
                            false
                        } else if let Some(pending) = state.pending.get_mut(id) {
                            pending.written = true;
                            true
                        } else {
                            false
                        }
                    };
                    if send && binary_io::write_frame(&mut stdin, &frame).is_err() {
                        core.lost(&generation);
                        return;
                    }
                }
            }
        })
        .map_err(|_| NativeError::Unavailable)
}

#[cfg(not(windows))]
compile_error!("The Yichen command sandbox requires Windows.");

#[cfg(windows)]
mod path_policy;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
mod wire;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::io::{Read, Write};
    use wire::{MAX_REQUEST_BYTES, Response, Status};

    let response = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [command] if command == "probe" => runtime::probe(),
        [command] if command == "run" => {
            let mut input = Vec::new();
            match std::io::stdin()
                .lock()
                .take((MAX_REQUEST_BYTES + 1) as u64)
                .read_to_end(&mut input)
            {
                Ok(size) if size <= MAX_REQUEST_BYTES => match wire::decode(&input) {
                    Ok(request) => runtime::run(request),
                    Err(detail) => Response::error(Status::PolicyDenied, detail),
                },
                Ok(_) => Response::error(Status::PolicyDenied, "request exceeds byte limit"),
                Err(_) => Response::error(Status::InternalError, "could not read request"),
            }
        }
        _ => Response::error(Status::PolicyDenied, "expected exactly one of probe or run"),
    };
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, &response)?;
    out.write_all(b"\n")?;
    out.flush()
}

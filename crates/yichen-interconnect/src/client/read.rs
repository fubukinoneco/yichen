use yichen_contracts::RemoteAuthenticatedSession;

use super::{ClientError, session_requires_authentication};

/// The original read-only reauthentication boundary: one retry, never mutations.
pub fn read_with_reauthentication<T>(
    mut session: impl FnMut() -> Result<RemoteAuthenticatedSession, ClientError>,
    mut invoke: impl FnMut(&RemoteAuthenticatedSession) -> Result<T, ClientError>,
    mut invalidate: impl FnMut(&RemoteAuthenticatedSession) -> Result<(), ClientError>,
) -> Result<T, ClientError> {
    for attempt in 0..2 {
        let current = session()?;
        match invoke(&current) {
            Ok(result) => return Ok(result),
            Err(error) if attempt == 0 && session_requires_authentication(error.code()) => {
                invalidate(&current)?;
            }
            Err(error) => return Err(error),
        }
    }
    Err("remote.authentication_rejected".into())
}

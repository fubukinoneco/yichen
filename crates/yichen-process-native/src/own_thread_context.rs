//! Feature-only, read-only observations of this process and the calling thread.

use serde::Serialize;
use std::mem::{offset_of, size_of, size_of_val};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_NO_TOKEN, GetLastError, HANDLE, LUID};
use windows_sys::Win32::Security::Authentication::Identity::{
    LsaFreeReturnBuffer, LsaGetLogonSessionData, SECURITY_LOGON_SESSION_DATA,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, IsTokenRestricted, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_STATISTICS, TokenElevation, TokenElevationType,
    TokenIntegrityLevel, TokenIsAppContainer, TokenSessionId, TokenStatistics,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenProcessToken,
    OpenThreadToken,
};

#[derive(Clone, Serialize)]
struct QueryError {
    api: &'static str,
    domain: &'static str,
    code: Option<i64>,
    issue: &'static str,
}

impl QueryError {
    fn win32(api: &'static str, code: u32) -> Self {
        Self {
            api,
            domain: "win32",
            code: Some(i64::from(code)),
            issue: "api_failed",
        }
    }

    fn invalid(api: &'static str, issue: &'static str) -> Self {
        Self {
            api,
            domain: "validation",
            code: None,
            issue,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Field<T> {
    Known { value: T },
    Unknown { error: QueryError },
}

impl<T> Field<T> {
    fn from_result(result: Result<T, QueryError>) -> Self {
        match result {
            Ok(value) => Self::Known { value },
            Err(error) => Self::Unknown { error },
        }
    }

    fn value(&self) -> Option<&T> {
        match self {
            Self::Known { value } => Some(value),
            Self::Unknown { .. } => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EffectiveSource {
    Thread,
    ProcessNoThreadToken,
    Unknown,
}

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ThreadTokenObservation {
    Present,
    Absent { win32_error: u32 },
    Unknown { error: QueryError },
}

fn effective_source(thread: &ThreadTokenObservation) -> EffectiveSource {
    match thread {
        ThreadTokenObservation::Present => EffectiveSource::Thread,
        ThreadTokenObservation::Absent {
            win32_error: ERROR_NO_TOKEN,
        } => EffectiveSource::ProcessNoThreadToken,
        _ => EffectiveSource::Unknown,
    }
}

// These values are never serialized or formatted, including in errors.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalLuid(u32, i32);

#[derive(Clone)]
struct Statistics {
    token_id: LocalLuid,
    authentication_id: LocalLuid,
    modified_id: LocalLuid,
    token_type: i32,
    impersonation_level: i32,
}

#[derive(Clone, Serialize)]
struct TokenObservation {
    token_type: Field<i32>,
    impersonation_level: Field<&'static str>,
    restricted: Field<bool>,
    app_container: Field<bool>,
    elevation_type: Field<i32>,
    elevated: Field<bool>,
    integrity_rid: Field<u32>,
    session_id: Field<u32>,
}

impl TokenObservation {
    fn unknown(error: QueryError) -> Self {
        Self {
            token_type: Field::from_result(Err(error.clone())),
            impersonation_level: Field::from_result(Err(error.clone())),
            restricted: Field::from_result(Err(error.clone())),
            app_container: Field::from_result(Err(error.clone())),
            elevation_type: Field::from_result(Err(error.clone())),
            elevated: Field::from_result(Err(error.clone())),
            integrity_rid: Field::from_result(Err(error.clone())),
            session_id: Field::from_result(Err(error)),
        }
    }
}

#[derive(Clone, Serialize)]
struct TokenRelation {
    token_id_equal: Field<bool>,
    authentication_id_equal: Field<bool>,
    modified_id_equal: Field<bool>,
}

fn relation(
    left: &Result<Statistics, QueryError>,
    right: &Result<Statistics, QueryError>,
) -> TokenRelation {
    let compare = |field: fn(&Statistics) -> LocalLuid| {
        Field::from_result(match (left, right) {
            (Ok(left), Ok(right)) => Ok(field(left) == field(right)),
            (Err(error), _) | (_, Err(error)) => Err(error.clone()),
        })
    };
    TokenRelation {
        token_id_equal: compare(|value| value.token_id),
        authentication_id_equal: compare(|value| value.authentication_id),
        modified_id_equal: compare(|value| value.modified_id),
    }
}

#[derive(Clone, Serialize)]
struct LogonObservation {
    logon_type: Field<u32>,
    session_id: Field<u32>,
    token_session_matches: Field<bool>,
}

impl LogonObservation {
    fn unknown(error: QueryError) -> Self {
        Self {
            logon_type: Field::from_result(Err(error.clone())),
            session_id: Field::from_result(Err(error.clone())),
            token_session_matches: Field::from_result(Err(error)),
        }
    }
}

/// Contains only allowlisted observations; local token identifiers stay private.
#[derive(Clone, Serialize)]
pub struct OwnThreadContextSample {
    process_id: u32,
    entered_thread_id: u32,
    leaving_thread_id: u32,
    same_sampling_thread: bool,
    thread_token: ThreadTokenObservation,
    effective_token_source: EffectiveSource,
    process_token: TokenObservation,
    effective_token: TokenObservation,
    effective_logon: LogonObservation,
    process_effective: TokenRelation,
    #[serde(skip)]
    process_statistics: Result<Statistics, QueryError>,
    #[serde(skip)]
    effective_statistics: Result<Statistics, QueryError>,
}

#[derive(Serialize)]
pub struct OwnThreadContextComparison {
    same_process: bool,
    same_boundary_thread: bool,
    effective_source_equal: Field<bool>,
    process_token: TokenRelation,
    effective_token: TokenRelation,
    token_identity_status: &'static str,
}

/// Compares captured identifiers in memory, returning no identifier values.
pub fn compare_own_thread_context(
    before: &OwnThreadContextSample,
    after: &OwnThreadContextSample,
) -> OwnThreadContextComparison {
    let same_process = before.process_id == after.process_id;
    let same_boundary_thread = before.same_sampling_thread
        && after.same_sampling_thread
        && before.entered_thread_id == after.entered_thread_id;
    let effective_source_equal = if before.effective_token_source == EffectiveSource::Unknown
        || after.effective_token_source == EffectiveSource::Unknown
    {
        Field::from_result(Err(QueryError::invalid("comparison", "source_unavailable")))
    } else {
        Field::Known {
            value: before.effective_token_source == after.effective_token_source,
        }
    };
    let process_token = relation(&before.process_statistics, &after.process_statistics);
    let effective_token = relation(&before.effective_statistics, &after.effective_statistics);
    let comparisons = [
        &effective_source_equal,
        &process_token.token_id_equal,
        &process_token.authentication_id_equal,
        &process_token.modified_id_equal,
        &effective_token.token_id_equal,
        &effective_token.authentication_id_equal,
        &effective_token.modified_id_equal,
    ];
    let token_identity_status = if !same_process
        || !same_boundary_thread
        || comparisons
            .iter()
            .any(|field| field.value() == Some(&false))
    {
        "changed"
    } else if comparisons.iter().any(|field| field.value().is_none()) {
        "unknown"
    } else {
        "stable"
    };
    OwnThreadContextComparison {
        same_process,
        same_boundary_thread,
        effective_source_equal,
        process_token,
        effective_token,
        token_identity_status,
    }
}

struct OwnedToken(HANDLE);

impl Drop for OwnedToken {
    fn drop(&mut self) {
        // SAFETY: only successful Open*Token handles are owned here, exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open_process_token() -> Result<OwnedToken, QueryError> {
    let mut handle = std::ptr::null_mut();
    // SAFETY: only the current process pseudo handle and TOKEN_QUERY are used.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        // SAFETY: read immediately after this API's failure, before any other call.
        return Err(QueryError::win32("open_process_token", unsafe {
            GetLastError()
        }));
    }
    if handle.is_null() {
        return Err(QueryError::invalid("open_process_token", "null_result"));
    }
    Ok(OwnedToken(handle))
}

fn open_thread_token() -> Result<Option<OwnedToken>, QueryError> {
    let mut handle = std::ptr::null_mut();
    // SAFETY: current thread only. OpenAsSelf affects the access check, not identity.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut handle) } == 0 {
        // SAFETY: preserve this API's own error before any other call.
        let code = unsafe { GetLastError() };
        return if code == ERROR_NO_TOKEN {
            Ok(None)
        } else {
            Err(QueryError::win32("open_thread_token", code))
        };
    }
    if handle.is_null() {
        return Err(QueryError::invalid("open_thread_token", "null_result"));
    }
    Ok(Some(OwnedToken(handle)))
}

fn fixed_size_valid(returned: u32, expected: usize) -> bool {
    usize::try_from(returned).ok() == Some(expected)
}

fn token_information<T: Default>(
    token: &OwnedToken,
    class: TOKEN_INFORMATION_CLASS,
    api: &'static str,
) -> Result<T, QueryError> {
    let mut value = T::default();
    let mut returned = 0;
    let bytes =
        u32::try_from(size_of::<T>()).map_err(|_| QueryError::invalid(api, "buffer_bounds"))?;
    // SAFETY: private callers pair each fixed POD type with its exact token class.
    if unsafe {
        GetTokenInformation(
            token.0,
            class,
            (&raw mut value).cast(),
            bytes,
            &mut returned,
        )
    } == 0
    {
        // SAFETY: preserve the failed GetTokenInformation error immediately.
        return Err(QueryError::win32(api, unsafe { GetLastError() }));
    }
    if !fixed_size_valid(returned, size_of::<T>()) {
        return Err(QueryError::invalid(api, "short_structure"));
    }
    Ok(value)
}

fn statistics(token: &OwnedToken) -> Result<Statistics, QueryError> {
    let value: TOKEN_STATISTICS = token_information(token, TokenStatistics, "token_statistics")?;
    let luid = |value: LUID| LocalLuid(value.LowPart, value.HighPart);
    Ok(Statistics {
        token_id: luid(value.TokenId),
        authentication_id: luid(value.AuthenticationId),
        modified_id: luid(value.ModifiedId),
        token_type: value.TokenType,
        impersonation_level: value.ImpersonationLevel,
    })
}

fn impersonation_level(statistics: &Statistics) -> Result<&'static str, QueryError> {
    match (statistics.token_type, statistics.impersonation_level) {
        (1, _) => Ok("not_applicable"),
        (2, 0) => Ok("anonymous"),
        (2, 1) => Ok("identification"),
        (2, 2) => Ok("impersonation"),
        (2, 3) => Ok("delegation"),
        _ => Err(QueryError::invalid("token_statistics", "unexpected_value")),
    }
}

fn integrity_from_bytes(buffer: &[u8], sid_offset: usize) -> Result<u32, QueryError> {
    let invalid = || QueryError::invalid("token_integrity", "buffer_bounds");
    let header_end = sid_offset.checked_add(8).ok_or_else(invalid)?;
    let header = buffer.get(sid_offset..header_end).ok_or_else(invalid)?;
    let count = usize::from(header[1]);
    if header[0] != 1 || !(1..=15).contains(&count) || header[2..8] != [0, 0, 0, 0, 0, 16] {
        return Err(QueryError::invalid("token_integrity", "unexpected_value"));
    }
    let end = header_end
        .checked_add(count.checked_mul(4).ok_or_else(invalid)?)
        .ok_or_else(invalid)?;
    let rid = buffer.get(end - 4..end).ok_or_else(invalid)?;
    Ok(u32::from_le_bytes(rid.try_into().map_err(|_| invalid())?))
}

fn integrity(token: &OwnedToken) -> Result<u32, QueryError> {
    // A bounded, aligned buffer; never size or decode an arbitrary SID externally.
    let mut buffer = [0usize; 256];
    let mut returned = 0;
    let capacity = size_of_val(&buffer);
    // SAFETY: writable aligned buffer covers capacity bytes for this token query.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            capacity as u32,
            &mut returned,
        )
    } == 0
    {
        // SAFETY: capture this query's error before any other API.
        return Err(QueryError::win32("token_integrity", unsafe {
            GetLastError()
        }));
    }
    let length = usize::try_from(returned)
        .map_err(|_| QueryError::invalid("token_integrity", "buffer_bounds"))?;
    if length < size_of::<TOKEN_MANDATORY_LABEL>() || length > capacity {
        return Err(QueryError::invalid("token_integrity", "short_structure"));
    }
    // SAFETY: validated prefix fits; unaligned read avoids relying on API alignment.
    let label = unsafe {
        buffer
            .as_ptr()
            .cast::<TOKEN_MANDATORY_LABEL>()
            .read_unaligned()
    };
    let sid_offset = (label.Label.Sid as usize)
        .checked_sub(buffer.as_ptr() as usize)
        .filter(|offset| *offset >= size_of::<TOKEN_MANDATORY_LABEL>())
        .ok_or_else(|| QueryError::invalid("token_integrity", "buffer_bounds"))?;
    // SAFETY: length is bounded by the initialized local buffer; SID bounds are checked in the parser.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), length) };
    integrity_from_bytes(bytes, sid_offset)
}

fn observe_token(token: &OwnedToken) -> (TokenObservation, Result<Statistics, QueryError>) {
    let statistics = statistics(token);
    let token_type = Field::from_result(
        statistics
            .as_ref()
            .map(|value| value.token_type)
            .map_err(Clone::clone),
    );
    let impersonation_level = Field::from_result(
        statistics
            .as_ref()
            .map_err(Clone::clone)
            .and_then(impersonation_level),
    );
    // SAFETY: a successfully opened TOKEN_QUERY handle is live. FALSE means unrestricted, not API failure.
    let restricted = Field::Known {
        value: unsafe { IsTokenRestricted(token.0) } != 0,
    };
    let app_container = Field::from_result(
        token_information::<u32>(token, TokenIsAppContainer, "token_app_container")
            .map(|value| value != 0),
    );
    let elevation_type = Field::from_result(token_information::<i32>(
        token,
        TokenElevationType,
        "token_elevation_type",
    ));
    let elevated = Field::from_result(
        token_information::<TOKEN_ELEVATION>(token, TokenElevation, "token_elevation")
            .map(|value| value.TokenIsElevated != 0),
    );
    let integrity_rid = Field::from_result(integrity(token));
    let session_id = Field::from_result(token_information::<u32>(
        token,
        TokenSessionId,
        "token_session",
    ));
    (
        TokenObservation {
            token_type,
            impersonation_level,
            restricted,
            app_container,
            elevation_type,
            elevated,
            integrity_rid,
            session_id,
        },
        statistics,
    )
}

fn logon_prefix_valid(size: u32) -> bool {
    usize::try_from(size).is_ok_and(|size| {
        size >= offset_of!(SECURITY_LOGON_SESSION_DATA, Session) + size_of::<u32>()
    })
}

fn logon_from_fixed(
    logon_type: u32,
    session_id: u32,
    token_session: &Field<u32>,
) -> LogonObservation {
    let token_session_matches = Field::from_result(match token_session {
        Field::Known { value } => Ok(*value == session_id),
        Field::Unknown { error } => Err(error.clone()),
    });
    LogonObservation {
        logon_type: Field::Known { value: logon_type },
        session_id: Field::Known { value: session_id },
        token_session_matches,
    }
}

fn effective_logon(
    statistics: &Result<Statistics, QueryError>,
    token_session: &Field<u32>,
) -> LogonObservation {
    let statistics = match statistics {
        Ok(value) => value,
        Err(error) => return LogonObservation::unknown(error.clone()),
    };
    let authentication_id = LUID {
        LowPart: statistics.authentication_id.0,
        HighPart: statistics.authentication_id.1,
    };
    let mut pointer = std::ptr::null_mut();
    // SAFETY: use only this token's captured authentication ID. No logon-session enumeration.
    let status = unsafe { LsaGetLogonSessionData(&authentication_id, &mut pointer) };
    if status != 0 {
        return LogonObservation::unknown(QueryError {
            api: "lsa_get_logon_session_data",
            domain: "ntstatus",
            code: Some(i64::from(status)),
            issue: "api_failed",
        });
    }
    if pointer.is_null() {
        return LogonObservation::unknown(QueryError::invalid(
            "lsa_get_logon_session_data",
            "null_result",
        ));
    }
    // SAFETY: successful LSA result guarantees the Size prefix, without dereferencing any strings/SID.
    let size = unsafe { std::ptr::addr_of!((*pointer).Size).read_unaligned() };
    let result = if logon_prefix_valid(size) {
        // SAFETY: Size covers just these two fixed fields. No other LSA fields are read.
        let logon_type = unsafe { std::ptr::addr_of!((*pointer).LogonType).read_unaligned() };
        // SAFETY: same validated fixed prefix as above.
        let session_id = unsafe { std::ptr::addr_of!((*pointer).Session).read_unaligned() };
        logon_from_fixed(logon_type, session_id, token_session)
    } else {
        LogonObservation::unknown(QueryError::invalid(
            "lsa_get_logon_session_data",
            "short_structure",
        ))
    };
    // SAFETY: pointer is the exact LSA-owned return buffer, released once immediately.
    let freed = unsafe { LsaFreeReturnBuffer(pointer.cast()) };
    if freed != 0 {
        return LogonObservation::unknown(QueryError {
            api: "lsa_free_return_buffer",
            domain: "ntstatus",
            code: Some(i64::from(freed)),
            issue: "api_failed",
        });
    }
    result
}

/// Synchronously samples only the calling process/thread using TOKEN_QUERY.
/// It neither accepts external identities nor changes privileges or impersonation.
pub fn sample_own_thread_context() -> OwnThreadContextSample {
    // SAFETY: these APIs have no input and expose only current process/thread IDs.
    let process_id = unsafe { GetCurrentProcessId() };
    // SAFETY: current thread only.
    let entered_thread_id = unsafe { GetCurrentThreadId() };
    let (
        thread_token,
        source,
        process_token,
        effective_token,
        process_statistics,
        effective_statistics,
        effective_logon,
    ) = {
        let process = open_process_token();
        let (process_token, process_statistics) = match &process {
            Ok(token) => observe_token(token),
            Err(error) => (TokenObservation::unknown(error.clone()), Err(error.clone())),
        };
        let thread = open_thread_token();
        let thread_token = match &thread {
            Ok(Some(_)) => ThreadTokenObservation::Present,
            Ok(None) => ThreadTokenObservation::Absent {
                win32_error: ERROR_NO_TOKEN,
            },
            Err(error) => ThreadTokenObservation::Unknown {
                error: error.clone(),
            },
        };
        let source = effective_source(&thread_token);
        let (effective_token, effective_statistics) = match source {
            EffectiveSource::Thread => match &thread {
                Ok(Some(token)) => observe_token(token),
                _ => {
                    let error = QueryError::invalid("open_thread_token", "source_unavailable");
                    (TokenObservation::unknown(error.clone()), Err(error))
                }
            },
            EffectiveSource::ProcessNoThreadToken => {
                (process_token.clone(), process_statistics.clone())
            }
            EffectiveSource::Unknown => {
                let error = thread.as_ref().err().cloned().unwrap_or_else(|| {
                    QueryError::invalid("open_thread_token", "source_unavailable")
                });
                (TokenObservation::unknown(error.clone()), Err(error))
            }
        };
        let logon = effective_logon(&effective_statistics, &effective_token.session_id);
        (
            thread_token,
            source,
            process_token,
            effective_token,
            process_statistics,
            effective_statistics,
            logon,
        )
    };
    // SAFETY: current thread only, after owned query handles were released.
    let leaving_thread_id = unsafe { GetCurrentThreadId() };
    let process_effective = relation(&process_statistics, &effective_statistics);
    OwnThreadContextSample {
        process_id,
        entered_thread_id,
        leaving_thread_id,
        same_sampling_thread: entered_thread_id == leaving_thread_id,
        thread_token,
        effective_token_source: source,
        process_token,
        effective_token,
        effective_logon,
        process_effective,
        process_statistics,
        effective_statistics,
    }
}

#[cfg(test)]
#[path = "own_thread_context_tests.rs"]
mod tests;

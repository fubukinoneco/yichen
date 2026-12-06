use std::ffi::c_void;
use std::io;
use std::mem::{MaybeUninit, offset_of, size_of};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::windows::io::{AsRawSocket, BorrowedSocket};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, TCP_TABLE_CLASS, TCP_TABLE_OWNER_PID_ALL, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

const MAX_TABLE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TABLE_ATTEMPTS: usize = 4;
const MAX_RELATED_ENDPOINTS: usize = 4096;

#[path = "tcp_table2.rs"]
mod table2;
pub use table2::{TcpTable2Observation, observe_tcp_table2_for_process_or_port};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpEndpoint {
    pub owner_pid: u32,
    pub state: u32,
    pub local_address: SocketAddr,
    pub remote_address: SocketAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpRawEndpoint {
    pub endpoint: TcpEndpoint,
    pub row_index: usize,
    pub row_offset: usize,
    pub raw_bytes: Vec<u8>,
    pub raw_dwords: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpTableApiCall {
    pub sizing_query: bool,
    pub supplied_bytes: u32,
    pub reported_bytes: u32,
    pub status: u32,
}

#[derive(Debug)]
pub struct TcpTableComparison {
    pub address_family: u32,
    pub table_class: i32,
    pub api_calls: Vec<TcpTableApiCall>,
    pub allocated_bytes: usize,
    pub returned_bytes: usize,
    pub raw_header: Vec<u8>,
    pub row_count: usize,
    pub row_bytes: usize,
    pub table_offset: usize,
    pub rows: Vec<TcpRawEndpoint>,
}

impl TcpTableComparison {
    pub fn is_owner_pid_all(&self) -> bool {
        self.table_class == TCP_TABLE_OWNER_PID_ALL
    }
}

#[derive(Debug)]
pub struct TcpDiagnosticContext {
    pub process_id: u32,
    pub thread_id: u32,
    pub pointer_width_bits: u32,
    pub is_wow64_process: Option<bool>,
    pub session_id: Option<u32>,
    pub token_elevated: Option<bool>,
    pub token_integrity_rid: Option<u32>,
    pub network_compartment_scope: Option<u32>,
    pub network_compartment_id: Option<u32>,
    pub module_paths: Vec<(String, Option<String>)>,
    pub unavailable: Vec<(String, String, Option<i32>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TcpSocketDiagnosticUnknown {
    NativeError,
    UnexpectedReturnedBytes,
    UnrecognizedTcpState,
}

impl TcpSocketDiagnosticUnknown {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeError => "native_error",
            Self::UnexpectedReturnedBytes => "unexpected_returned_bytes",
            Self::UnrecognizedTcpState => "unrecognized_tcpstate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpSocketAcceptConnObservation {
    pub api_status: i32,
    pub supplied_bytes: usize,
    pub returned_bytes: i32,
    pub raw_acceptconn: Option<i32>,
    pub listening: Option<bool>,
    pub native_error: Option<i32>,
    pub unknown: Option<TcpSocketDiagnosticUnknown>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpSocketInfoObservation {
    pub api_status: i32,
    pub version: u32,
    pub supplied_bytes: usize,
    pub returned_bytes: u32,
    pub raw_tcpstate: Option<i32>,
    pub tcpstate_name: Option<&'static str>,
    pub native_error: Option<i32>,
    pub unknown: Option<TcpSocketDiagnosticUnknown>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpSocketDiagnosticObservation {
    pub acceptconn: TcpSocketAcceptConnObservation,
    pub tcp_info: TcpSocketInfoObservation,
}

/// Read-only, socket-owned evidence. The caller retains each socket; no handle
/// or traffic leaves this boundary, and TCPSTATE is never treated as MIB state.
pub fn read_owned_tcp_socket_diagnostic(socket: BorrowedSocket<'_>) -> TcpSocketDiagnosticObservation {
    use windows_sys::Win32::Networking::WinSock::{
        SIO_TCP_INFO, SO_ACCEPTCONN, SOCKET, SOL_SOCKET, TCP_INFO_v0, WSAGetLastError, WSAIoctl,
        getsockopt,
    };

    let socket = socket.as_raw_socket() as SOCKET;
    let mut acceptconn_raw = 0_i32;
    let mut acceptconn_bytes = size_of::<i32>() as i32;
    let acceptconn_status = unsafe {
        getsockopt(
            socket,
            SOL_SOCKET,
            SO_ACCEPTCONN,
            (&mut acceptconn_raw as *mut i32).cast(),
            &mut acceptconn_bytes,
        )
    };
    let acceptconn_error = if acceptconn_status != 0 {
        Some(unsafe { WSAGetLastError() })
    } else {
        None
    };
    let acceptconn = socket_acceptconn_observation(
        acceptconn_status,
        acceptconn_error,
        acceptconn_bytes,
        acceptconn_raw,
    );

    let version = 0_u32;
    // Preserve SDK size/alignment without reading its BOOLEAN as a Rust bool.
    let mut info = MaybeUninit::<TCP_INFO_v0>::zeroed();
    let mut info_bytes = 0_u32;
    let info_status = unsafe {
        WSAIoctl(
            socket,
            SIO_TCP_INFO,
            (&version as *const u32).cast(),
            size_of::<u32>() as u32,
            info.as_mut_ptr().cast(),
            size_of::<TCP_INFO_v0>() as u32,
            &mut info_bytes,
            null_mut(),
            None,
        )
    };
    let info_error = if info_status != 0 {
        Some(unsafe { WSAGetLastError() })
    } else {
        None
    };
    let raw_tcpstate = if info_status == 0 && info_bytes as usize == size_of::<TCP_INFO_v0>() {
        unsafe {
            info.as_ptr()
                .cast::<u8>()
                .add(offset_of!(TCP_INFO_v0, State))
                .cast::<i32>()
                .read_unaligned()
        }
    } else {
        0
    };
    TcpSocketDiagnosticObservation {
        acceptconn,
        tcp_info: socket_tcp_info_observation(info_status, info_error, info_bytes, raw_tcpstate),
    }
}

fn socket_acceptconn_observation(
    api_status: i32,
    native_error: Option<i32>,
    returned_bytes: i32,
    raw_acceptconn: i32,
) -> TcpSocketAcceptConnObservation {
    let supplied_bytes = size_of::<i32>();
    let unknown = if api_status != 0 {
        Some(TcpSocketDiagnosticUnknown::NativeError)
    } else if returned_bytes != supplied_bytes as i32 {
        Some(TcpSocketDiagnosticUnknown::UnexpectedReturnedBytes)
    } else {
        None
    };
    TcpSocketAcceptConnObservation {
        api_status,
        supplied_bytes,
        returned_bytes,
        raw_acceptconn: unknown.is_none().then_some(raw_acceptconn),
        listening: unknown.is_none().then_some(raw_acceptconn != 0),
        native_error,
        unknown,
    }
}

fn socket_tcp_info_observation(
    api_status: i32,
    native_error: Option<i32>,
    returned_bytes: u32,
    raw_tcpstate: i32,
) -> TcpSocketInfoObservation {
    use windows_sys::Win32::Networking::WinSock::TCP_INFO_v0;

    let supplied_bytes = size_of::<TCP_INFO_v0>();
    let mut observation = TcpSocketInfoObservation {
        api_status,
        version: 0,
        supplied_bytes,
        returned_bytes,
        raw_tcpstate: None,
        tcpstate_name: None,
        native_error,
        unknown: None,
    };
    if api_status != 0 {
        observation.unknown = Some(TcpSocketDiagnosticUnknown::NativeError);
    } else if returned_bytes as usize != supplied_bytes {
        observation.unknown = Some(TcpSocketDiagnosticUnknown::UnexpectedReturnedBytes);
    } else {
        observation.raw_tcpstate = Some(raw_tcpstate);
        observation.tcpstate_name = tcp_socket_state_name(raw_tcpstate);
        if observation.tcpstate_name.is_none() {
            observation.unknown = Some(TcpSocketDiagnosticUnknown::UnrecognizedTcpState);
        }
    }
    observation
}

fn tcp_socket_state_name(state: i32) -> Option<&'static str> {
    use windows_sys::Win32::Networking::WinSock::{
        TCPSTATE_CLOSED, TCPSTATE_CLOSE_WAIT, TCPSTATE_CLOSING, TCPSTATE_ESTABLISHED,
        TCPSTATE_FIN_WAIT_1, TCPSTATE_FIN_WAIT_2, TCPSTATE_LAST_ACK, TCPSTATE_LISTEN, TCPSTATE_MAX,
        TCPSTATE_SYN_RCVD, TCPSTATE_SYN_SENT, TCPSTATE_TIME_WAIT,
    };

    match state {
        TCPSTATE_CLOSED => Some("TCPSTATE_CLOSED"),
        TCPSTATE_LISTEN => Some("TCPSTATE_LISTEN"),
        TCPSTATE_SYN_SENT => Some("TCPSTATE_SYN_SENT"),
        TCPSTATE_SYN_RCVD => Some("TCPSTATE_SYN_RCVD"),
        TCPSTATE_ESTABLISHED => Some("TCPSTATE_ESTABLISHED"),
        TCPSTATE_FIN_WAIT_1 => Some("TCPSTATE_FIN_WAIT_1"),
        TCPSTATE_FIN_WAIT_2 => Some("TCPSTATE_FIN_WAIT_2"),
        TCPSTATE_CLOSE_WAIT => Some("TCPSTATE_CLOSE_WAIT"),
        TCPSTATE_CLOSING => Some("TCPSTATE_CLOSING"),
        TCPSTATE_LAST_ACK => Some("TCPSTATE_LAST_ACK"),
        TCPSTATE_TIME_WAIT => Some("TCPSTATE_TIME_WAIT"),
        TCPSTATE_MAX => Some("TCPSTATE_MAX"),
        _ => None,
    }
}

/// Read-only context for the exact diagnostic process/thread. Only the
/// integrity RID leaves the token query; no SID, account or token is retained.
pub fn read_current_tcp_diagnostic_context() -> TcpDiagnosticContext {
    use windows_sys::Win32::NetworkManagement::IpHelper::GetCurrentThreadCompartmentScope;
    use windows_sys::Win32::Security::{TOKEN_QUERY, TokenIntegrityLevel, TokenSessionId};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThreadId, IsWow64Process, OpenProcessToken,
    };

    let mut context = TcpDiagnosticContext {
        process_id: std::process::id(),
        thread_id: unsafe { GetCurrentThreadId() },
        pointer_width_bits: usize::BITS,
        is_wow64_process: None,
        session_id: None,
        token_elevated: None,
        token_integrity_rid: None,
        network_compartment_scope: None,
        network_compartment_id: None,
        module_paths: Vec::new(),
        unavailable: Vec::new(),
    };
    let mut wow64 = 0;
    context.is_wow64_process = diagnostic_context_value(
        "is_wow64_process",
        if unsafe { IsWow64Process(GetCurrentProcess(), &mut wow64) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(wow64 != 0)
        },
        &mut context.unavailable,
    );
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        let error = io::Error::last_os_error();
        context.unavailable.push((
            "process_token_context".to_owned(),
            format!("{:?}", error.kind()),
            error.raw_os_error(),
        ));
    } else {
        let token = DiagnosticToken(token);
        context.session_id = diagnostic_context_value(
            "session_id",
            diagnostic_token_dword(token.0, TokenSessionId),
            &mut context.unavailable,
        );
        context.token_elevated = diagnostic_context_value(
            "token_elevated",
            diagnostic_token_elevation(token.0),
            &mut context.unavailable,
        );
        context.token_integrity_rid = diagnostic_context_value(
            "token_integrity_rid",
            diagnostic_token_info(token.0, TokenIntegrityLevel)
                .and_then(|(words, bytes)| diagnostic_integrity_rid(&words, bytes)),
            &mut context.unavailable,
        );
    }
    let mut scope = u32::MAX;
    let mut compartment = u32::MAX;
    unsafe { GetCurrentThreadCompartmentScope(&mut scope, &mut compartment) };
    if scope != u32::MAX && compartment != u32::MAX {
        context.network_compartment_scope = Some(scope);
        context.network_compartment_id = Some(compartment);
    } else {
        context.unavailable.push((
            "network_compartment".to_owned(),
            "GetCurrentThreadCompartmentScope did not populate its outputs".to_owned(),
            None,
        ));
    }
    for module in ["iphlpapi.dll", "kernel32.dll", "advapi32.dll", "ws2_32.dll"] {
        let path = diagnostic_context_value(
            module,
            diagnostic_module_path(module),
            &mut context.unavailable,
        );
        context.module_paths.push((module.to_owned(), path));
    }
    context
}

fn diagnostic_context_value<T>(
    field: &str,
    result: io::Result<T>,
    unavailable: &mut Vec<(String, String, Option<i32>)>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            unavailable.push((
                field.to_owned(),
                format!("{:?}", error.kind()),
                error.raw_os_error(),
            ));
            None
        }
    }
}

struct DiagnosticToken(windows_sys::Win32::Foundation::HANDLE);

impl Drop for DiagnosticToken {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn diagnostic_token_info(
    token: windows_sys::Win32::Foundation::HANDLE,
    class: i32,
) -> io::Result<(Vec<usize>, usize)> {
    use windows_sys::Win32::Security::GetTokenInformation;

    let mut bytes = 0_u32;
    let sized = unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut bytes) };
    let error = io::Error::last_os_error();
    if sized != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected diagnostic token size response",
        ));
    }
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(error);
    }
    if !(size_of::<u32>()..=16 * 1024).contains(&(bytes as usize)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic token size is outside its bound",
        ));
    }
    let supplied = bytes;
    let mut words = vec![0_usize; (supplied as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(token, class, words.as_mut_ptr().cast(), supplied, &mut bytes)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if bytes > supplied || bytes < size_of::<u32>() as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic token returned size is outside the supplied buffer",
        ));
    }
    Ok((words, bytes as usize))
}

fn diagnostic_token_dword(
    token: windows_sys::Win32::Foundation::HANDLE,
    class: i32,
) -> io::Result<u32> {
    let (words, _) = diagnostic_token_info(token, class)?;
    Ok(unsafe { words.as_ptr().cast::<u32>().read_unaligned() })
}

fn diagnostic_token_elevation(token: windows_sys::Win32::Foundation::HANDLE) -> io::Result<bool> {
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TokenElevation};

    // This fixed-size information class need not participate in the variable-size
    // probe protocol, which can report ERROR_BAD_LENGTH before returning its size.
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let supplied = size_of::<TOKEN_ELEVATION>() as u32;
    let mut returned = 0;
    if unsafe {
        GetTokenInformation(
            token, TokenElevation, (&mut elevation as *mut TOKEN_ELEVATION).cast(), supplied,
            &mut returned,
        )
    } == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned != supplied {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected TOKEN_ELEVATION byte count"));
    }
    Ok(elevation.TokenIsElevated != 0)
}

fn diagnostic_integrity_rid(words: &[usize], returned_bytes: usize) -> io::Result<u32> {
    use windows_sys::Win32::Security::{GetSidSubAuthority, IsValidSid, TOKEN_MANDATORY_LABEL};

    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic integrity SID is outside its returned buffer",
        )
    };
    if returned_bytes < size_of::<TOKEN_MANDATORY_LABEL>()
        || returned_bytes > std::mem::size_of_val(words)
    {
        return Err(invalid());
    }
    let label = unsafe { words.as_ptr().cast::<TOKEN_MANDATORY_LABEL>().read_unaligned() };
    let base = words.as_ptr() as usize;
    let sid = label.Label.Sid as usize;
    let sid_offset = sid.checked_sub(base).ok_or_else(invalid)?;
    if sid_offset < size_of::<TOKEN_MANDATORY_LABEL>()
        || sid_offset.checked_add(8).is_none_or(|end| end > returned_bytes)
    {
        return Err(invalid());
    }
    let count = unsafe { label.Label.Sid.cast::<u8>().add(1).read() } as usize;
    if count == 0
        || sid_offset
            .checked_add(8 + count * size_of::<u32>())
            .is_none_or(|end| end > returned_bytes)
        || unsafe { IsValidSid(label.Label.Sid) } == 0
    {
        return Err(invalid());
    }
    Ok(unsafe { GetSidSubAuthority(label.Label.Sid, count as u32 - 1).read_unaligned() })
}

fn diagnostic_module_path(module: &str) -> io::Result<String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

    let name: Vec<u16> = module.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe { GetModuleHandleW(name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut path = vec![0_u16; 32_768];
    let length = unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), path.len() as u32) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "diagnostic module path exceeded its bound",
        ));
    }
    String::from_utf16(&path[..length]).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "diagnostic module path is not UTF-16")
    })
}

/// Diagnostic-only comparison; unknown states are retained as evidence, never
/// interpreted as a listener. Run only in the existing bounded probe child.
pub fn compare_tcp_tables_for_process_or_port(
    process_id: u32,
    port: u16,
) -> io::Result<Vec<TcpTableComparison>> {
    compare_tcp_tables_with_buffer_canary(process_id, port, false, 0)
}

/// Collection-only buffer-write experiment. Prefill bytes and sorting affect
/// only the supplied API buffer/options; returned state DWORDs remain untouched.
pub fn compare_tcp_tables_with_buffer_canary(
    process_id: u32,
    port: u16,
    ordered: bool,
    initial_fill: u8,
) -> io::Result<Vec<TcpTableComparison>> {
    if process_id == 0 || port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TCP diagnostics require a nonzero process ID and port",
        ));
    }
    let mut observations = Vec::with_capacity(4);
    let mut retained_rows = 0;
    for table_class in [TCP_TABLE_OWNER_PID_ALL, TCP_TABLE_OWNER_PID_LISTENER] {
        for family in [AF_INET as u32, AF_INET6 as u32] {
            let buffer = query_table_buffer_with_fill(initial_fill, |pointer, bytes| unsafe {
                GetExtendedTcpTable(pointer, bytes, i32::from(ordered), family, table_class, 0)
            })?;
            let observation = decode_comparison(&buffer, family, table_class, process_id, port)?;
            retained_rows += observation.rows.len();
            if retained_rows > MAX_RELATED_ENDPOINTS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "TCP comparison exceeded its related-row bound",
                ));
            }
            observations.push(observation);
        }
    }
    Ok(observations)
}

fn decode_comparison(
    buffer: &TableBuffer,
    family: u32,
    table_class: TCP_TABLE_CLASS,
    process_id: u32,
    port: u16,
) -> io::Result<TcpTableComparison> {
    let (table_offset, row_bytes) = match family {
        value if value == AF_INET as u32 => (
            offset_of!(MIB_TCPTABLE_OWNER_PID, table),
            size_of::<MIB_TCPROW_OWNER_PID>(),
        ),
        value if value == AF_INET6 as u32 => (
            offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
            size_of::<MIB_TCP6ROW_OWNER_PID>(),
        ),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unsupported TCP table family",
            ));
        }
    };
    let count = checked_row_count(buffer, table_offset, row_bytes)?;
    let mut rows = Vec::new();
    for index in 0..count {
        let row_start = table_offset + index * row_bytes;
        let pointer = unsafe { buffer.words.as_ptr().cast::<u8>().add(row_start) };
        let endpoint = if family == AF_INET as u32 {
            ipv4_endpoint(unsafe { pointer.cast::<MIB_TCPROW_OWNER_PID>().read_unaligned() })
        } else {
            ipv6_endpoint(unsafe { pointer.cast::<MIB_TCP6ROW_OWNER_PID>().read_unaligned() })
        };
        if endpoint.owner_pid != process_id
            && endpoint.local_address.port() != port
            && endpoint.remote_address.port() != port
        {
            continue;
        }
        if rows.len() == MAX_RELATED_ENDPOINTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "TCP comparison exceeded its related-row bound",
            ));
        }
        let raw_dwords = (0..row_bytes / size_of::<u32>())
            .map(|offset| unsafe {
                pointer
                    .add(offset * size_of::<u32>())
                    .cast::<u32>()
                    .read_unaligned()
            })
            .collect();
        rows.push(TcpRawEndpoint {
            endpoint,
            row_index: index,
            row_offset: row_start,
            raw_bytes: (0..row_bytes)
                .map(|offset| unsafe { pointer.add(offset).read() })
                .collect(),
            raw_dwords,
        });
    }
    Ok(TcpTableComparison {
        address_family: family,
        table_class,
        api_calls: buffer.api_calls.clone(),
        allocated_bytes: buffer.words.len() * size_of::<usize>(),
        returned_bytes: buffer.returned_bytes,
        raw_header: (0..table_offset)
            .map(|offset| unsafe { buffer.words.as_ptr().cast::<u8>().add(offset).read() })
            .collect(),
        row_count: count,
        row_bytes,
        table_offset,
        rows,
    })
}

/// Reads the Windows IPv4 and IPv6 owner-PID tables once, with bounded buffer
/// growth. Only rows related to the exact process or port leave this boundary.
/// The OS call has no cancellation API; diagnostic callers must isolate it in
/// a bounded child process rather than call it on a production startup thread.
pub fn observe_tcp_endpoints_for_process_or_port(
    process_id: u32,
    port: u16,
) -> io::Result<Vec<TcpEndpoint>> {
    if process_id == 0 || port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TCP diagnostics require a nonzero process ID and port",
        ));
    }

    let mut endpoints = Vec::new();
    let ipv4 = query_table_buffer(|buffer, bytes| unsafe {
        GetExtendedTcpTable(buffer, bytes, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_ALL, 0)
    })?;
    let ipv4_offset = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
    let count = checked_row_count(&ipv4, ipv4_offset, size_of::<MIB_TCPROW_OWNER_PID>())?;
    for index in 0..count {
        // Bounds were checked against the returned byte count. These Windows
        // rows contain only integers, so every initialized bit pattern is valid.
        let row = unsafe {
            ipv4.words
                .as_ptr()
                .cast::<u8>()
                .add(ipv4_offset + index * size_of::<MIB_TCPROW_OWNER_PID>())
                .cast::<MIB_TCPROW_OWNER_PID>()
                .read_unaligned()
        };
        push_related_endpoint(&mut endpoints, ipv4_endpoint(row), process_id, port)?;
    }

    let ipv6 = query_table_buffer(|buffer, bytes| unsafe {
        GetExtendedTcpTable(
            buffer,
            bytes,
            0,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    })?;
    let ipv6_offset = offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
    let count = checked_row_count(&ipv6, ipv6_offset, size_of::<MIB_TCP6ROW_OWNER_PID>())?;
    for index in 0..count {
        let row = unsafe {
            ipv6.words
                .as_ptr()
                .cast::<u8>()
                .add(ipv6_offset + index * size_of::<MIB_TCP6ROW_OWNER_PID>())
                .cast::<MIB_TCP6ROW_OWNER_PID>()
                .read_unaligned()
        };
        push_related_endpoint(&mut endpoints, ipv6_endpoint(row), process_id, port)?;
    }
    Ok(endpoints)
}

struct TableBuffer {
    words: Vec<usize>,
    returned_bytes: usize,
    api_calls: Vec<TcpTableApiCall>,
}

fn query_table_buffer(
    query: impl FnMut(*mut c_void, &mut u32) -> u32,
) -> io::Result<TableBuffer> {
    query_table_buffer_with_fill(0, query)
}

fn query_table_buffer_with_fill(
    initial_fill: u8,
    mut query: impl FnMut(*mut c_void, &mut u32) -> u32,
) -> io::Result<TableBuffer> {
    let mut required_bytes = 0_u32;
    let status = query(null_mut(), &mut required_bytes);
    let mut api_calls = vec![TcpTableApiCall {
        sizing_query: true,
        supplied_bytes: 0,
        reported_bytes: required_bytes,
        status,
    }];
    if status != ERROR_INSUFFICIENT_BUFFER {
        return Err(api_error(status));
    }
    for _ in 0..MAX_TABLE_ATTEMPTS {
        let requested = checked_table_size(required_bytes)?;
        let initial_word = usize::from_ne_bytes([initial_fill; size_of::<usize>()]);
        let mut words = vec![initial_word; requested.div_ceil(size_of::<usize>())];
        let status = query(words.as_mut_ptr().cast(), &mut required_bytes);
        api_calls.push(TcpTableApiCall {
            sizing_query: false,
            supplied_bytes: requested as u32,
            reported_bytes: required_bytes,
            status,
        });
        if status == NO_ERROR {
            let returned_bytes = checked_table_size(required_bytes)?;
            if returned_bytes > requested {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "TCP table success exceeded the supplied buffer",
                ));
            }
            return Ok(TableBuffer {
                words,
                returned_bytes,
                api_calls,
            });
        }
        if status != ERROR_INSUFFICIENT_BUFFER {
            return Err(api_error(status));
        }
        if checked_table_size(required_bytes)? <= requested {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "TCP table insufficient-buffer response did not increase its size",
            ));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "TCP table changed beyond the finite buffer-growth budget",
    ))
}

fn checked_table_size(bytes: u32) -> io::Result<usize> {
    let bytes = bytes as usize;
    if !(size_of::<u32>()..=MAX_TABLE_BYTES).contains(&bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TCP table byte count is outside the diagnostic bound",
        ));
    }
    Ok(bytes)
}

fn checked_row_count(buffer: &TableBuffer, offset: usize, row_size: usize) -> io::Result<usize> {
    if buffer.returned_bytes < offset
        || buffer.returned_bytes > buffer.words.len() * size_of::<usize>()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TCP table header is outside the returned buffer",
        ));
    }
    let count = unsafe { buffer.words.as_ptr().cast::<u32>().read() } as usize;
    let rows_end = count
        .checked_mul(row_size)
        .and_then(|bytes| offset.checked_add(bytes));
    if rows_end.is_none_or(|end| end > buffer.returned_bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "TCP table row count exceeds its returned byte count",
        ));
    }
    Ok(count)
}

fn api_error(status: u32) -> io::Error {
    if status == NO_ERROR {
        return io::Error::new(
            io::ErrorKind::InvalidData,
            "TCP table sizing query unexpectedly succeeded without a buffer",
        );
    }
    io::Error::from_raw_os_error(status as i32)
}

fn network_port(value: u32) -> u16 {
    u16::from_be((value & 0xffff) as u16)
}

fn ipv4_endpoint(row: MIB_TCPROW_OWNER_PID) -> TcpEndpoint {
    TcpEndpoint {
        owner_pid: row.dwOwningPid,
        state: row.dwState,
        local_address: SocketAddrV4::new(
            Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()),
            network_port(row.dwLocalPort),
        )
        .into(),
        remote_address: SocketAddrV4::new(
            Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()),
            network_port(row.dwRemotePort),
        )
        .into(),
    }
}

fn ipv6_endpoint(row: MIB_TCP6ROW_OWNER_PID) -> TcpEndpoint {
    TcpEndpoint {
        owner_pid: row.dwOwningPid,
        state: row.dwState,
        local_address: SocketAddrV6::new(
            Ipv6Addr::from(row.ucLocalAddr),
            network_port(row.dwLocalPort),
            0,
            row.dwLocalScopeId,
        )
        .into(),
        remote_address: SocketAddrV6::new(
            Ipv6Addr::from(row.ucRemoteAddr),
            network_port(row.dwRemotePort),
            0,
            row.dwRemoteScopeId,
        )
        .into(),
    }
}

fn push_related_endpoint(
    endpoints: &mut Vec<TcpEndpoint>,
    row: TcpEndpoint,
    process_id: u32,
    port: u16,
) -> io::Result<()> {
    if row.owner_pid != process_id
        && row.local_address.port() != port
        && row.remote_address.port() != port
    {
        return Ok(());
    }
    if endpoints.len() == MAX_RELATED_ENDPOINTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Related TCP endpoints exceeded the diagnostic output bound",
        ));
    }
    endpoints.push(row);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_table_canary_retains_unwritten_state_bytes_without_classifying_them() {
        for fill in [0_u8, 0xa5, 0x5a] {
            let mut queries = 0;
            let buffer = query_table_buffer_with_fill(fill, |pointer, bytes| {
                queries += 1;
                if pointer.is_null() {
                    *bytes = 28;
                    return ERROR_INSUFFICIENT_BUFFER;
                }
                assert_eq!(*bytes, 28);
                assert!((0..28).all(|offset| unsafe { pointer.cast::<u8>().add(offset).read() } == fill));
                unsafe {
                    let words = pointer.cast::<u32>();
                    words.write(1);
                    // Simulate an API which writes the row but omits its state.
                    for (index, value) in [u32::from_ne_bytes([127, 0, 0, 1]), u32::from(6314_u16.to_be()), 0, 0, 57292].into_iter().enumerate() {
                        words.add(index + 2).write_unaligned(value);
                    }
                }
                NO_ERROR
            }).expect("finite initialized canary query");
            assert_eq!(queries, 2);
            for class in [TCP_TABLE_OWNER_PID_ALL, TCP_TABLE_OWNER_PID_LISTENER] {
                let observed = decode_comparison(&buffer, AF_INET as u32, class, 57292, 6314)
                    .expect("raw row receipt");
                assert_eq!(observed.rows.len(), 1);
                assert_eq!(observed.rows[0].endpoint.state, u32::from_ne_bytes([fill; 4]));
                assert_eq!(observed.rows[0].raw_dwords[0], u32::from_ne_bytes([fill; 4]));
            }
        }
    }

    #[test]
    fn tcp_diagnostic_context_reads_fixed_size_token_elevation_without_size_probe() {
        use windows_sys::Win32::Security::TOKEN_QUERY;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token = null_mut();
        assert_ne!(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }, 0);
        let token = DiagnosticToken(token);
        let elevated = diagnostic_token_elevation(token.0).expect("typed TOKEN_ELEVATION query");
        let context = read_current_tcp_diagnostic_context();
        assert_eq!(context.token_elevated, Some(elevated));
        assert!(!context.unavailable.iter().any(|(field, _, _)| field == "token_elevated"));
    }

    #[test]
    fn tcp_socket_diagnostic_receipt_bounds_unknowns_and_state_namespace() {
        use windows_sys::Win32::Networking::WinSock::TCP_INFO_v0;

        let bool_bytes = size_of::<i32>() as i32;
        for raw in [0, 1, -1] {
            let observed = socket_acceptconn_observation(0, None, bool_bytes, raw);
            assert_eq!(observed.raw_acceptconn, Some(raw));
            assert_eq!(observed.listening, Some(raw != 0));
            assert_eq!(observed.unknown, None);
        }
        for returned in [-1, 0, bool_bytes - 1, bool_bytes + 1] {
            let unknown = socket_acceptconn_observation(0, None, returned, 1);
            assert_eq!(unknown.returned_bytes, returned);
            assert_eq!(unknown.raw_acceptconn, None);
            assert_eq!(unknown.listening, None);
            assert_eq!(
                unknown.unknown,
                Some(TcpSocketDiagnosticUnknown::UnexpectedReturnedBytes),
            );
        }
        let accept_error = socket_acceptconn_observation(-1, Some(10022), bool_bytes, 1);
        assert_eq!(accept_error.api_status, -1);
        assert_eq!(accept_error.native_error, Some(10022));
        assert_eq!(accept_error.raw_acceptconn, None);
        assert_eq!(accept_error.listening, None);
        assert_eq!(
            accept_error.unknown,
            Some(TcpSocketDiagnosticUnknown::NativeError),
        );

        let info_bytes = size_of::<TCP_INFO_v0>() as u32;
        for returned in [0, info_bytes - 1, info_bytes + 1] {
            let unknown = socket_tcp_info_observation(0, None, returned, 1);
            assert_eq!(unknown.returned_bytes, returned);
            assert_eq!(unknown.raw_tcpstate, None);
            assert_eq!(unknown.tcpstate_name, None);
            assert_eq!(
                unknown.unknown,
                Some(TcpSocketDiagnosticUnknown::UnexpectedReturnedBytes),
            );
        }
        let info_error = socket_tcp_info_observation(-1, Some(10045), info_bytes, 1);
        assert_eq!(info_error.api_status, -1);
        assert_eq!(info_error.native_error, Some(10045));
        assert_eq!(info_error.raw_tcpstate, None);
        assert_eq!(info_error.tcpstate_name, None);
        assert_eq!(
            info_error.unknown,
            Some(TcpSocketDiagnosticUnknown::NativeError),
        );
        for (raw, name) in [
            (0, "TCPSTATE_CLOSED"),
            (1, "TCPSTATE_LISTEN"),
            (2, "TCPSTATE_SYN_SENT"),
            (4, "TCPSTATE_ESTABLISHED"),
            (5, "TCPSTATE_FIN_WAIT_1"),
        ] {
            let observed = socket_tcp_info_observation(0, None, info_bytes, raw);
            assert_eq!(observed.raw_tcpstate, Some(raw));
            assert_eq!(observed.tcpstate_name, Some(name));
            assert_eq!(observed.unknown, None);
        }
        for raw in [-1, 12, 100] {
            let unknown = socket_tcp_info_observation(0, None, info_bytes, raw);
            assert_eq!(unknown.raw_tcpstate, Some(raw));
            assert_eq!(unknown.tcpstate_name, None);
            assert_eq!(
                unknown.unknown,
                Some(TcpSocketDiagnosticUnknown::UnrecognizedTcpState),
            );
        }
    }

    #[test]
    fn tcp_table_diagnostic_receipt_retains_sizing_growth_and_success_byte_counts() {
        let mut queries = 0;
        let buffer = query_table_buffer(|pointer, bytes| {
            queries += 1;
            match queries {
                1 => {
                    assert!(pointer.is_null());
                    assert_eq!(*bytes, 0);
                    *bytes = 32;
                    ERROR_INSUFFICIENT_BUFFER
                }
                2 => {
                    assert!(!pointer.is_null());
                    assert_eq!(*bytes, 32);
                    *bytes = 80;
                    ERROR_INSUFFICIENT_BUFFER
                }
                3 => {
                    assert!(!pointer.is_null());
                    assert_eq!(*bytes, 80);
                    unsafe { pointer.cast::<u32>().write(0) };
                    *bytes = 76;
                    NO_ERROR
                }
                _ => panic!("query exceeds the expected bounded trace"),
            }
        })
        .expect("bounded sizing trace");
        assert_eq!(buffer.returned_bytes, 76);
        assert_eq!(buffer.words.len() * size_of::<usize>(), 80);
        assert_eq!(buffer.api_calls, vec![
            TcpTableApiCall { sizing_query: true, supplied_bytes: 0, reported_bytes: 32, status: ERROR_INSUFFICIENT_BUFFER },
            TcpTableApiCall { sizing_query: false, supplied_bytes: 32, reported_bytes: 80, status: ERROR_INSUFFICIENT_BUFFER },
            TcpTableApiCall { sizing_query: false, supplied_bytes: 80, reported_bytes: 76, status: NO_ERROR },
        ]);
    }

    #[test]
    fn tcp_table_diagnostic_receipt_preserves_headers_offsets_bytes_and_all_raw_states() {
        let states = [0_u32, 1, 2, 5, 6, 100];
        for (family, row_dwords) in [(AF_INET as u32, 6), (AF_INET6 as u32, 14)] {
            let row_bytes = row_dwords * size_of::<u32>();
            let row_count = states.len() + 1;
            let returned_bytes = 4 + row_count * row_bytes + 12;
            let mut buffer = TableBuffer {
                words: vec![0_usize; returned_bytes.div_ceil(size_of::<usize>())],
                returned_bytes,
                api_calls: Vec::new(),
            };
            unsafe { buffer.words.as_mut_ptr().cast::<u32>().write(row_count as u32) };
            for (index, state) in std::iter::once(111).chain(states).enumerate() {
                let mut row = vec![0_u32; row_dwords];
                let owner_pid = if index == 0 { 7 } else { 57292 };
                let port = if index == 0 { 9_u16 } else { 6314_u16 };
                if family == AF_INET as u32 {
                    row[0] = state;
                    row[1] = u32::from_ne_bytes([127, 0, 0, 1]);
                    row[2] = u32::from(port.to_be());
                    row[5] = owner_pid;
                } else {
                    row[3] = u32::from_ne_bytes([0, 0, 0, 1]);
                    row[5] = u32::from(port.to_be());
                    row[12] = state;
                    row[13] = owner_pid;
                }
                for (word_index, value) in row.iter().enumerate() {
                    unsafe {
                        buffer.words.as_mut_ptr().cast::<u8>()
                            .add(4 + index * row_bytes + word_index * 4)
                            .cast::<u32>().write_unaligned(*value)
                    };
                }
            }
            let all = decode_comparison(&buffer, family, TCP_TABLE_OWNER_PID_ALL, 57292, 6314)
                .expect("bounded multi-row comparison with trailing padding");
            assert_eq!(all.raw_header, (row_count as u32).to_ne_bytes());
            assert_eq!(all.row_count, row_count);
            assert_eq!(all.returned_bytes, returned_bytes);
            assert_eq!(all.table_offset, 4);
            assert_eq!(all.row_bytes, row_bytes);
            assert_eq!(all.rows.iter().map(|row| row.endpoint.state).collect::<Vec<_>>(), states);
            for (retained_index, row) in all.rows.iter().enumerate() {
                assert_eq!(row.row_index, retained_index + 1);
                assert_eq!(row.row_offset, 4 + (retained_index + 1) * row_bytes);
                assert_eq!(row.raw_bytes.len(), row_bytes);
                assert!(row.row_offset + row.raw_bytes.len() <= all.returned_bytes);
                assert_eq!(row.raw_bytes, row.raw_dwords.iter().flat_map(|value| value.to_ne_bytes()).collect::<Vec<_>>());
            }
            let listener = decode_comparison(&buffer, family, TCP_TABLE_OWNER_PID_LISTENER, 57292, 6314)
                .expect("LISTENER class must not rewrite any raw state");
            assert_eq!(listener.rows, all.rows);
            buffer.returned_bytes = 4 + row_count * row_bytes - 1;
            assert!(decode_comparison(&buffer, family, TCP_TABLE_OWNER_PID_ALL, 57292, 6314).is_err());
        }
    }

    #[test]
    fn tcp_table_diagnostic_receipt_integrity_sid_must_fit_returned_token_bytes() {
        use windows_sys::Win32::Security::{
            SECURITY_MANDATORY_LABEL_AUTHORITY, SID, SID_AND_ATTRIBUTES, TOKEN_MANDATORY_LABEL,
        };
        use windows_sys::Win32::System::SystemServices::{SECURITY_MANDATORY_MEDIUM_RID, SID_REVISION};

        let label_bytes = size_of::<TOKEN_MANDATORY_LABEL>();
        let returned_bytes = label_bytes + size_of::<SID>();
        let mut words = vec![0_usize; returned_bytes.div_ceil(size_of::<usize>())];
        let sid = unsafe { words.as_mut_ptr().cast::<u8>().add(label_bytes) };
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES { Sid: sid.cast(), Attributes: 0 },
        };
        unsafe {
            words.as_mut_ptr().cast::<TOKEN_MANDATORY_LABEL>().write(label);
            sid.cast::<SID>().write(SID {
                Revision: SID_REVISION as u8,
                SubAuthorityCount: 1,
                IdentifierAuthority: SECURITY_MANDATORY_LABEL_AUTHORITY,
                SubAuthority: [SECURITY_MANDATORY_MEDIUM_RID as u32],
            });
        }
        assert_eq!(diagnostic_integrity_rid(&words, returned_bytes).expect("bounded RID only"), SECURITY_MANDATORY_MEDIUM_RID as u32);
        assert!(diagnostic_integrity_rid(&words, returned_bytes - 1).is_err());
        assert!(diagnostic_integrity_rid(&words, label_bytes - 1).is_err());
        unsafe { sid.add(1).write(255) };
        assert!(diagnostic_integrity_rid(&words, returned_bytes).is_err());
        unsafe { words.as_mut_ptr().cast::<TOKEN_MANDATORY_LABEL>().write(TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES { Sid: null_mut(), Attributes: 0 },
        }) };
        assert!(diagnostic_integrity_rid(&words, returned_bytes).is_err());
    }

    #[test]
    fn tcp_table_diagnostics_decodes_ipv4_network_order_and_high_port_bits() {
        let endpoint = ipv4_endpoint(MIB_TCPROW_OWNER_PID {
            dwState: 2,
            dwLocalAddr: u32::from_ne_bytes([127, 0, 0, 1]),
            dwLocalPort: 0xabcd_0000 | u32::from(6314_u16.to_be()),
            dwRemoteAddr: u32::from_ne_bytes([0, 0, 0, 0]),
            dwRemotePort: 0,
            dwOwningPid: 57292,
        });
        assert_eq!(endpoint.owner_pid, 57292);
        assert_eq!(endpoint.state, 2);
        assert_eq!(
            endpoint.local_address,
            "127.0.0.1:6314".parse().expect("local")
        );
        assert_eq!(
            endpoint.remote_address,
            "0.0.0.0:0".parse().expect("remote")
        );
    }

    #[test]
    fn tcp_table_diagnostics_decodes_ipv6_scope_and_state() {
        let endpoint = ipv6_endpoint(MIB_TCP6ROW_OWNER_PID {
            ucLocalAddr: Ipv6Addr::LOCALHOST.octets(),
            dwLocalScopeId: 7,
            dwLocalPort: u32::from(6314_u16.to_be()),
            ucRemoteAddr: Ipv6Addr::UNSPECIFIED.octets(),
            dwRemoteScopeId: 0,
            dwRemotePort: 0,
            dwState: 5,
            dwOwningPid: 57292,
        });
        assert_eq!(endpoint.state, 5);
        assert_eq!(
            endpoint.local_address,
            SocketAddrV6::new(Ipv6Addr::LOCALHOST, 6314, 0, 7).into()
        );
    }

    #[test]
    fn tcp_table_diagnostics_filters_only_exact_owner_or_port() {
        let mut endpoints = Vec::new();
        for (owner_pid, local, remote) in [
            (7, "127.0.0.1:9", "127.0.0.1:10"),
            (57292, "127.0.0.1:11", "127.0.0.1:12"),
            (8, "127.0.0.1:6314", "127.0.0.1:13"),
            (9, "127.0.0.1:14", "127.0.0.1:6314"),
        ] {
            push_related_endpoint(
                &mut endpoints,
                TcpEndpoint {
                    owner_pid,
                    state: 5,
                    local_address: local.parse().expect("local"),
                    remote_address: remote.parse().expect("remote"),
                },
                57292,
                6314,
            )
            .expect("bounded related rows");
        }
        assert_eq!(
            endpoints
                .iter()
                .map(|row| row.owner_pid)
                .collect::<Vec<_>>(),
            vec![57292, 8, 9]
        );
    }

    #[test]
    fn tcp_table_diagnostics_rejects_excessive_non_growing_and_failed_queries() {
        let excessive = query_table_buffer(|_, bytes| {
            *bytes = MAX_TABLE_BYTES as u32 + 1;
            ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(
            excessive.err().expect("size bound").kind(),
            io::ErrorKind::InvalidData
        );
        let non_growing = query_table_buffer(|_, bytes| {
            *bytes = 64;
            ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(
            non_growing.err().expect("growth required").kind(),
            io::ErrorKind::InvalidData
        );
        let failed = query_table_buffer(|_, _| 5);
        assert_eq!(failed.err().expect("OS error").raw_os_error(), Some(5));
    }

    #[test]
    fn tcp_table_diagnostics_bounds_repeated_buffer_growth() {
        let mut queries = 0;
        let result = query_table_buffer(|_, bytes| {
            queries += 1;
            *bytes = 64 * queries as u32;
            ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(
            result.err().expect("finite attempts").kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(queries, MAX_TABLE_ATTEMPTS + 1);
    }

    #[test]
    fn tcp_table_diagnostics_checks_success_byte_count_and_related_output_bound() {
        let mut queries = 0;
        let buffer = query_table_buffer(|pointer, bytes| {
            queries += 1;
            *bytes = 4;
            if pointer.is_null() {
                ERROR_INSUFFICIENT_BUFFER
            } else {
                unsafe { pointer.cast::<u32>().write(0) };
                NO_ERROR
            }
        })
        .expect("empty initialized table");
        assert_eq!(queries, 2);
        assert_eq!(checked_row_count(&buffer, 4, 24).expect("empty rows"), 0);
        let overreported = query_table_buffer(|pointer, bytes| {
            if pointer.is_null() {
                *bytes = 4;
                ERROR_INSUFFICIENT_BUFFER
            } else {
                *bytes = 64;
                NO_ERROR
            }
        });
        assert_eq!(
            overreported.err().expect("reported size bound").kind(),
            io::ErrorKind::InvalidData
        );
        let row = TcpEndpoint {
            owner_pid: 57292,
            state: 2,
            local_address: "127.0.0.1:6314".parse().expect("local"),
            remote_address: "0.0.0.0:0".parse().expect("remote"),
        };
        let mut endpoints = vec![row; MAX_RELATED_ENDPOINTS];
        let error = push_related_endpoint(&mut endpoints, row, 57292, 6314)
            .expect_err("related output must remain bounded, not truncate");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(endpoints.len(), MAX_RELATED_ENDPOINTS);
    }

    #[test]
    fn tcp_table_diagnostics_rejects_truncated_table_rows() {
        let returned_bytes =
            offset_of!(MIB_TCPTABLE_OWNER_PID, table) + size_of::<MIB_TCPROW_OWNER_PID>();
        let mut buffer = TableBuffer {
            words: vec![0_usize; returned_bytes.div_ceil(size_of::<usize>())],
            returned_bytes,
            api_calls: Vec::new(),
        };
        unsafe { buffer.words.as_mut_ptr().cast::<u32>().write(2) };
        let error = checked_row_count(
            &buffer,
            offset_of!(MIB_TCPTABLE_OWNER_PID, table),
            size_of::<MIB_TCPROW_OWNER_PID>(),
        )
        .expect_err("two rows cannot fit in one-row buffer");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn tcp_table_diagnostics_layout_matches_windows_owner_pid_tables() {
        assert_eq!(size_of::<MIB_TCPROW_OWNER_PID>(), 24);
        assert_eq!(size_of::<MIB_TCP6ROW_OWNER_PID>(), 56);
        assert_eq!(offset_of!(MIB_TCPTABLE_OWNER_PID, table), 4);
        assert_eq!(offset_of!(MIB_TCP6TABLE_OWNER_PID, table), 4);
        assert!(std::mem::align_of::<usize>() >= std::mem::align_of::<MIB_TCPROW_OWNER_PID>());
        assert!(std::mem::align_of::<usize>() >= std::mem::align_of::<MIB_TCP6ROW_OWNER_PID>());
    }

    #[test]
    fn tcp_table_comparison_preserves_raw_state_without_granting_listener_status() {
        let words = [
            1_u32,
            0,
            u32::from_ne_bytes([127, 0, 0, 1]),
            u32::from(6314_u16.to_be()),
            0,
            0,
            57292,
        ];
        let mut buffer = TableBuffer {
            words: vec![0; (words.len() * 4).div_ceil(size_of::<usize>())],
            returned_bytes: words.len() * 4,
            api_calls: Vec::new(),
        };
        for (index, word) in words.iter().enumerate() {
            unsafe {
                buffer
                    .words
                    .as_mut_ptr()
                    .cast::<u32>()
                    .add(index)
                    .write(*word)
            };
        }
        let all = decode_comparison(
            &buffer,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_ALL,
            57292,
            6314,
        )
        .expect("bounded row");
        assert_eq!(all.table_offset, 4);
        assert_eq!(all.row_bytes, 24);
        assert_eq!(all.rows[0].raw_dwords, words[1..]);
        assert_eq!(all.rows[0].endpoint.state, 0);
        assert_ne!(all.rows[0].endpoint.state, 2);
        let listener = decode_comparison(
            &buffer,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            57292,
            6314,
        )
        .expect("same raw row");
        assert_eq!(listener.rows, all.rows);
        assert_ne!(listener.table_class, all.table_class);
        let unrelated = decode_comparison(&buffer, AF_INET as u32, TCP_TABLE_OWNER_PID_ALL, 7, 9)
            .expect("filtered row");
        assert!(unrelated.rows.is_empty());
        buffer.returned_bytes -= 4;
        assert!(
            decode_comparison(
                &buffer,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                57292,
                6314
            )
            .is_err()
        );
        assert!(decode_comparison(&buffer, 999, TCP_TABLE_OWNER_PID_ALL, 57292, 6314).is_err());
    }
}

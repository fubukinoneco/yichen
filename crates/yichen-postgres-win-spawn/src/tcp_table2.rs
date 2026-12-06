//! Opt-in collection only. This shares IP Helper with the original observer;
//! neither successful collection nor an unknown result changes the strict gate.

use super::*;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetTcp6Table2, GetTcpTable2, MIB_TCP6ROW2, MIB_TCP6TABLE2, MIB_TCPROW2, MIB_TCPTABLE2,
};

#[derive(Debug)]
pub struct TcpTable2Observation {
    pub api: &'static str,
    pub address_family: u32,
    pub row_type: &'static str,
    pub row_bytes: usize,
    pub table_offset: usize,
    pub field_offsets: Vec<(&'static str, usize)>,
    pub api_calls: Vec<TcpTableApiCall>,
    pub allocated_bytes: usize,
    pub returned_bytes: Option<usize>,
    pub raw_header: Vec<u8>,
    pub row_count: Option<usize>,
    pub rows: Vec<TcpRawEndpoint>,
    pub unknown_reason: Option<String>,
    pub native_error: Option<i32>,
}

/// Diagnostic-only dual-family query. Each failed family remains Unknown;
/// callers must isolate this non-cancellable API in the bounded probe child.
pub fn observe_tcp_table2_for_process_or_port(
    process_id: u32,
    port: u16,
) -> io::Result<Vec<TcpTable2Observation>> {
    if process_id == 0 || port == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "TCP diagnostics require a nonzero process ID and port"));
    }
    let mut remaining_rows = MAX_RELATED_ENDPOINTS;
    let mut observations = Vec::with_capacity(2);
    for family in [AF_INET as u32, AF_INET6 as u32] {
        let observation = collect_table2(family, process_id, port, remaining_rows, |pointer, bytes| unsafe {
            if family == AF_INET as u32 {
                GetTcpTable2(pointer.cast(), bytes, 0)
            } else {
                GetTcp6Table2(pointer.cast(), bytes, 0)
            }
        });
        remaining_rows -= observation.rows.len();
        observations.push(observation);
    }
    Ok(observations)
}

fn layout(family: u32) -> TcpTable2Observation {
    let (api, row_type, row_bytes, table_offset, field_offsets) = if family == AF_INET as u32 {
        ("GetTcpTable2", "MIB_TCPROW2", size_of::<MIB_TCPROW2>(), offset_of!(MIB_TCPTABLE2, table), vec![
            ("state", offset_of!(MIB_TCPROW2, dwState)),
            ("local_address", offset_of!(MIB_TCPROW2, dwLocalAddr)),
            ("local_port", offset_of!(MIB_TCPROW2, dwLocalPort)),
            ("remote_address", offset_of!(MIB_TCPROW2, dwRemoteAddr)),
            ("remote_port", offset_of!(MIB_TCPROW2, dwRemotePort)),
            ("owner_pid", offset_of!(MIB_TCPROW2, dwOwningPid)),
            ("offload_state", offset_of!(MIB_TCPROW2, dwOffloadState)),
        ])
    } else {
        ("GetTcp6Table2", "MIB_TCP6ROW2", size_of::<MIB_TCP6ROW2>(), offset_of!(MIB_TCP6TABLE2, table), vec![
            ("local_address", offset_of!(MIB_TCP6ROW2, LocalAddr)),
            ("local_scope_id", offset_of!(MIB_TCP6ROW2, dwLocalScopeId)),
            ("local_port", offset_of!(MIB_TCP6ROW2, dwLocalPort)),
            ("remote_address", offset_of!(MIB_TCP6ROW2, RemoteAddr)),
            ("remote_scope_id", offset_of!(MIB_TCP6ROW2, dwRemoteScopeId)),
            ("remote_port", offset_of!(MIB_TCP6ROW2, dwRemotePort)),
            ("state", offset_of!(MIB_TCP6ROW2, State)),
            ("owner_pid", offset_of!(MIB_TCP6ROW2, dwOwningPid)),
            ("offload_state", offset_of!(MIB_TCP6ROW2, dwOffloadState)),
        ])
    };
    TcpTable2Observation {
        api, address_family: family, row_type, row_bytes, table_offset, field_offsets,
        api_calls: Vec::new(), allocated_bytes: 0, returned_bytes: None,
        raw_header: Vec::new(), row_count: None, rows: Vec::new(),
        unknown_reason: None, native_error: None,
    }
}

fn collect_table2(
    family: u32,
    process_id: u32,
    port: u16,
    remaining_rows: usize,
    mut query: impl FnMut(*mut c_void, &mut u32) -> u32,
) -> TcpTable2Observation {
    let mut observation = layout(family);
    // Preserve calls even when the shared finite query rejects a native error,
    // excessive size, non-growing response, or invalid success length.
    let result = (|| -> io::Result<()> {
        let buffer = query_table_buffer(|pointer, bytes| {
            let supplied_bytes = *bytes;
            let status = query(pointer, bytes);
            if !pointer.is_null() {
                observation.allocated_bytes = (supplied_bytes as usize)
                    .div_ceil(size_of::<usize>()) * size_of::<usize>();
            }
            observation.api_calls.push(TcpTableApiCall {
                sizing_query: pointer.is_null(), supplied_bytes,
                reported_bytes: *bytes, status,
            });
            status
        })?;
        observation.returned_bytes = Some(buffer.returned_bytes);
        observation.raw_header = (0..observation.table_offset.min(buffer.returned_bytes))
            .map(|offset| unsafe { buffer.words.as_ptr().cast::<u8>().add(offset).read() })
            .collect();
        observation.row_count = Some(checked_row_count(&buffer, observation.table_offset, observation.row_bytes)?);
        observation.rows = decode_table2(&buffer, family, process_id, port, remaining_rows)?;
        Ok(())
    })();
    if let Err(error) = result {
        observation.native_error = error.raw_os_error();
        observation.unknown_reason = Some(error.to_string());
    }
    observation
}

fn decode_table2(
    buffer: &TableBuffer,
    family: u32,
    process_id: u32,
    port: u16,
    remaining_rows: usize,
) -> io::Result<Vec<TcpRawEndpoint>> {
    let metadata = layout(family);
    let count = checked_row_count(buffer, metadata.table_offset, metadata.row_bytes)?;
    let mut rows = Vec::new();
    for index in 0..count {
        let row_offset = metadata.table_offset + index * metadata.row_bytes;
        // checked_row_count proves the complete SDK-sized integer-only row fits.
        let pointer = unsafe { buffer.words.as_ptr().cast::<u8>().add(row_offset) };
        let endpoint = if family == AF_INET as u32 {
            let row = unsafe { pointer.cast::<MIB_TCPROW2>().read_unaligned() };
            TcpEndpoint {
                owner_pid: row.dwOwningPid, state: row.dwState,
                local_address: SocketAddrV4::new(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()), network_port(row.dwLocalPort)).into(),
                remote_address: SocketAddrV4::new(Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()), network_port(row.dwRemotePort)).into(),
            }
        } else {
            let row = unsafe { pointer.cast::<MIB_TCP6ROW2>().read_unaligned() };
            TcpEndpoint {
                owner_pid: row.dwOwningPid, state: row.State as u32,
                local_address: SocketAddrV6::new(Ipv6Addr::from(unsafe { row.LocalAddr.u.Byte }), network_port(row.dwLocalPort), 0, row.dwLocalScopeId).into(),
                remote_address: SocketAddrV6::new(Ipv6Addr::from(unsafe { row.RemoteAddr.u.Byte }), network_port(row.dwRemotePort), 0, row.dwRemoteScopeId).into(),
            }
        };
        if endpoint.owner_pid != process_id && endpoint.local_address.port() != port
            && endpoint.remote_address.port() != port {
            continue;
        }
        if rows.len() == remaining_rows {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "TCP table2 related-row budget exceeded"));
        }
        rows.push(TcpRawEndpoint {
            endpoint, row_index: index, row_offset,
            raw_bytes: (0..metadata.row_bytes).map(|offset| unsafe { pointer.add(offset).read() }).collect(),
            raw_dwords: (0..metadata.row_bytes / size_of::<u32>()).map(|offset| unsafe {
                pointer.add(offset * size_of::<u32>()).cast::<u32>().read_unaligned()
            }).collect(),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer_with_rows<T: Copy>(rows: &[T], offset: usize) -> TableBuffer {
        let returned_bytes = offset + std::mem::size_of_val(rows);
        let mut words = vec![0_usize; returned_bytes.div_ceil(size_of::<usize>())];
        unsafe {
            words.as_mut_ptr().cast::<u32>().write(rows.len() as u32);
            std::ptr::copy_nonoverlapping(rows.as_ptr().cast::<u8>(), words.as_mut_ptr().cast::<u8>().add(offset), std::mem::size_of_val(rows));
        }
        TableBuffer { words, returned_bytes, api_calls: Vec::new() }
    }

    #[test]
    fn table2_sdk_layouts_and_raw_state_retention() {
        assert_eq!((size_of::<MIB_TCPROW2>(), offset_of!(MIB_TCPTABLE2, table)), (28, 4));
        assert_eq!((size_of::<MIB_TCP6ROW2>(), offset_of!(MIB_TCP6TABLE2, table)), (60, 4));
        assert_eq!((offset_of!(MIB_TCP6ROW2, State), offset_of!(MIB_TCP6ROW2, dwOwningPid)), (48, 52));
        for raw_state in [0, 2, 5, 13, 100, u32::MAX] {
            let row4 = MIB_TCPROW2 { dwState: raw_state, dwOwningPid: 71,
                dwLocalAddr: u32::from_ne_bytes([127, 0, 0, 1]),
                dwLocalPort: u32::from(6314_u16.to_be()) | 0xffff0000,
                dwOffloadState: -1, ..Default::default() };
            let buffer4 = buffer_with_rows(&[row4], offset_of!(MIB_TCPTABLE2, table));
            let rows4 = decode_table2(&buffer4, AF_INET as u32, 71, 6314, 1).expect("typed IPv4 row");
            assert_eq!(rows4[0].endpoint.state, raw_state);
            assert_eq!(rows4[0].endpoint.local_address.to_string(), "127.0.0.1:6314");
            assert_eq!((rows4[0].raw_bytes.len(), rows4[0].raw_dwords[6]), (28, u32::MAX));
            let mut row6 = MIB_TCP6ROW2 { State: raw_state as i32, dwOwningPid: 71,
                dwLocalPort: u32::from(6314_u16.to_be()), dwLocalScopeId: 9, ..Default::default() };
            row6.LocalAddr.u.Byte = Ipv6Addr::LOCALHOST.octets();
            let buffer6 = buffer_with_rows(&[row6], offset_of!(MIB_TCP6TABLE2, table));
            let rows6 = decode_table2(&buffer6, AF_INET6 as u32, 71, 6314, 1).expect("typed IPv6 row");
            assert_eq!(rows6[0].endpoint.state, raw_state);
            assert_eq!(rows6[0].endpoint.local_address.to_string(), "[::1%9]:6314");
            assert_eq!((rows6[0].raw_bytes.len(), rows6[0].raw_dwords[12]), (60, raw_state));
        }
    }

    #[test]
    fn table2_decoder_bounds_count_filter_and_output() {
        let base = MIB_TCPROW2 { dwOwningPid: 71, ..Default::default() };
        let rows = [base, MIB_TCPROW2 { dwOwningPid: 72, dwLocalPort: u32::from(6314_u16.to_be()), ..base },
            MIB_TCPROW2 { dwOwningPid: 73, dwRemotePort: u32::from(6314_u16.to_be()), ..base },
            MIB_TCPROW2 { dwOwningPid: 74, ..base }];
        let mut buffer = buffer_with_rows(&rows, offset_of!(MIB_TCPTABLE2, table));
        let decoded = decode_table2(&buffer, AF_INET as u32, 71, 6314, 3).expect("owner or either port");
        assert_eq!(decoded.iter().map(|row| row.endpoint.owner_pid).collect::<Vec<_>>(), [71, 72, 73]);
        assert!(decode_table2(&buffer, AF_INET as u32, 71, 6314, 2).is_err());
        buffer.returned_bytes -= 1;
        assert!(decode_table2(&buffer, AF_INET as u32, 71, 6314, 3).is_err());
        buffer.returned_bytes = 3;
        assert!(decode_table2(&buffer, AF_INET as u32, 71, 6314, 3).is_err());
        let mut buffer6 = buffer_with_rows(&[MIB_TCP6ROW2::default()], offset_of!(MIB_TCP6TABLE2, table));
        unsafe { buffer6.words.as_mut_ptr().cast::<u32>().write(u32::MAX); }
        assert!(decode_table2(&buffer6, AF_INET6 as u32, 71, 6314, 3).is_err());
        buffer6.returned_bytes = buffer6.words.len() * size_of::<usize>() + 1;
        assert!(decode_table2(&buffer6, AF_INET6 as u32, 71, 6314, 3).is_err());
        let mut truncated6 = buffer_with_rows(&[MIB_TCP6ROW2::default()], offset_of!(MIB_TCP6TABLE2, table));
        truncated6.returned_bytes -= 1;
        assert!(decode_table2(&truncated6, AF_INET6 as u32, 71, 6314, 3).is_err());
        let excessive_rows = vec![base; MAX_RELATED_ENDPOINTS + 1];
        let excessive_buffer = buffer_with_rows(&excessive_rows, offset_of!(MIB_TCPTABLE2, table));
        assert!(decode_table2(&excessive_buffer, AF_INET as u32, 71, 6314, MAX_RELATED_ENDPOINTS).is_err());
    }

    #[test]
    fn table2_unknown_receipt_retains_native_errors_lengths_and_finite_budget() {
        let observed = collect_table2(AF_INET as u32, 71, 6314, 4096, |pointer, bytes| {
            if pointer.is_null() { *bytes = 32; ERROR_INSUFFICIENT_BUFFER }
            else {
                unsafe {
                    pointer.cast::<u32>().write(1);
                    pointer.cast::<u8>().add(offset_of!(MIB_TCPTABLE2, table)).cast::<MIB_TCPROW2>()
                        .write_unaligned(MIB_TCPROW2 { dwOwningPid: 71, dwState: 0, ..Default::default() });
                }
                *bytes = 32;
                NO_ERROR
            }
        });
        assert_eq!(observed.returned_bytes, Some(32));
        assert_eq!(observed.row_count, Some(1));
        assert_eq!(observed.rows[0].endpoint.state, 0);
        assert_eq!(observed.api_calls.len(), 2);
        assert!(observed.unknown_reason.is_none());
        let denied = collect_table2(AF_INET as u32, 71, 6314, 4096, |_, bytes| { *bytes = 19; 5 });
        assert_eq!(denied.native_error, Some(5));
        assert_eq!(denied.api_calls[0].reported_bytes, 19);
        assert!(denied.unknown_reason.is_some());
        let excessive = collect_table2(AF_INET6 as u32, 71, 6314, 4096, |_, bytes| {
            *bytes = MAX_TABLE_BYTES as u32 + 1; ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(excessive.api_calls.len(), 1);
        assert!(excessive.unknown_reason.is_some());
        let growth = collect_table2(AF_INET as u32, 71, 6314, 4096, |_, bytes| {
            *bytes += 32; ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(growth.api_calls.len(), 1 + MAX_TABLE_ATTEMPTS);
        assert!(growth.unknown_reason.is_some());
        let nongrowing = collect_table2(AF_INET as u32, 71, 6314, 4096, |pointer, bytes| {
            if pointer.is_null() { *bytes = 32; }
            ERROR_INSUFFICIENT_BUFFER
        });
        assert_eq!(nongrowing.api_calls.len(), 2);
        assert!(nongrowing.unknown_reason.is_some());
        let bad_success = collect_table2(AF_INET as u32, 71, 6314, 4096, |pointer, bytes| {
            if pointer.is_null() { *bytes = 32; ERROR_INSUFFICIENT_BUFFER }
            else { *bytes = 33; NO_ERROR }
        });
        assert_eq!(bad_success.api_calls[1].reported_bytes, 33);
        assert!(bad_success.unknown_reason.is_some());
        assert!(bad_success.rows.is_empty());
    }
}

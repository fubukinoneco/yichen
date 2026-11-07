/* Standalone, collection-only SDK comparison. Never linked into the PG gate. */
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <iphlpapi.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>

#pragma comment(lib, "ws2_32.lib")
#pragma comment(lib, "iphlpapi.lib")
#pragma comment(lib, "advapi32.lib")

#define MAX_BYTES (4UL * 1024UL * 1024UL)
#define MAX_MATCHES 64UL
#define MAX_ATTEMPTS 4

_Static_assert(sizeof(MIB_TCPROW) == 20, "SDK basic row");
_Static_assert(sizeof(MIB_TCPROW_OWNER_PID) == 24, "SDK PID row");
_Static_assert(sizeof(MIB_TCPROW2) == 28, "SDK table2 row");
_Static_assert(offsetof(MIB_TCPTABLE_OWNER_PID, table) == 4, "SDK table offset");
_Static_assert(offsetof(MIB_TCPROW_OWNER_PID, dwState) == 0, "SDK state offset");
_Static_assert(offsetof(MIB_TCPROW_OWNER_PID, dwOwningPid) == 20, "SDK PID offset");

typedef struct query_spec {
    const char *name;
    int api; /* 0: extended, 1: basic, 2: table2 */
    TCP_TABLE_CLASS table_class;
    size_t row_bytes;
    size_t table_offset;
    int fixed_buffer;
} query_spec;

static DWORD read_dword(const unsigned char *bytes) {
    DWORD value;
    memcpy(&value, bytes, sizeof(value));
    return value;
}

static int valid_rows(DWORD bytes, DWORD allocation, size_t offset, size_t row_size,
                      DWORD count) {
    return bytes >= offset && bytes <= allocation && row_size != 0 &&
        (size_t)count <= ((size_t)bytes - offset) / row_size;
}

static int own_row(const unsigned char *row, size_t row_bytes, DWORD pid,
                   USHORT listener_port, USHORT client_port) {
    DWORD address = read_dword(row + 4);
    USHORT port = ntohs((USHORT)read_dword(row + 8));
    return address == htonl(INADDR_LOOPBACK) &&
        (port == listener_port || port == client_port) &&
        (row_bytes == sizeof(MIB_TCPROW) || read_dword(row + 20) == pid);
}

static DWORD call_table(const query_spec *spec, void *buffer, DWORD *bytes) {
    if (spec->api == 1) return GetTcpTable((PMIB_TCPTABLE)buffer, bytes, FALSE);
    if (spec->api == 2) return GetTcpTable2((PMIB_TCPTABLE2)buffer, bytes, FALSE);
    return GetExtendedTcpTable(buffer, bytes, FALSE, AF_INET, spec->table_class, 0);
}

static int collect(const query_spec *spec, DWORD pid, USHORT listener_port,
                   USHORT client_port) {
    DWORD bytes = 0, status = 0, allocation = 0, count = 0, matches = 0;
    unsigned char *buffer = NULL;
    int attempt, emitted_call = 0, observed = 0;
    printf("{\"kind\":\"table\",\"query\":\"%s\",\"table_class\":%d,"
           "\"row_bytes\":%zu,\"table_offset\":%zu,\"initial_fill\":109,"
           "\"fixed_buffer\":%s,\"calls\":[", spec->name, (int)spec->table_class,
           spec->row_bytes, spec->table_offset, spec->fixed_buffer ? "true" : "false");
    if (spec->fixed_buffer) bytes = MAX_BYTES;
    else {
        status = call_table(spec, NULL, &bytes);
        printf("{\"supplied\":0,\"reported\":%lu,\"status\":%lu}", bytes, status);
        emitted_call = 1;
        if (status != ERROR_INSUFFICIENT_BUFFER) goto done;
    }
    for (attempt = 0; attempt < MAX_ATTEMPTS; ++attempt) {
        if (bytes < sizeof(DWORD) || bytes > MAX_BYTES) goto done;
        allocation = bytes;
        buffer = HeapAlloc(GetProcessHeap(), 0, allocation);
        if (!buffer) goto done;
        memset(buffer, 0x6d, allocation);
        status = call_table(spec, buffer, &bytes);
        printf("%s{\"supplied\":%lu,\"reported\":%lu,\"status\":%lu}",
               emitted_call ? "," : "", allocation, bytes, status);
        emitted_call = 1;
        if (status == NO_ERROR) {
            if (bytes < sizeof(DWORD)) goto done;
            count = read_dword(buffer);
            observed = valid_rows(bytes, allocation, spec->table_offset,
                                  spec->row_bytes, count);
            break;
        }
        HeapFree(GetProcessHeap(), 0, buffer);
        buffer = NULL;
        if (status != ERROR_INSUFFICIENT_BUFFER || bytes <= allocation) goto done;
    }
done:
    printf("],\"observed\":%s,\"row_count\":%lu,\"rows\":[", observed ? "true" : "false", count);
    if (observed) {
        DWORD index;
        for (index = 0; index < count; ++index) {
            size_t offset = spec->table_offset + (size_t)index * spec->row_bytes;
            const unsigned char *row = buffer + offset;
            size_t word;
            if (!own_row(row, spec->row_bytes, pid, listener_port, client_port)) continue;
            if (matches == MAX_MATCHES) { observed = 0; break; }
            printf("%s{\"row_index\":%lu,\"row_offset\":%zu,\"raw_state\":%lu,"
                   "\"local_port\":%u,\"remote_port\":%u,\"raw_dwords\":[",
                   matches ? "," : "", index, offset, read_dword(row),
                   (unsigned)ntohs((USHORT)read_dword(row + 8)),
                   (unsigned)ntohs((USHORT)read_dword(row + 16)));
            for (word = 0; word < spec->row_bytes / sizeof(DWORD); ++word)
                printf("%s%lu", word ? "," : "", read_dword(row + word * sizeof(DWORD)));
            printf("]}");
            ++matches;
        }
    }
    printf("],\"retained_rows\":%lu,\"collection_complete\":%s}\n",
           matches, observed ? "true" : "false");
    if (buffer) HeapFree(GetProcessHeap(), 0, buffer);
    return observed && matches > 0;
}

static int self_test(void) {
    MIB_TCPROW_OWNER_PID row = {0};
    DWORD states[] = {0, 2, 5, 13, 0xffffffffUL};
    size_t index;
    row.dwOwningPid = 71;
    row.dwLocalAddr = htonl(INADDR_LOOPBACK);
    row.dwLocalPort = htons(6314);
    for (index = 0; index < sizeof(states) / sizeof(states[0]); ++index) {
        row.dwState = states[index];
        if (!own_row((const unsigned char *)&row, sizeof(row), 71, 6314, 6315) ||
            read_dword((const unsigned char *)&row) != states[index]) return 1;
    }
    if (own_row((const unsigned char *)&row, sizeof(row), 72, 6314, 6315) ||
        own_row((const unsigned char *)&row, sizeof(row), 71, 6316, 6317) ||
        !valid_rows(28, 28, 4, 24, 1) || valid_rows(27, 28, 4, 24, 1) ||
        valid_rows(28, 27, 4, 24, 1) || valid_rows(3, 28, 4, 24, 0) ||
        valid_rows(28, 28, 4, 24, 0xffffffffUL)) return 1;
    puts("{\"kind\":\"self_test\",\"passed\":true,\"unknown_state_retained\":true,"
         "\"pid_and_port_filter_checked\":true,\"buffer_bounds_checked\":true}");
    return 0;
}

static SOCKET new_socket(void) {
    DWORD timeout = 1000;
    SOCKET value = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (value != INVALID_SOCKET) {
        setsockopt(value, SOL_SOCKET, SO_SNDTIMEO, (const char *)&timeout, sizeof(timeout));
        setsockopt(value, SOL_SOCKET, SO_RCVTIMEO, (const char *)&timeout, sizeof(timeout));
    }
    return value;
}

static int ready(SOCKET value, int for_write) {
    fd_set set;
    struct timeval timeout = {0, 500000};
    FD_ZERO(&set);
    FD_SET(value, &set);
    return select(0, for_write ? NULL : &set, for_write ? &set : NULL, NULL, &timeout) == 1;
}

int main(int argc, char **argv) {
    const query_spec specs[] = {
        {"extended_owner_pid_all", 0, TCP_TABLE_OWNER_PID_ALL, sizeof(MIB_TCPROW_OWNER_PID), offsetof(MIB_TCPTABLE_OWNER_PID, table), 0},
        {"extended_owner_pid_listener", 0, TCP_TABLE_OWNER_PID_LISTENER, sizeof(MIB_TCPROW_OWNER_PID), offsetof(MIB_TCPTABLE_OWNER_PID, table), 0},
        {"extended_basic_all", 0, TCP_TABLE_BASIC_ALL, sizeof(MIB_TCPROW), offsetof(MIB_TCPTABLE, table), 0},
        {"extended_basic_listener", 0, TCP_TABLE_BASIC_LISTENER, sizeof(MIB_TCPROW), offsetof(MIB_TCPTABLE, table), 0},
        {"get_tcp_table", 1, TCP_TABLE_BASIC_ALL, sizeof(MIB_TCPROW), offsetof(MIB_TCPTABLE, table), 0},
        {"get_tcp_table2", 2, TCP_TABLE_OWNER_PID_ALL, sizeof(MIB_TCPROW2), offsetof(MIB_TCPTABLE2, table), 0},
        {"extended_owner_pid_all_fixed", 0, TCP_TABLE_OWNER_PID_ALL, sizeof(MIB_TCPROW_OWNER_PID), offsetof(MIB_TCPTABLE_OWNER_PID, table), 1}
    };
    WSADATA startup;
    SOCKET listener = INVALID_SOCKET, client = INVALID_SOCKET, accepted = INVALID_SOCKET;
    struct sockaddr_in address = {0}, client_address = {0};
    int address_bytes = sizeof(address), client_bytes = sizeof(client_address);
    int exclusive = 1, acceptconn = 0, option_bytes = sizeof(acceptconn), socket_error = 0;
    u_long nonblocking = 1;
    DWORD pid = GetCurrentProcessId(), returned_bytes;
    HANDLE token = NULL;
    TOKEN_ELEVATION elevation = {0};
    BOOL wow64 = FALSE;
    ULONGLONG started = GetTickCount64();
    size_t index;
    int exit_code = 1, collections_complete = 1;
    char sent = 'C', received = 0;
    if (argc == 2 && strcmp(argv[1], "--self-test") == 0) return self_test();
    if (argc != 2 || strcmp(argv[1], "--collect-owned-loopback") != 0) return 2;
    if (WSAStartup(MAKEWORD(2, 2), &startup) != 0) return 1;
    listener = new_socket();
    client = new_socket();
    if (listener == INVALID_SOCKET || client == INVALID_SOCKET) goto cleanup;
    if (setsockopt(listener, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (const char *)&exclusive, sizeof(exclusive)) != 0) goto cleanup;
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(listener, (const struct sockaddr *)&address, sizeof(address)) != 0 ||
        listen(listener, 1) != 0 ||
        getsockname(listener, (struct sockaddr *)&address, &address_bytes) != 0) goto cleanup;
    if (ioctlsocket(client, FIONBIO, &nonblocking) != 0) goto cleanup;
    if (connect(client, (const struct sockaddr *)&address, sizeof(address)) != 0 &&
        WSAGetLastError() != WSAEWOULDBLOCK) goto cleanup;
    if (!ready(client, 1) || getsockopt(client, SOL_SOCKET, SO_ERROR, (char *)&socket_error, &option_bytes) != 0 || socket_error) goto cleanup;
    nonblocking = 0;
    if (ioctlsocket(client, FIONBIO, &nonblocking) != 0 || !ready(listener, 0)) goto cleanup;
    accepted = accept(listener, NULL, NULL);
    if (accepted == INVALID_SOCKET || getsockname(client, (struct sockaddr *)&client_address, &client_bytes) != 0) goto cleanup;
    if (send(client, &sent, 1, 0) != 1 || !ready(accepted, 0) || recv(accepted, &received, 1, 0) != 1 || received != sent) goto cleanup;
    option_bytes = sizeof(acceptconn);
    if (getsockopt(listener, SOL_SOCKET, SO_ACCEPTCONN, (char *)&acceptconn, &option_bytes) != 0 || acceptconn != 1) goto cleanup;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token) ||
        !GetTokenInformation(token, TokenElevation, &elevation, sizeof(elevation), &returned_bytes) ||
        returned_bytes != sizeof(elevation) || !IsWow64Process(GetCurrentProcess(), &wow64)) goto cleanup;
    printf("{\"kind\":\"context\",\"pid\":%lu,\"pointer_width\":%zu,\"wow64\":%s,"
           "\"elevated\":%s,\"listener_port\":%u,\"client_port\":%u,"
           "\"so_acceptconn_before\":%d,\"exchange_succeeded\":true,\"pg_started\":false,"
           "\"collection_is_not_pg_strict_pass\":true}\n", pid, sizeof(void *) * 8,
           wow64 ? "true" : "false", elevation.TokenIsElevated ? "true" : "false",
           (unsigned)ntohs(address.sin_port), (unsigned)ntohs(client_address.sin_port), acceptconn);
    for (index = 0; index < sizeof(specs) / sizeof(specs[0]); ++index) {
        if (GetTickCount64() - started > 5000) { collections_complete = 0; break; }
        if (!collect(&specs[index], pid, ntohs(address.sin_port), ntohs(client_address.sin_port))) collections_complete = 0;
    }
    option_bytes = sizeof(acceptconn);
    if (getsockopt(listener, SOL_SOCKET, SO_ACCEPTCONN, (char *)&acceptconn, &option_bytes) != 0 || acceptconn != 1) goto cleanup;
    printf("{\"kind\":\"collection_end\",\"complete\":%s,\"so_acceptconn_after\":%d,"
           "\"elapsed_ms\":%llu,\"state_values_never_changed\":true}\n",
           collections_complete ? "true" : "false", acceptconn, GetTickCount64() - started);
    exit_code = collections_complete ? 0 : 3;
cleanup:
    if (exit_code == 1) fprintf(stderr, "collection setup failed, WSA error %d, native error %lu\n", WSAGetLastError(), GetLastError());
    if (token) CloseHandle(token);
    if (accepted != INVALID_SOCKET) closesocket(accepted);
    if (client != INVALID_SOCKET) closesocket(client);
    if (listener != INVALID_SOCKET) closesocket(listener);
    WSACleanup();
    puts("{\"kind\":\"cleanup\",\"owned_socket_close_attempted\":true}");
    return exit_code;
}

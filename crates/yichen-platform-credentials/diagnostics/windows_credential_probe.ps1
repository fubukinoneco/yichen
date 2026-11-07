[CmdletBinding()]
param(
    [switch]$CompileOnly,
    [switch]$ProbeWrites,
    [switch]$MinimalMetadata,
    [switch]$MetadataIsolation,
    [switch]$CommentIsolation,
    [switch]$MetadataCombinations,
    [switch]$OptionalPointerMatrix,
    [string]$OutputPath
)

$ErrorActionPreference = 'Stop'

if ($CompileOnly -and $ProbeWrites) {
    throw 'CompileOnly and ProbeWrites are mutually exclusive.'
}
if ($MinimalMetadata -and -not $ProbeWrites) {
    throw 'MinimalMetadata requires the explicit ProbeWrites switch.'
}
if ($MetadataIsolation -and (-not $ProbeWrites -or $MinimalMetadata)) {
    throw 'MetadataIsolation requires ProbeWrites and cannot be combined with MinimalMetadata.'
}
if ($CommentIsolation -and (-not $ProbeWrites -or $MinimalMetadata -or $MetadataIsolation)) {
    throw 'CommentIsolation requires ProbeWrites and cannot be combined with other probe modes.'
}
if ($MetadataCombinations -and (-not $ProbeWrites -or $MinimalMetadata -or $MetadataIsolation -or $CommentIsolation)) {
    throw 'MetadataCombinations requires ProbeWrites and cannot be combined with other probe modes.'
}
if ($OptionalPointerMatrix -and (-not $ProbeWrites -or $MinimalMetadata -or $MetadataIsolation -or $CommentIsolation -or $MetadataCombinations)) {
    throw 'OptionalPointerMatrix requires ProbeWrites and cannot be combined with other probe modes.'
}

$resolvedOutput = $null
if ($OutputPath) {
    $repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    $validationRoot = [IO.Path]::Combine($repoRoot, '.validation') + [IO.Path]::DirectorySeparatorChar
    $resolvedOutput = [IO.Path]::GetFullPath($OutputPath)
    if (-not $resolvedOutput.StartsWith($validationRoot, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Diagnostic output must remain inside this checkout .validation directory.'
    }
    if (Test-Path -LiteralPath $resolvedOutput) { throw 'Refusing to overwrite prior diagnostic evidence.' }
}

# This diagnostic has no enumeration API and never accepts a credential name.
$source = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.Principal;

namespace YichenCredentialDiagnostic {
    public static class NativeProbe {
        [StructLayout(LayoutKind.Sequential)]
        private struct FileTime { public uint Low; public uint High; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Credential {
            public uint Flags;
            public uint Type;
            public IntPtr TargetName;
            public IntPtr Comment;
            public FileTime LastWritten;
            public uint CredentialBlobSize;
            public IntPtr CredentialBlob;
            public uint Persist;
            public uint AttributeCount;
            public IntPtr Attributes;
            public IntPtr TargetAlias;
            public IntPtr UserName;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct Luid { public uint Low; public int High; }

        [StructLayout(LayoutKind.Sequential)]
        private struct TokenStatistics {
            public Luid TokenId;
            public Luid AuthenticationId;
            public long ExpirationTime;
            public uint TokenType;
            public uint ImpersonationLevel;
            public uint DynamicCharged;
            public uint DynamicAvailable;
            public uint GroupCount;
            public uint PrivilegeCount;
            public Luid ModifiedId;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct UnicodeString {
            public ushort Length;
            public ushort MaximumLength;
            public IntPtr Buffer;
        }

        // Only read the fixed prefix; no SID, account, domain or profile is decoded.
        [StructLayout(LayoutKind.Sequential)]
        private struct LogonSessionPrefix {
            public uint Size;
            public Luid LogonId;
            public UnicodeString UserName;
            public UnicodeString LogonDomain;
            public UnicodeString AuthenticationPackage;
            public uint LogonType;
            public uint Session;
            public IntPtr Sid;
        }

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredWriteW(ref Credential credential, uint flags);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredReadW(IntPtr target, uint type, uint flags, out IntPtr credential);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredDeleteW(IntPtr target, uint type, uint flags);

        [DllImport("advapi32.dll", ExactSpelling = true)]
        private static extern void CredFree(IntPtr buffer);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredGetSessionTypes(uint count, [Out] uint[] maximumPersist);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool GetTokenInformation(IntPtr token, uint infoClass,
            IntPtr information, uint informationLength, out uint returnLength);

        [DllImport("advapi32.dll", ExactSpelling = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool IsTokenRestricted(IntPtr token);

        [DllImport("secur32.dll", ExactSpelling = true)]
        private static extern uint LsaGetLogonSessionData(ref Luid logonId, out IntPtr sessionData);

        [DllImport("secur32.dll", ExactSpelling = true)]
        private static extern uint LsaFreeReturnBuffer(IntPtr buffer);

        public static Dictionary<string, object> CheckLayout() {
            int size = Marshal.SizeOf(typeof(Credential));
            int blobOffset = Marshal.OffsetOf(typeof(Credential), "CredentialBlob").ToInt32();
            if (IntPtr.Size != 8 || size != 80 || blobOffset != 40 ||
                Marshal.OffsetOf(typeof(Credential), "Persist").ToInt32() != 48 ||
                Marshal.OffsetOf(typeof(Credential), "UserName").ToInt32() != 72 ||
                Marshal.SizeOf(typeof(TokenStatistics)) != 56 ||
                Marshal.OffsetOf(typeof(LogonSessionPrefix), "LogonType").ToInt32() != 64) {
                throw new InvalidOperationException("Unexpected native x64 layout; no probe performed.");
            }
            return new Dictionary<string, object> {
                { "process_bits", IntPtr.Size * 8 }, { "credential_struct_bytes", size },
                { "blob_pointer_offset", blobOffset }, { "layout_valid", true }
            };
        }

        private static uint TokenNumber(IntPtr token, uint infoClass) {
            IntPtr buffer = Marshal.AllocHGlobal(4);
            try {
                uint returned;
                bool ok = GetTokenInformation(token, infoClass, buffer, 4, out returned);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                if (!ok || returned != 4) {
                    throw new InvalidOperationException("Token numeric query failed: " + code);
                }
                return unchecked((uint)Marshal.ReadInt32(buffer));
            } finally { Marshal.FreeHGlobal(buffer); }
        }

        public static Dictionary<string, object> InspectContext() {
            var result = CheckLayout();
            result.Add("os_version", Environment.OSVersion.Version.ToString());
            result.Add("user_interactive", Environment.UserInteractive);
            using (WindowsIdentity identity = WindowsIdentity.GetCurrent()) {
                IntPtr token = identity.Token;
                result.Add("identity_is_system", identity.IsSystem);
                result.Add("identity_is_anonymous", identity.IsAnonymous);
                result.Add("impersonation_level", identity.ImpersonationLevel.ToString());
                result.Add("token_restricted", IsTokenRestricted(token));
                result.Add("token_elevated", TokenNumber(token, 20) != 0);
                result.Add("token_elevation_type", TokenNumber(token, 18));
                result.Add("token_app_container", TokenNumber(token, 29) != 0);
                uint tokenSession = TokenNumber(token, 12);
                result.Add("token_session_nonzero", tokenSession != 0);
                IntPtr statisticsBuffer = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(TokenStatistics)));
                try {
                    uint returned;
                    bool ok = GetTokenInformation(token, 10, statisticsBuffer,
                        (uint)Marshal.SizeOf(typeof(TokenStatistics)), out returned);
                    int code = ok ? 0 : Marshal.GetLastWin32Error();
                    if (!ok || returned != Marshal.SizeOf(typeof(TokenStatistics))) {
                        throw new InvalidOperationException("Token statistics query failed: " + code);
                    }
                    TokenStatistics stats = (TokenStatistics)Marshal.PtrToStructure(statisticsBuffer, typeof(TokenStatistics));
                    result.Add("token_type", stats.TokenType);
                    IntPtr data;
                    uint status = LsaGetLogonSessionData(ref stats.AuthenticationId, out data);
                    result.Add("own_logon_query_ntstatus", status);
                    if (status == 0 && data != IntPtr.Zero) {
                        try {
                            if (unchecked((uint)Marshal.ReadInt32(data)) < Marshal.SizeOf(typeof(LogonSessionPrefix))) {
                                throw new InvalidOperationException("Logon prefix not available.");
                            }
                            LogonSessionPrefix logon = (LogonSessionPrefix)Marshal.PtrToStructure(data, typeof(LogonSessionPrefix));
                            result.Add("logon_type", logon.LogonType);
                            result.Add("logon_session_matches_token", logon.Session == tokenSession);
                        } finally { LsaFreeReturnBuffer(data); }
                    }
                } finally { Marshal.FreeHGlobal(statisticsBuffer); }
            }
            uint[] maximum = new uint[7];
            bool sessionOk = CredGetSessionTypes((uint)maximum.Length, maximum);
            int sessionCode = sessionOk ? 0 : Marshal.GetLastWin32Error();
            result.Add("session_types_ok", sessionOk);
            result.Add("session_types_windows_code", sessionCode);
            if (sessionOk) result.Add("generic_maximum_persist", maximum[1]);
            return result;
        }

        private static int Read(IntPtr target, out IntPtr pointer) {
            bool ok = CredReadW(target, 1, 0, out pointer);
            return ok ? 0 : Marshal.GetLastWin32Error();
        }

        public static Dictionary<string, object> Probe(uint persist, string metadata, int blobBytes) {
            if (persist < 1 || persist > 3) throw new ArgumentOutOfRangeException("persist");
            if (blobBytes != 0 && blobBytes != 32) throw new ArgumentOutOfRangeException("blobBytes");
            bool pointerMatrix = metadata == "pointer_null_61" || metadata == "pointer_empty_61" ||
                metadata == "pointer_null_73" || metadata == "pointer_empty_73";
            if (!pointerMatrix && metadata != "keyring" && metadata != "minimal" && metadata != "user_only" &&
                metadata != "comment_only" && metadata != "alias_only" && metadata != "long_target_only" &&
                metadata != "comment_127" && metadata != "comment_128" && metadata != "comment_164" &&
                metadata != "keyring_short_comment" && metadata != "keyring_empty_comment" &&
                metadata != "keyring_empty_user_comment" && metadata != "keyring_no_alias_short_comment" &&
                metadata != "long_target_user" && metadata != "long_target_short_comment") {
                throw new ArgumentOutOfRangeException("metadata");
            }
            string id = Guid.NewGuid().ToString("N");
            string service = "yichen.synthetic.credentials." + id;
            string standardUser = "device." + id;
            string standardTarget = standardUser + "." + service;
            bool fullShape = metadata == "keyring" || metadata == "keyring_short_comment" ||
                metadata == "keyring_empty_comment" || metadata == "keyring_empty_user_comment" ||
                metadata == "keyring_no_alias_short_comment";
            bool includeUser = fullShape || metadata == "user_only" || metadata == "long_target_user";
            bool includeComment = fullShape || metadata == "comment_only" || metadata.StartsWith("comment_") ||
                metadata == "long_target_short_comment";
            bool includeAlias = (fullShape && metadata != "keyring_no_alias_short_comment") || metadata == "alias_only";
            bool longTarget = fullShape || metadata == "long_target_only" || metadata == "long_target_user" ||
                metadata == "long_target_short_comment";
            string user = includeUser ? standardUser : "";
            string target = longTarget ? standardTarget : service;
            string comment = includeComment ? standardUser + "@" + service + ":" + standardTarget + " (keyring v3.6.1)" : "";
            if (metadata == "comment_127") comment = new string('a', 127);
            if (metadata == "comment_128") comment = new string('a', 128);
            if (metadata == "comment_164") comment = new string('a', 164);
            if (metadata == "keyring_short_comment" || metadata == "keyring_no_alias_short_comment" ||
                metadata == "long_target_short_comment") comment = "Yichen protected secret";
            if (metadata == "keyring_empty_comment" || metadata == "keyring_empty_user_comment") comment = "";
            if (metadata == "keyring_empty_user_comment") user = "";
            if (pointerMatrix) {
                int targetChars = metadata.EndsWith("_73") ? 73 : 61;
                target = "f14.pointer.synthetic.".PadRight(targetChars - id.Length, 'x') + id;
                includeUser = includeComment = includeAlias = metadata.StartsWith("pointer_empty_");
                user = comment = "";
            }
            if (comment.Length > 256 || target.Length > 32767 || user.Length > 513) {
                throw new InvalidOperationException("Synthetic metadata exceeds SDK limits.");
            }
            var result = new Dictionary<string, object> {
                { "persist", persist }, { "type", 1 }, { "flags", 0 },
                { "production_namespace", false }, { "blob_bytes", blobBytes },
                { "metadata", metadata }, { "optional_metadata_null", !includeUser && !includeComment && !includeAlias },
                { "username_pointer_null", !includeUser }, { "comment_pointer_null", !includeComment },
                { "alias_pointer_null", !includeAlias },
                { "username_chars", user.Length }, { "target_chars", target.Length },
                { "comment_chars", comment.Length }, { "cleanup_complete", false }
            };
            IntPtr targetPointer = Marshal.StringToCoTaskMemUni(target);
            IntPtr commentPointer = IntPtr.Zero;
            IntPtr userPointer = IntPtr.Zero;
            IntPtr aliasPointer = IntPtr.Zero;
            IntPtr blobPointer = IntPtr.Zero;
            bool writeAttempted = false;
            try {
                IntPtr existing;
                int before = Read(targetPointer, out existing);
                if (before == 0) CredFree(existing);
                result.Add("before_read_windows_code", before);
                if (before != 1168) {
                    result.Add("stopped_before_write", true);
                    return result;
                }
                if (includeComment) commentPointer = Marshal.StringToCoTaskMemUni(comment);
                if (includeUser) userPointer = Marshal.StringToCoTaskMemUni(user);
                if (includeAlias) aliasPointer = Marshal.StringToCoTaskMemUni("");
                if (blobBytes != 0) {
                    blobPointer = Marshal.AllocHGlobal(blobBytes);
                    for (int i = 0; i < blobBytes; i++) Marshal.WriteByte(blobPointer, i, 42);
                }
                var credential = new Credential {
                    Type = 1, TargetName = targetPointer, Comment = commentPointer,
                    CredentialBlobSize = (uint)blobBytes, CredentialBlob = blobPointer, Persist = persist,
                    TargetAlias = aliasPointer, UserName = userPointer
                };
                Stopwatch timer = Stopwatch.StartNew();
                writeAttempted = true;
                bool writeOk = CredWriteW(ref credential, 0);
                int writeCode = writeOk ? 0 : Marshal.GetLastWin32Error();
                timer.Stop();
                result.Add("write_ok", writeOk);
                result.Add("write_windows_code", writeCode);
                result.Add("write_elapsed_ms", timer.ElapsedMilliseconds);
                if (writeOk) {
                    IntPtr stored;
                    int readCode = Read(targetPointer, out stored);
                    result.Add("after_write_read_windows_code", readCode);
                    if (readCode == 0) {
                        try {
                            Credential read = (Credential)Marshal.PtrToStructure(stored, typeof(Credential));
                            bool matches = read.CredentialBlobSize == blobBytes && (blobBytes == 0 || read.CredentialBlob != IntPtr.Zero);
                            if (matches && blobBytes != 0) {
                                for (int i = 0; i < blobBytes; i++) {
                                    if (Marshal.ReadByte(read.CredentialBlob, i) != 42) matches = false;
                                }
                            }
                            result.Add("synthetic_payload_matches", matches);
                            result.Add("stored_persist_matches", read.Persist == persist);
                        } finally { CredFree(stored); }
                    }
                }
            } finally {
                if (writeAttempted) {
                    bool deleted = CredDeleteW(targetPointer, 1, 0);
                    int deleteCode = deleted ? 0 : Marshal.GetLastWin32Error();
                    result.Add("cleanup_delete_windows_code", deleteCode);
                    IntPtr after;
                    int absentCode = Read(targetPointer, out after);
                    if (absentCode == 0) CredFree(after);
                    result.Add("cleanup_verify_windows_code", absentCode);
                    result.Add("cleanup_attempts", 1);
                    result["cleanup_complete"] = (deleted || deleteCode == 1168) && absentCode == 1168;
                }
                if (blobPointer != IntPtr.Zero) {
                    for (int i = 0; i < blobBytes; i++) Marshal.WriteByte(blobPointer, i, 0);
                    Marshal.FreeHGlobal(blobPointer);
                }
                if (aliasPointer != IntPtr.Zero) Marshal.FreeCoTaskMem(aliasPointer);
                if (userPointer != IntPtr.Zero) Marshal.FreeCoTaskMem(userPointer);
                if (commentPointer != IntPtr.Zero) Marshal.FreeCoTaskMem(commentPointer);
                Marshal.FreeCoTaskMem(targetPointer);
            }
            return result;
        }
    }
}
'@

Add-Type -TypeDefinition $source -Language CSharp
if ($CompileOnly) {
    [YichenCredentialDiagnostic.NativeProbe]::CheckLayout() | ConvertTo-Json -Depth 6
    exit 0
}

$report = [ordered]@{
    kind = 'f14_direct_win32_credential_diagnostic'
    schema_version = 1
    observed_at_utc = [DateTime]::UtcNow.ToString('o')
    api = 'Advapi32.CredWriteW'
    credential_names_emitted = $false
    credential_enumeration = $false
    production_namespace = $false
    writes_explicitly_enabled = [bool]$ProbeWrites
    mode = $(if ($OptionalPointerMatrix) { 'optional_null_vs_empty_pointer_and_target_length' } elseif ($MetadataCombinations) { 'metadata_interaction_and_empty_comment_comparison' } elseif ($CommentIsolation) { 'comment_boundary_and_minimal_fix_comparison' } elseif ($MetadataIsolation) { 'single_variable_metadata_isolation' } elseif ($MinimalMetadata) { 'minimal_metadata_payload_comparison' } else { 'keyring_metadata_persistence_comparison' })
    context = [YichenCredentialDiagnostic.NativeProbe]::InspectContext()
    probes = @()
}

if ($ProbeWrites) {
    if ($OptionalPointerMatrix) {
        foreach ($metadata in @('pointer_null_61', 'pointer_empty_61', 'pointer_null_73', 'pointer_empty_73')) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe(3, $metadata, 32)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    } elseif ($MetadataCombinations) {
        foreach ($metadata in @('keyring_empty_comment', 'keyring_no_alias_short_comment', 'long_target_user', 'long_target_short_comment', 'keyring_empty_user_comment')) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe(3, $metadata, 32)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    } elseif ($CommentIsolation) {
        foreach ($metadata in @('comment_127', 'comment_128', 'comment_164', 'keyring_short_comment')) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe(3, $metadata, 32)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    } elseif ($MetadataIsolation) {
        foreach ($metadata in @('user_only', 'comment_only', 'alias_only', 'long_target_only')) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe(3, $metadata, 32)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    } elseif ($MinimalMetadata) {
        foreach ($blobBytes in @(32, 0)) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe(3, 'minimal', $blobBytes)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    } else {
        foreach ($persist in @(3, 2, 1)) {
            $probe = [YichenCredentialDiagnostic.NativeProbe]::Probe($persist, 'keyring', 32)
            $report.probes += $probe
            if (-not $probe.cleanup_complete) { break }
        }
    }
}

$json = $report | ConvertTo-Json -Depth 8
if ($resolvedOutput) {
    $null = New-Item -ItemType Directory -Path ([IO.Path]::GetDirectoryName($resolvedOutput)) -Force
    [IO.File]::WriteAllText($resolvedOutput, $json + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))
}
$json
$expectedProbes = $(if ($MetadataCombinations) { 5 } elseif ($OptionalPointerMatrix -or $MetadataIsolation -or $CommentIsolation) { 4 } elseif ($MinimalMetadata) { 2 } else { 3 })
if ($ProbeWrites -and ($report.probes.Count -ne $expectedProbes -or @($report.probes | Where-Object {
    -not $_.write_ok -or -not $_.synthetic_payload_matches -or -not $_.stored_persist_matches -or -not $_.cleanup_complete
}).Count -ne 0)) { exit 2 }

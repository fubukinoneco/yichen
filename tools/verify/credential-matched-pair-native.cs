using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Yichen.CredentialDesktopDiagnostic
{
    public static class MatchedPairNative
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct FileTime { public uint Low; public uint High; }

        // Same x64 CREDENTIALW layout as the existing windows_credential_probe.ps1.
        [StructLayout(LayoutKind.Sequential)]
        private struct Credential
        {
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

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredReadW(IntPtr target, uint type, uint flags, out IntPtr credential);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredWriteW(ref Credential credential, uint flags);

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredDeleteW(IntPtr target, uint type, uint flags);

        [DllImport("advapi32.dll", ExactSpelling = true)]
        private static extern void CredFree(IntPtr credential);

        public static string Target(Guid nonce)
        {
            if (nonce == Guid.Empty) throw new ArgumentException("A fresh request nonce is required.");
            string id = nonce.ToString("N");
            return "device." + id + ".yichen.synthetic.credentials." + id;
        }

        // The same fixed buffer construction is used by the pure shape check and the actual write.
        private sealed class CredentialBuffer : IDisposable
        {
            public Credential Value;

            public CredentialBuffer(Guid nonce)
            {
                try
                {
                    Value.TargetName = Marshal.StringToCoTaskMemUni(Target(nonce));
                    Value.UserName = Marshal.StringToCoTaskMemUni("");
                    Value.Comment = Marshal.StringToCoTaskMemUni("");
                    Value.TargetAlias = Marshal.StringToCoTaskMemUni("");
                    Value.CredentialBlob = Marshal.AllocHGlobal(32);
                    for (int i = 0; i < 32; i++) Marshal.WriteByte(Value.CredentialBlob, i, 42);
                    Value.CredentialBlobSize = 32;
                    Value.Type = 1;
                    Value.Persist = 3;
                }
                catch { Dispose(); throw; }
            }

            public void Dispose()
            {
                if (Value.CredentialBlob != IntPtr.Zero)
                {
                    for (int i = 0; i < 32; i++) Marshal.WriteByte(Value.CredentialBlob, i, 0);
                    Marshal.FreeHGlobal(Value.CredentialBlob);
                    Value.CredentialBlob = IntPtr.Zero;
                }
                if (Value.TargetAlias != IntPtr.Zero) { Marshal.FreeCoTaskMem(Value.TargetAlias); Value.TargetAlias = IntPtr.Zero; }
                if (Value.Comment != IntPtr.Zero) { Marshal.FreeCoTaskMem(Value.Comment); Value.Comment = IntPtr.Zero; }
                if (Value.UserName != IntPtr.Zero) { Marshal.FreeCoTaskMem(Value.UserName); Value.UserName = IntPtr.Zero; }
                if (Value.TargetName != IntPtr.Zero) { Marshal.FreeCoTaskMem(Value.TargetName); Value.TargetName = IntPtr.Zero; }
            }
        }

        public static Dictionary<string, object> CheckShape(Guid nonce)
        {
            if (IntPtr.Size != 8 || Marshal.SizeOf(typeof(Credential)) != 80 ||
                Marshal.OffsetOf(typeof(Credential), "CredentialBlob").ToInt32() != 40 ||
                Marshal.OffsetOf(typeof(Credential), "Persist").ToInt32() != 48 ||
                Marshal.OffsetOf(typeof(Credential), "UserName").ToInt32() != 72 || Target(nonce).Length != 101)
                throw new InvalidOperationException("Unexpected credential layout or fixed target shape.");
            using (var buffer = new CredentialBuffer(nonce))
            {
                Credential value = buffer.Value;
                bool emptyStrings = value.UserName != IntPtr.Zero && value.Comment != IntPtr.Zero &&
                    value.TargetAlias != IntPtr.Zero && Marshal.ReadInt16(value.UserName) == 0 &&
                    Marshal.ReadInt16(value.Comment) == 0 && Marshal.ReadInt16(value.TargetAlias) == 0;
                if (!emptyStrings) throw new InvalidOperationException("Fixed empty UTF16 pointers are invalid.");
                return new Dictionary<string, object> {
                    { "credential_struct_bytes", Marshal.SizeOf(typeof(Credential)) },
                    { "target_chars", Target(nonce).Length }, { "type", value.Type }, { "persist", value.Persist },
                    { "flags", value.Flags }, { "last_written_zero", value.LastWritten.Low == 0 && value.LastWritten.High == 0 },
                    { "blob_bytes", value.CredentialBlobSize }, { "attribute_count", value.AttributeCount },
                    { "attributes_pointer_null", value.Attributes == IntPtr.Zero },
                    { "username_chars", 0 }, { "comment_chars", 0 }, { "alias_chars", 0 },
                    { "username_pointer_null", false }, { "comment_pointer_null", false }, { "alias_pointer_null", false },
                    { "empty_utf16_terminators_valid", emptyStrings }, { "production_namespace", false }
                };
            }
        }

        private static Dictionary<string, object> Result(string api, bool ok, int code)
        {
            return new Dictionary<string, object> {
                { "api", api }, { "api_returned", true }, { "ok", ok }, { "windows_code", code }
            };
        }

        public static Dictionary<string, object> ReadPresence(Guid nonce)
        {
            IntPtr target = Marshal.StringToCoTaskMemUni(Target(nonce));
            IntPtr credential = IntPtr.Zero;
            bool ok = false;
            try
            {
                ok = CredReadW(target, 1, 0, out credential);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                return Result("CredReadW", ok, code);
            }
            finally
            {
                if (ok && credential != IntPtr.Zero) CredFree(credential);
                Marshal.FreeCoTaskMem(target);
            }
        }

        public static Dictionary<string, object> WriteMatched(Guid nonce)
        {
            using (var buffer = new CredentialBuffer(nonce))
            {
                Stopwatch timer = Stopwatch.StartNew();
                bool ok = CredWriteW(ref buffer.Value, 0);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                timer.Stop();
                var result = Result("CredWriteW", ok, code);
                result.Add("elapsed_ms", timer.ElapsedMilliseconds);
                return result;
            }
        }

        public static Dictionary<string, object> DeleteOwned(Guid nonce)
        {
            IntPtr target = Marshal.StringToCoTaskMemUni(Target(nonce));
            try
            {
                bool ok = CredDeleteW(target, 1, 0);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                return Result("CredDeleteW", ok, code);
            }
            finally { Marshal.FreeCoTaskMem(target); }
        }
    }
}

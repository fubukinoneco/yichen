using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Yichen.CredentialDesktopDiagnostic
{
    public static class NeutralPairNative
    {
        private const string SyntheticUser = "neutral-test-user";
        private const string SyntheticValue = "NeutralPair12345";

        [StructLayout(LayoutKind.Sequential)]
        private struct FileTime { public uint Low; public uint High; }

        // Layout and signatures match diagnostics/windows_credential_probe.ps1.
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

        public static bool CheckLayout()
        {
            if (IntPtr.Size != 8 || Marshal.SizeOf(typeof(Credential)) != 80 ||
                Marshal.OffsetOf(typeof(Credential), "CredentialBlob").ToInt32() != 40 ||
                Marshal.OffsetOf(typeof(Credential), "Persist").ToInt32() != 48 ||
                Marshal.OffsetOf(typeof(Credential), "UserName").ToInt32() != 72 ||
                Encoding.Unicode.GetByteCount(SyntheticValue) != 32)
                throw new InvalidOperationException("Unexpected x64 credential layout or synthetic size.");
            return true;
        }

        public static string Target(Guid requestId, bool direct)
        {
            if (requestId == Guid.Empty) throw new ArgumentException("A request nonce is required.");
            return "neutral-credential-" + (direct ? "b." : "a.") + requestId.ToString("N");
        }

        public static string[] CmdkeyArguments(Guid requestId)
        {
            return new string[] { "/generic:" + Target(requestId, false),
                "/user:" + SyntheticUser, "/pass:" + SyntheticValue };
        }

        private static Dictionary<string, object> NativeResult(string api, bool ok, int code)
        {
            return new Dictionary<string, object> {
                { "api", api }, { "api_returned", true }, { "ok", ok }, { "windows_code", code }
            };
        }

        private static int TextLength(IntPtr pointer, int maximum)
        {
            if (pointer == IntPtr.Zero) return 0;
            for (int count = 0; count <= maximum; count++)
                if (Marshal.ReadInt16(pointer, count * 2) == 0) return count;
            throw new InvalidOperationException("Metadata text exceeds the documented field limit.");
        }

        private static Dictionary<string, object> Read(Guid requestId, bool direct, bool metadata)
        {
            IntPtr target = Marshal.StringToCoTaskMemUni(Target(requestId, direct));
            IntPtr credential = IntPtr.Zero;
            bool ok = false;
            try
            {
                ok = CredReadW(target, 1, 0, out credential);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                var result = NativeResult("CredReadW", ok, code);
                result.Add("metadata_available", false);
                if (ok && metadata)
                {
                    try
                    {
                        Credential value = (Credential)Marshal.PtrToStructure(credential, typeof(Credential));
                        result.Add("metadata", new Dictionary<string, object> {
                            { "type", value.Type }, { "persist", value.Persist }, { "flags", value.Flags },
                            { "blob_bytes", value.CredentialBlobSize }, { "attribute_count", value.AttributeCount },
                            { "username_chars", TextLength(value.UserName, 513) },
                            { "comment_chars", TextLength(value.Comment, 256) },
                            { "alias_chars", TextLength(value.TargetAlias, 32767) },
                            { "username_pointer_null", value.UserName == IntPtr.Zero },
                            { "comment_pointer_null", value.Comment == IntPtr.Zero },
                            { "alias_pointer_null", value.TargetAlias == IntPtr.Zero }
                        });
                        result["metadata_available"] = true;
                    }
                    catch (Exception error) { result.Add("metadata_exception_type", error.GetType().FullName); }
                }
                return result;
            }
            finally
            {
                if (ok && credential != IntPtr.Zero) CredFree(credential);
                Marshal.FreeCoTaskMem(target);
            }
        }

        public static Dictionary<string, object> ReadPresence(Guid requestId, bool direct)
        {
            // Prechecks and absence verification never decode an existing credential.
            return Read(requestId, direct, false);
        }

        public static Dictionary<string, object> ReadCmdkeyMetadata(Guid requestId)
        {
            return Read(requestId, false, true);
        }

        public static Dictionary<string, object> WriteDirect(Guid requestId)
        {
            byte[] bytes = Encoding.Unicode.GetBytes(SyntheticValue);
            IntPtr target = IntPtr.Zero;
            IntPtr user = IntPtr.Zero;
            IntPtr blob = IntPtr.Zero;
            try
            {
                target = Marshal.StringToCoTaskMemUni(Target(requestId, true));
                user = Marshal.StringToCoTaskMemUni(SyntheticUser);
                blob = Marshal.AllocHGlobal(bytes.Length);
                Marshal.Copy(bytes, 0, blob, bytes.Length);
                Credential credential = new Credential {
                    Flags = 0, Type = 1, TargetName = target, Comment = IntPtr.Zero,
                    CredentialBlobSize = (uint)bytes.Length, CredentialBlob = blob, Persist = 3,
                    AttributeCount = 0, Attributes = IntPtr.Zero, TargetAlias = IntPtr.Zero, UserName = user
                };
                bool ok = CredWriteW(ref credential, 0);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                return NativeResult("CredWriteW", ok, code);
            }
            finally
            {
                if (blob != IntPtr.Zero)
                {
                    for (int i = 0; i < bytes.Length; i++) Marshal.WriteByte(blob, i, 0);
                    Marshal.FreeHGlobal(blob);
                }
                Array.Clear(bytes, 0, bytes.Length);
                if (user != IntPtr.Zero) Marshal.FreeCoTaskMem(user);
                if (target != IntPtr.Zero) Marshal.FreeCoTaskMem(target);
            }
        }

        public static Dictionary<string, object> DeleteOwned(Guid requestId, bool direct)
        {
            IntPtr target = Marshal.StringToCoTaskMemUni(Target(requestId, direct));
            try
            {
                bool ok = CredDeleteW(target, 1, 0);
                int code = ok ? 0 : Marshal.GetLastWin32Error();
                return NativeResult("CredDeleteW", ok, code);
            }
            finally { Marshal.FreeCoTaskMem(target); }
        }
    }
}

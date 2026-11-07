using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Yichen.CredentialDesktopDiagnostic
{
    public static class ProjectInventoryNative
    {
        private const string ExcludedTarget = "device." + "1de404504d64734167a168b69d1fbd4a" + ".yichen.protected.secret.v1";
        private const int TypeOffset = 4;
        private const int TargetNameOffset = 8;

        [DllImport("advapi32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CredEnumerateW(IntPtr filter, uint flags, out uint count, out IntPtr credentials);

        [DllImport("advapi32.dll", ExactSpelling = true)]
        private static extern void CredFree(IntPtr credentials);

        public static bool CheckLayout()
        {
            if (IntPtr.Size != 8) throw new InvalidOperationException("This fixed prefix layout requires x64.");
            return true;
        }

        private static Dictionary<string, object>[] SelectCandidates(IntPtr pointers, uint count)
        {
            var selected = new List<Dictionary<string, object>>();
            for (uint index = 0; index < count; index++)
            {
                IntPtr row = Marshal.ReadIntPtr(pointers, checked((int)(index * (uint)IntPtr.Size)));
                if (row == IntPtr.Zero) throw new InvalidOperationException("A credential prefix is unavailable.");
                IntPtr namePointer = Marshal.ReadIntPtr(row, TargetNameOffset);
                if (namePointer == IntPtr.Zero) throw new InvalidOperationException("A credential name is unavailable.");
                string name = Marshal.PtrToStringUni(namePointer);
                if (String.Equals(name, ExcludedTarget, StringComparison.OrdinalIgnoreCase)) continue;
                if (name.IndexOf("yichen", StringComparison.OrdinalIgnoreCase) < 0) continue;
                uint type = unchecked((uint)Marshal.ReadInt32(row, TypeOffset));
                selected.Add(new Dictionary<string, object> { { "TargetName", name }, { "Type", type } });
            }
            return selected.ToArray();
        }

        public sealed class InventoryBuffer : IDisposable
        {
            private IntPtr buffer;
            private readonly uint count;
            private readonly bool ok;
            private readonly int code;
            private bool disposed;

            internal InventoryBuffer(bool apiOk, int windowsCode, uint returnedCount, IntPtr returnedBuffer)
            {
                ok = apiOk;
                code = windowsCode;
                count = returnedCount;
                buffer = returnedBuffer;
            }

            public Dictionary<string, object> ApiResult()
            {
                return new Dictionary<string, object> {
                    { "api", "CredEnumerateW" }, { "api_returned", true }, { "ok", ok }, { "windows_code", code },
                    { "windows_code_policy", "0 by convention on success; immediate GetLastWin32Error on failure." }
                };
            }

            public Dictionary<string, object>[] GetCandidates()
            {
                if (disposed || !ok) throw new InvalidOperationException("A successful live enumeration buffer is required.");
                if (count != 0 && buffer == IntPtr.Zero) throw new InvalidOperationException("The enumeration buffer is unavailable.");
                return SelectCandidates(buffer, count);
            }

            public void Dispose()
            {
                if (disposed) return;
                disposed = true;
                if (ok && buffer != IntPtr.Zero) CredFree(buffer);
                buffer = IntPtr.Zero;
            }
        }

        public static InventoryBuffer EnumerateOnce()
        {
            CheckLayout();
            uint count;
            IntPtr buffer;
            bool ok = CredEnumerateW(IntPtr.Zero, 0, out count, out buffer);
            int code = ok ? 0 : Marshal.GetLastWin32Error();
            return new InventoryBuffer(ok, code, count, buffer);
        }

        public static bool ValidateSyntheticSelection()
        {
            CheckLayout();
            string[] names = new string[] {
                "unrelated.synthetic.entry", "synthetic.YICHEN.candidate", ExcludedTarget,
                "another.yichen.candidate", ExcludedTarget.ToUpperInvariant()
            };
            uint[] types = new uint[] { 1, 2, 1, 7, 6 };
            IntPtr[] rows = new IntPtr[names.Length];
            IntPtr[] text = new IntPtr[names.Length];
            IntPtr pointers = Marshal.AllocHGlobal(names.Length * IntPtr.Size);
            try
            {
                for (int index = 0; index < names.Length; index++)
                {
                    // Only the 16-byte prefix exists; no username or blob fields are allocated.
                    rows[index] = Marshal.AllocHGlobal(16);
                    text[index] = Marshal.StringToCoTaskMemUni(names[index]);
                    Marshal.WriteInt32(rows[index], 0, unchecked((int)0xA5A5A5A5));
                    Marshal.WriteInt32(rows[index], TypeOffset, unchecked((int)types[index]));
                    Marshal.WriteIntPtr(rows[index], TargetNameOffset, text[index]);
                    Marshal.WriteIntPtr(pointers, index * IntPtr.Size, rows[index]);
                }
                var result = SelectCandidates(pointers, (uint)names.Length);
                if (result.Length != 2 || (string)result[0]["TargetName"] != names[1] || (uint)result[0]["Type"] != types[1] ||
                    (string)result[1]["TargetName"] != names[3] || (uint)result[1]["Type"] != types[3])
                    throw new InvalidOperationException("Synthetic name/type selection failed.");
                foreach (var row in result)
                    if (row.Count != 2 || !row.ContainsKey("TargetName") || !row.ContainsKey("Type"))
                        throw new InvalidOperationException("Unexpected output fields.");
                return true;
            }
            finally
            {
                for (int index = 0; index < names.Length; index++)
                {
                    if (text[index] != IntPtr.Zero) Marshal.FreeCoTaskMem(text[index]);
                    if (rows[index] != IntPtr.Zero) Marshal.FreeHGlobal(rows[index]);
                }
                Marshal.FreeHGlobal(pointers);
            }
        }
    }
}

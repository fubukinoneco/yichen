using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace YichenTestObservation {
    public sealed class ProcessMetadata {
        public uint pid;
        public uint parent_pid;
        public string name;
        public string executable;
        public string creation_ticks_utc;
        public bool image_available;
        public bool command_line_available;
        public bool command_scope_match;
        public bool creation_time_available;
        public bool same_snapshot_process;
        public bool alive;
    }

    public sealed class ProcessInventory {
        public bool snapshot_complete;
        public ProcessMetadata[] rows;
    }

    // Read-only metadata for test ownership checks. No process signals,
    // memory writes, privilege changes, WMI, services or application API.
    public static class NativeProcessMetadata {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct Entry {
            public uint size, usage, pid;
            public UIntPtr heap;
            public uint module, threads, parent_pid;
            public int priority;
            public uint flags;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string name;
        }
        [StructLayout(LayoutKind.Sequential)]
        private struct FileTime { public uint low, high; }
        [StructLayout(LayoutKind.Sequential)]
        private struct UnicodeString { public ushort length, maximum_length; public IntPtr buffer; }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint pid);
        [DllImport("kernel32.dll", EntryPoint = "Process32FirstW", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)] private static extern bool First(IntPtr snapshot, ref Entry entry);
        [DllImport("kernel32.dll", EntryPoint = "Process32NextW", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)] private static extern bool Next(IntPtr snapshot, ref Entry entry);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
        [DllImport("kernel32.dll", EntryPoint = "QueryFullProcessImageNameW", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)] private static extern bool ImageName(IntPtr process, uint flags, StringBuilder path, ref uint size);
        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)] private static extern bool GetProcessTimes(IntPtr process, out FileTime creation, out FileTime exit, out FileTime kernel, out FileTime user);
        [DllImport("kernel32.dll", SetLastError = true)] private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
        [DllImport("kernel32.dll")] [return: MarshalAs(UnmanagedType.Bool)] private static extern bool CloseHandle(IntPtr handle);
        [DllImport("ntdll.dll")] private static extern int NtQueryInformationProcess(IntPtr process, int information_class, IntPtr information, int length, out int returned_length);

        private static bool CommandScope(IntPtr process, string[] bases, out bool available) {
            available = false;
            int needed;
            NtQueryInformationProcess(process, 60, IntPtr.Zero, 0, out needed);
            if (needed < Marshal.SizeOf(typeof(UnicodeString)) || needed > 128 * 1024) return false;
            IntPtr memory = Marshal.AllocHGlobal(needed);
            try {
                int returned;
                if (NtQueryInformationProcess(process, 60, memory, needed, out returned) != 0) return false;
                if (returned < Marshal.SizeOf(typeof(UnicodeString)) || returned > needed) return false;
                UnicodeString text = (UnicodeString)Marshal.PtrToStructure(memory, typeof(UnicodeString));
                long start = memory.ToInt64(), content = text.buffer.ToInt64();
                if (text.length == 0 || (text.length & 1) != 0 || text.buffer == IntPtr.Zero
                    || content < start || content - start > needed || text.length > needed - (content - start)) return false;
                string command = Marshal.PtrToStringUni(text.buffer, text.length / 2);
                if (String.IsNullOrWhiteSpace(command)) return false;
                available = true;
                foreach (string basis in bases) {
                    if (command.IndexOf(basis, StringComparison.OrdinalIgnoreCase) >= 0) return true;
                }
                return false;
            } finally {
                // Command-line text is used only for scope classification and
                // is never returned, persisted or included in an exception.
                Marshal.FreeHGlobal(memory);
            }
        }

        private static ProcessMetadata Observe(Entry entry, long snapshot_started, string[] bases) {
            ProcessMetadata row = new ProcessMetadata();
            row.pid = entry.pid; row.parent_pid = entry.parent_pid; row.name = entry.name;
            IntPtr process = OpenProcess(0x00101000, false, entry.pid); // SYNCHRONIZE | QUERY_LIMITED_INFORMATION
            if (process == IntPtr.Zero) return row;
            try {
                uint size = 32768;
                StringBuilder path = new StringBuilder((int)size);
                if (ImageName(process, 0, path, ref size)) {
                    row.executable = path.ToString(); row.image_available = !String.IsNullOrWhiteSpace(row.executable);
                }
                FileTime creation, exit, kernel, user;
                if (GetProcessTimes(process, out creation, out exit, out kernel, out user)) {
                    long file_time = (long)(((ulong)creation.high << 32) | creation.low);
                    long ticks = DateTime.FromFileTimeUtc(file_time).Ticks;
                    row.creation_ticks_utc = ticks.ToString(CultureInfo.InvariantCulture);
                    row.creation_time_available = true;
                    row.same_snapshot_process = ticks <= snapshot_started && row.image_available
                        && String.Equals(Path.GetFileName(row.executable), entry.name, StringComparison.OrdinalIgnoreCase);
                }
                bool command_available;
                row.command_scope_match = CommandScope(process, bases, out command_available);
                row.command_line_available = command_available;
                row.alive = WaitForSingleObject(process, 0) == 258;
                return row;
            } finally { CloseHandle(process); }
        }

        public static ProcessInventory Snapshot(string[] bases) {
            if (IntPtr.Size != 8) throw new InvalidOperationException("test.readonly_process_requires_64bit_observer");
            long started = DateTime.UtcNow.Ticks;
            IntPtr snapshot = CreateToolhelp32Snapshot(2, 0);
            if (snapshot == new IntPtr(-1)) throw new InvalidOperationException("test.readonly_process_snapshot_unavailable");
            List<Entry> entries = new List<Entry>();
            try {
                Entry entry = new Entry(); entry.size = (uint)Marshal.SizeOf(typeof(Entry));
                if (!First(snapshot, ref entry)) throw new InvalidOperationException("test.readonly_process_snapshot_first_failed");
                do {
                    if (entries.Count >= 4096) throw new InvalidOperationException("test.readonly_process_snapshot_limit_exceeded");
                    entries.Add(entry); entry.size = (uint)Marshal.SizeOf(typeof(Entry));
                } while (Next(snapshot, ref entry));
                if (Marshal.GetLastWin32Error() != 18) throw new InvalidOperationException("test.readonly_process_snapshot_incomplete");
            } finally { CloseHandle(snapshot); }
            List<ProcessMetadata> rows = new List<ProcessMetadata>();
            foreach (Entry entry in entries) rows.Add(Observe(entry, started, bases));
            ProcessInventory inventory = new ProcessInventory();
            inventory.snapshot_complete = true; inventory.rows = rows.ToArray();
            return inventory;
        }
    }
}

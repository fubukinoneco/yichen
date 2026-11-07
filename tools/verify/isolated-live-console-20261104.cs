using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

public static class YichenIsolatedConsole20261104
{
    private const int StdInputHandle = -10;
    private const uint EchoInput = 0x0004;
    private const uint WaitObject = 0;
    private const uint WaitTimeout = 258;
    private const ushort KeyEvent = 0x0001;
    private const int MaxInputCharacters = 32768;
    private static int cancelRequested;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct KeyEventRecord
    {
        public int KeyDown;
        public ushort RepeatCount;
        public ushort VirtualKeyCode;
        public ushort VirtualScanCode;
        public char UnicodeChar;
        public uint ControlKeyState;
    }

    [StructLayout(LayoutKind.Explicit, Size = 20, CharSet = CharSet.Unicode)]
    private struct InputRecord
    {
        [FieldOffset(0)] public ushort EventType;
        [FieldOffset(4)] public KeyEventRecord Key;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GetStdHandle(int kind);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetConsoleMode(IntPtr handle, out uint mode);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetConsoleMode(IntPtr handle, uint mode);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool FlushConsoleInputBuffer(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);

    [DllImport("kernel32.dll", EntryPoint = "ReadConsoleInputW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ReadConsoleInput(IntPtr handle, [Out] InputRecord[] records, uint length, out uint read);

    private static bool EchoIsDisabled(IntPtr input)
    {
        uint mode;
        return GetConsoleMode(input, out mode) && (mode & EchoInput) == 0;
    }

    private static void Emit(string value)
    {
        Console.Out.WriteLine(value);
        Console.Out.Flush();
    }

    private static void CloseInput(Process child, ref bool closed)
    {
        if (closed) return;
        closed = true;
        try { child.StandardInput.Close(); } catch (IOException) { }
        catch (InvalidOperationException) { }
    }

    public static int Run(string executable, string[] arguments, string workingDirectory, bool probe)
    {
        IntPtr input = GetStdHandle(StdInputHandle);
        uint original = 0;
        bool modeOwned = false, childStarted = false, inputClosed = false, held = false;
        Process child = null;
        Task stdout = null, stderr = null;
        int exitCode = 2;
        string stage = "console_preflight";
        ConsoleCancelEventHandler onCancel = (sender, eventArgs) => {
            eventArgs.Cancel = true;
            Interlocked.Exchange(ref cancelRequested, 1);
        };
        try
        {
            if (!GetConsoleMode(input, out original))
            {
                Emit("{\"event\":\"console_guard_rejected\",\"code\":\"isolated_console.console_input_required\",\"child_started\":false}");
                return 2;
            }
            if (!SetConsoleMode(input, original & ~EchoInput))
            {
                Emit("{\"event\":\"console_guard_rejected\",\"code\":\"isolated_console.disable_echo_failed\",\"child_started\":false}");
                return 2;
            }
            modeOwned = true;
            if (!EchoIsDisabled(input) || !FlushConsoleInputBuffer(input))
            {
                Emit("{\"event\":\"console_guard_rejected\",\"code\":\"isolated_console.echo_verification_failed\",\"child_started\":false}");
                return 2;
            }

            stage = "console_cancel_handler";
            Console.CancelKeyPress += onCancel;
            stage = "child_specification";
            var start = new ProcessStartInfo(executable) {
                UseShellExecute = false, CreateNoWindow = true, WorkingDirectory = workingDirectory,
                RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
                StandardInputEncoding = new UTF8Encoding(false)
            };
            foreach (string argument in arguments) start.ArgumentList.Add(argument);
            child = new Process { StartInfo = start };
            stage = "child_start";
            if (!child.Start()) throw new InvalidOperationException();
            childStarted = true;
            stage = "child_stream_pumps";
            child.StandardInput.AutoFlush = true;
            stdout = child.StandardOutput.BaseStream.CopyToAsync(Console.OpenStandardOutput());
            stderr = child.StandardError.BaseStream.CopyToAsync(Console.OpenStandardError());
            if (!EchoIsDisabled(input)) throw new InvalidOperationException();
            Emit("{\"event\":\"console_input_ready\",\"echo_disabled_verified\":true,\"child_stdin\":\"private_pipe\",\"probe\":" + (probe ? "true" : "false") + "}");

            var records = new InputRecord[64];
            var line = new StringBuilder();
            stage = "console_input_loop";
            while (!child.HasExited)
            {
                if (Interlocked.Exchange(ref cancelRequested, 0) != 0)
                {
                    line.Clear(); CloseInput(child, ref inputClosed);
                    Emit("{\"event\":\"console_input_closed\",\"reason\":\"interrupt\",\"force_termination\":false}");
                }
                if (inputClosed) { Thread.Sleep(100); continue; }
                if (!EchoIsDisabled(input)) throw new InvalidOperationException();
                uint waited = WaitForSingleObject(input, 100);
                if (waited == WaitTimeout) continue;
                if (waited != WaitObject) throw new InvalidOperationException();
                uint count;
                if (!ReadConsoleInput(input, records, (uint)records.Length, out count)) throw new InvalidOperationException();
                for (int index = 0; index < count && !inputClosed; index++)
                {
                    InputRecord record = records[index];
                    if (record.EventType != KeyEvent || record.Key.KeyDown == 0) continue;
                    char character = record.Key.UnicodeChar;
                    int repeats = Math.Max(1, (int)record.Key.RepeatCount);
                    for (int repeat = 0; repeat < repeats && !inputClosed; repeat++)
                    {
                        if (character == '\0') continue;
                        if (character == '\u001a' || character == '\u0003')
                        {
                            line.Clear(); CloseInput(child, ref inputClosed);
                            Emit("{\"event\":\"console_input_closed\",\"reason\":\"console_eof\",\"force_termination\":false}");
                        }
                        else if (character == '\b') { if (line.Length > 0) line.Length--; }
                        else if (character == '\r' || character == '\n')
                        {
                            if (line.Length == 0) continue;
                            if (!EchoIsDisabled(input)) throw new InvalidOperationException();
                            child.StandardInput.WriteLine(line.ToString());
                            line.Clear();
                        }
                        else if (!Char.IsControl(character))
                        {
                            if (line.Length >= MaxInputCharacters) throw new InvalidOperationException();
                            line.Append(character);
                        }
                    }
                }
            }
            child.WaitForExit();
            CloseInput(child, ref inputClosed);
            bool drained = Task.WaitAll(new[] { stdout, stderr }, 30000);
            exitCode = drained ? child.ExitCode : 3;
            Emit("{\"event\":\"console_child_completed\",\"natural_exit_code\":" + child.ExitCode
                + ",\"output_eof_observed\":" + (drained ? "true" : "false") + ",\"force_termination\":false}");
        }
        catch (Exception error)
        {
            held = childStarted && child != null && !child.HasExited;
            Emit("{\"event\":\"console_guard_hold\",\"code\":\"isolated_console.transport_or_mode_failed\",\"child_started\":"
                + (childStarted ? "true" : "false") + ",\"original_child_retained\":" + (held ? "true" : "false")
                + ",\"stage\":\"" + stage + "\",\"exception_type\":\"" + error.GetType().Name
                + "\",\"hresult\":" + error.HResult + ",\"win32_error\":"
                + (error is Win32Exception ? ((Win32Exception)error).NativeErrorCode.ToString() : "null") + ",\"force_termination\":false}");
            if (held)
            {
                CloseInput(child, ref inputClosed);
                // Loss of input transport never grants authority to terminate an owned App.
                child.WaitForExit();
                if (stdout != null && stderr != null) Task.WaitAll(new[] { stdout, stderr }, 30000);
            }
            exitCode = 3;
        }
        finally
        {
            Console.CancelKeyPress -= onCancel;
            if (modeOwned)
            {
                uint restored;
                bool okay = SetConsoleMode(input, original) && GetConsoleMode(input, out restored) && restored == original;
                Emit("{\"event\":\"console_guard_restored\",\"original_mode_restored\":" + (okay ? "true" : "false") + "}");
                if (!okay) exitCode = 4;
            }
            if (child != null) child.Dispose();
        }
        return exitCode;
    }
}

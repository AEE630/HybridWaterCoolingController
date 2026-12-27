using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
using SidecarLhm.Runtime;

namespace SidecarLhm.Transport;

/// <summary>
/// The two byte operations both ends of a pipe need, on a handle. Factored out because the platform
/// target does not hand this project a way to adopt a pipe handle it created itself, and because the
/// server end and the client end must read and write with **the same** framing rules for the local
/// probe to mean anything.
/// </summary>
public static class PipeIo
{
    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool WriteFile(
        SafeFileHandle pipe, byte[] buffer, int count, out int written, IntPtr overlapped);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ReadFile(
        SafeFileHandle pipe, byte[] buffer, int count, out int read, IntPtr overlapped);

    /// Writes one whole NDJSON line. A short write is reported rather than retried, because the
    /// documented behavior of a full write quota is that the call **blocks**, and a blocking write is
    /// the class-4 misjudgment this seat has a word for.
    public static bool Write(SafeFileHandle handle, string line, out int code)
    {
        var bytes = Encoding.UTF8.GetBytes(line);
        var ok = WriteFile(handle, bytes, bytes.Length, out var written, IntPtr.Zero);
        code = ok ? 0 : Marshal.GetLastWin32Error();
        return ok && written == bytes.Length;
    }

    /// Reads until the line terminator or until the peer closes. A read that returns zero bytes is the
    /// disconnect event duty 3 keys the lifecycle on — it is the peer's own close, not a timeout and
    /// not a process-exit notification.
    public static string? ReadLine(SafeFileHandle handle, out int code)
    {
        var buffer = new byte[1];
        var line = new StringBuilder(256);
        while (line.Length < Protocol.FrameCodec.MaxLineBytes)
        {
            var ok = ReadFile(handle, buffer, 1, out var read, IntPtr.Zero);
            code = ok ? 0 : Marshal.GetLastWin32Error();
            if (!ok || read == 0)
                return line.Length > 0 ? line.ToString() : null;

            if (buffer[0] == (byte)'\n')
                return line.ToString();

            if (buffer[0] != (byte)'\r')
                line.Append((char)buffer[0]);
        }

        code = 0;
        return line.ToString();
    }
}

/// <summary>
/// The server end, held directly on the handle <c>CreateNamedPipeW</c> returned.
///
/// Why not <see cref="System.IO.Pipes.NamedPipeServerStream"/>: on a platform-neutral target framework
/// the reference assembly does not expose a constructor that adopts an existing pipe handle, and the
/// constructors it does expose create the instance without a security descriptor and without
/// <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c> — the two things this seat exists to control. Wrapping the
/// handle in the few calls the serve loop needs is cheaper than giving up either of them.
///
/// The one behavior worth calling out: <c>ConnectNamedPipe</c> returning failure with
/// <c>ERROR_PIPE_CONNECTED</c> (535) is a **connected** pipe, not a failed one (V-1 §2-B class 3). A
/// boolean taken from the return value would report a good connection as "the client never came".
/// </summary>
public sealed class RawPipeServer : IDisposable
{
    private readonly SafeFileHandle _handle;

    public RawPipeServer(SafeFileHandle handle) => _handle = handle;

    public SafeFileHandle Handle => _handle;

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ConnectNamedPipe(SafeFileHandle pipe, IntPtr overlapped);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DisconnectNamedPipe(SafeFileHandle pipe);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PeekNamedPipe(
        SafeFileHandle pipe, IntPtr buffer, uint bufferSize, IntPtr bytesRead,
        out uint totalBytesAvailable, IntPtr bytesLeftThisMessage);

    public sealed record ConnectResult(bool Connected, int Code);

    /// The connect, expressed as the pair this project reports: whether a client is attached, and the
    /// number the call returned. 535 belongs in the first slot as true and the second as 535.
    public ConnectResult WaitForClient()
    {
        var ok = ConnectNamedPipe(_handle, IntPtr.Zero);
        var code = ok ? 0 : Marshal.GetLastWin32Error();
        if (ok)
            return new ConnectResult(true, 0);

        return new ConnectResult(code == Win32Codes.PipeConnected, code);
    }

    public bool WriteLine(string line, out int code) => PipeIo.Write(_handle, line, out code);

    public string? ReadLine(out int code) => PipeIo.ReadLine(_handle, out code);

    /// <summary>
    /// Whether the peer has closed, observed **without issuing a read**. This exists because a
    /// synchronous pipe handle serializes I/O: a thread parked in <see cref="ReadLine"/> blocks the
    /// reply thread's <see cref="WriteLine"/> until the read completes, so the first sample after a
    /// handshake never reached the wire (measured: hello arrived, the sample <c>WriteFile</c> stayed
    /// parked while the close watcher held a <c>ReadFile</c>). A peek is non-blocking and reports the
    /// same close: 109 (broken pipe), 232 (pipe being closed) or 233 (no process at the other end).
    /// </summary>
    public bool PeerGone(out int code)
    {
        var ok = PeekNamedPipe(_handle, IntPtr.Zero, 0, IntPtr.Zero, out _, IntPtr.Zero);
        code = ok ? 0 : Marshal.GetLastWin32Error();
        return !ok && (code == Win32Codes.BrokenPipe || code == Win32Codes.NoData
            || code == Win32Codes.PipeNotConnected);
    }

    /// Whether the instance is still attached to a client. Taken from the write path, not from a flag:
    /// a write into a pipe whose peer left is the observation that says so.
    public bool Disconnect(out int code)
    {
        var ok = DisconnectNamedPipe(_handle);
        code = ok ? 0 : Marshal.GetLastWin32Error();
        return ok;
    }

    public void Dispose() => _handle.Dispose();
}

/// <summary>
/// The client end, opened with the **individual** rights rather than the coarse ones. This is not a
/// stylistic choice: <c>GENERIC_WRITE</c> on a named pipe expands to a set that contains
/// <c>FILE_APPEND_DATA</c>, which is the same value as <c>FILE_CREATE_PIPE_INSTANCE</c> (V-1 §1-A-3),
/// and this project's DACL deliberately does not grant that bit. A client that asks for
/// <c>GENERIC_WRITE</c> is therefore asking for something the descriptor refuses on purpose — so the
/// right request shape is part of the contract handed to P3-R-PIPE.
/// </summary>
public static class RawPipeClient
{
    public const uint FileReadData = 0x1;
    public const uint FileWriteData = 0x2;
    public const uint FileReadAttributes = 0x80;
    public const uint FileWriteAttributes = 0x100;

    /// The mask this project's client opens with: data both ways plus the two attribute bits, with the
    /// create-instance bit absent because the DACL refuses it.
    public const uint IndividualReadWrite = FileReadData | FileWriteData | FileReadAttributes | FileWriteAttributes;

    public const uint GenericWrite = 0x40000000;
    public const uint GenericRead = 0x80000000;

    /// SYNCHRONIZE, requested by anything that asks for a generic right on a handle. It is probed as a
    /// separate shape because whether the client has to be granted it is a fact about the object, not
    /// something this seat may assume either way.
    public const uint Synchronize = 0x100000;

    private const uint OpenExisting = 3;
    private const uint FileAttributeNormal = 0x80;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileW(
        string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);

    public static string PathOf(string pipeName) => @"\\.\pipe\" + pipeName;

    /// Opens the client end and reports the call's own number, so a refusal is a measurement and not a
    /// guess. A non-null handle with code 0 is the only success shape.
    public static (SafeFileHandle? Handle, int Code) Open(string pipeName, uint access)
    {
        var raw = CreateFileW(PathOf(pipeName), access, 0, IntPtr.Zero, OpenExisting, FileAttributeNormal, IntPtr.Zero);
        var code = Marshal.GetLastWin32Error();
        if (raw == new IntPtr(-1) || raw == IntPtr.Zero)
            return (null, code);

        return (new SafeFileHandle(raw, true), code);
    }

    /// The shapes the local probe opens with, in one pass, so the bench gets numbers instead of one
    /// number plus an inference: the individual read+write request this project asks of a client; the
    /// same request **plus** <c>SYNCHRONIZE</c>, which a generic request would have dragged in; the
    /// read-only request that separates "the write bit was refused" from "the descriptor refused me
    /// entirely"; and the coarse <c>GENERIC_WRITE</c> the descriptor is meant to refuse.
    public static IReadOnlyList<(string Name, uint Access)> ProbeOpenShapes() =>
        new (string, uint)[]
        {
            ("individual_read_write", IndividualReadWrite),
            ("individual_with_synchronize", IndividualReadWrite | Synchronize),
            ("individual_read", FileReadData | FileReadAttributes),
            ("generic_read_write", GenericRead | GenericWrite),
            ("generic_write", GenericWrite),
        };
}

namespace SidecarLhm.Runtime;

/// <summary>
/// The win32 codes this project names, as the numbers themselves. Each entry is transcribed from the
/// WinError.h tables that V-1 §2-A-2 / §3-A quoted, and none of them is ever turned into prose inside
/// a payload — a code travels as an integer plus the <see cref="Protocol.CallSiteWords"/> entry that
/// says which call produced it, because the codes below are **not** mutually exclusive by meaning:
/// 5 is returned by an access check, by mismatched pipe instance attributes, and by a
/// <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c> conflict alike (V-1 §1-A-6, §2-B classes 5/6).
/// </summary>
public static class Win32Codes
{
    /// ERROR_FILE_NOT_FOUND. Named pipe: no instance was ever created. Device object: no such path.
    public const int FileNotFound = 2;

    /// ERROR_ACCESS_DENIED. Tri-ambiguous, see the module comment.
    public const int AccessDenied = 5;

    /// ERROR_BAD_NETPATH ("The network name cannot be found.") — seen on device opens for a path the
    /// object manager cannot resolve. Recorded because it is **not** 2 and must not be read as 2.
    public const int BadNetPath = 53;

    /// ERROR_BROKEN_PIPE. "The pipe has been ended."
    public const int BrokenPipe = 109;

    /// ERROR_SEM_TIMEOUT. WaitNamedPipe's timeout, distinct from "the peer is gone".
    public const int SemTimeout = 121;

    /// ERROR_PIPE_BUSY. All instances are connected: the server is alive and unreachable at the same
    /// time, which is the reason this seat cannot report "not started" from a failed connect.
    public const int PipeBusy = 231;

    /// ERROR_NO_DATA. "The pipe is being closed" — the previous client left, the server has not
    /// disconnected yet. A transition state, not a death.
    public const int NoData = 232;

    /// ERROR_PIPE_NOT_CONNECTED. "No process is on the other end of the pipe."
    public const int PipeNotConnected = 233;

    /// ERROR_PIPE_CONNECTED. A client connected before ConnectNamedPipe was called: the call "fails"
    /// and the connection is good.
    public const int PipeConnected = 535;

    /// ERROR_PIPE_LISTENING. Nobody is connected and the instance is waiting.
    public const int PipeListening = 536;

    /// ERROR_ELEVATION_REQUIRED. "The requested operation requires elevation."
    public const int ElevationRequired = 740;

    /// ERROR_CANCELLED. The prompt was shown and the operator declined it.
    public const int Cancelled = 1223;

    /// ERROR_ALREADY_EXISTS. Registered here as **not assumed**: V-1 §2-B class 6 leaves open whether
    /// CreateNamedPipe ever sets it on a same-name conflict, so this project never maps it.
    public const int AlreadyExists = 183;
}

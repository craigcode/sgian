using System.Buffers.Binary;
using System.ComponentModel;
using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text.Json.Serialization;

namespace Sgian.Protocol;

/// <summary>Non-secret helper identity from local, destination-pinned discovery.</summary>
public sealed record TunnelProcess(
    [property: JsonPropertyName("pid")] int Pid,
    [property: JsonPropertyName("created")] long Created)
{
    internal static void Verify(TunnelProcess? expected, Socket socket)
    {
        if (!OperatingSystem.IsWindows() || expected is not { Pid: > 4, Created: > 0 } ||
            socket.RemoteEndPoint is not IPEndPoint server || server.AddressFamily != AddressFamily.InterNetwork ||
            socket.LocalEndPoint is not IPEndPoint client)
            throw new DaemonProtocolException("The forwarded endpoint has no verifiable tunnel identity.");

        try
        {
            // Hold a handle while checking the connection so PID recycling cannot
            // make a different process look like the helper from discovery.
            using var process = Process.GetProcessById(expected.Pid);
            _ = process.SafeHandle;
            if (process.StartTime.ToFileTimeUtc() == expected.Created &&
                expected.OwnsConnection(server, client) && !process.HasExited) return;
        }
        catch (Exception error) when (error is ArgumentException or Win32Exception or InvalidOperationException)
        {
            throw new DaemonProtocolException("Could not verify the saved tunnel process.", error);
        }
        throw new DaemonProtocolException("The connected peer is not the saved tunnel process.");
    }

    private bool OwnsConnection(IPEndPoint server, IPEndPoint client)
    {
        const int afInet = 2, ownerPidConnections = 4;
        const uint insufficientBuffer = 122, established = 5;
        const int rowSize = 24; // MIB_TCPROW_OWNER_PID, six DWORDs
        var local = server.Address.GetAddressBytes();
        var remote = client.Address.GetAddressBytes();
        uint size = 4096;
        for (var attempt = 0; attempt < 4 && size is >= 4 and <= 16 * 1024 * 1024; attempt++)
        {
            var buffer = new byte[size];
            var result = GetExtendedTcpTable(buffer, ref size, false, afInet, ownerPidConnections, 0);
            if (result == insufficientBuffer) continue;
            if (result != 0) return false;

            var count = BinaryPrimitives.ReadUInt32LittleEndian(buffer);
            if (count > (buffer.Length - 4) / rowSize) return false;
            // Match the exact reverse tuple. A listening port does not identify
            // the process that owns this already-connected stream.
            for (var i = 0; i < count; i++)
            {
                var row = buffer.AsSpan(4 + i * rowSize, rowSize);
                if (BinaryPrimitives.ReadUInt32LittleEndian(row) == established &&
                    BinaryPrimitives.ReadUInt32LittleEndian(row[20..]) == Pid &&
                    row[4..8].SequenceEqual(local) && row[12..16].SequenceEqual(remote) &&
                    BinaryPrimitives.ReadUInt16BigEndian(row[8..]) == server.Port &&
                    BinaryPrimitives.ReadUInt16BigEndian(row[16..]) == client.Port) return true;
            }
            return false;
        }
        return false;
    }

    [DllImport("iphlpapi.dll", ExactSpelling = true)]
    private static extern uint GetExtendedTcpTable([Out] byte[] table, ref uint size,
        [MarshalAs(UnmanagedType.Bool)] bool sort, int family, int tableClass, uint reserved);
}

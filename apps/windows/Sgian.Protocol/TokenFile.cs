using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace Sgian.Protocol;

/// <summary>Open without following reparse points and check the handle before reading a credential.</summary>
public static class TokenFile
{
    private const int MaxBytes = 4098; // 4096 plus an optional CRLF

    public static string? ResolveOverride(string? direct, string? path) =>
        direct is not null ? Validate(direct) : path is not null ? Read(path) : null;

    private static string Validate(string value)
    {
        var token = value.Trim();
        if (token.Length == 0 || Encoding.UTF8.GetByteCount(token) > 4096 || token.Any(char.IsControl))
            throw new DaemonProtocolException("The configured credential is empty or invalid.");
        return token;
    }

    public static string Read(string path)
    {
        if (!OperatingSystem.IsWindows() || string.IsNullOrWhiteSpace(path))
            throw new DaemonProtocolException("A private Windows credential file is required.");
        const uint genericRead = 0x80000000, openExisting = 3, openReparsePoint = 0x00200000;
        const uint disk = 1;
        const int attributeTagInfo = 9;
        using var handle = CreateFileW(path, genericRead, FileShare.Read, IntPtr.Zero,
            openExisting, openReparsePoint, IntPtr.Zero);
        if (handle.IsInvalid || GetFileType(handle) != disk ||
            !GetFileInformationByHandleEx(handle, attributeTagInfo, out var attributes, sizeof(ulong)) ||
            (attributes & (ulong)FileAttributes.ReparsePoint) != 0)
            throw new DaemonProtocolException("The configured credential file is missing, inaccessible or not a regular file.");

        using var stream = new FileStream(handle, FileAccess.Read);
        using var identity = WindowsIdentity.GetCurrent();
        var acl = stream.GetAccessControl();
        var owner = acl.GetOwner(typeof(SecurityIdentifier)) as SecurityIdentifier;
        if (owner is null || identity.User is not { } currentUser || !owner.Equals(currentUser))
            throw new DaemonProtocolException("The credential file must belong to the current user.");
        var descriptor = new RawSecurityDescriptor(acl.GetSecurityDescriptorBinaryForm(), 0);
        if (descriptor.DiscretionaryAcl is not { } dacl)
            throw new DaemonProtocolException("The credential file requires private permissions.");
        foreach (GenericAce ace in dacl)
        {
            if ((ace.AceFlags & AceFlags.InheritOnly) != 0 || ace.AceType == AceType.AccessDenied) continue;
            if (ace is not CommonAce { AceType: AceType.AccessAllowed } grant ||
                !(grant.SecurityIdentifier.Equals(owner) ||
                  grant.SecurityIdentifier.IsWellKnown(WellKnownSidType.LocalSystemSid) ||
                  grant.SecurityIdentifier.IsWellKnown(WellKnownSidType.BuiltinAdministratorsSid)))
                throw new DaemonProtocolException("Only the owner, SYSTEM and Administrators may access a credential file.");
        }

        var data = new byte[MaxBytes + 1];
        var count = stream.ReadAtLeast(data, data.Length, throwOnEndOfStream: false);
        if (count > MaxBytes) throw new DaemonProtocolException("The configured credential file is too large.");
        using var reader = new StringReader(new UTF8Encoding(false, true).GetString(data, 0, count));
        return Validate(reader.ReadLine() ?? "");
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, FileShare share,
        IntPtr security, uint disposition, uint flags, IntPtr template);

    [DllImport("kernel32.dll")]
    private static extern uint GetFileType(SafeFileHandle handle);

    [DllImport("kernel32.dll")]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle, int infoClass,
        out ulong attributes, uint size);
}

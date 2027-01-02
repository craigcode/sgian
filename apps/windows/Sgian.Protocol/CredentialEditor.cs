namespace Sgian.Protocol;

/// <summary>Local credential changes are independent of daemon reachability and scopes.</summary>
public static class CredentialEditor
{
    /// Only HRESULT_FROM_WIN32(ERROR_NOT_FOUND) from PasswordVault.Retrieve
    /// represents an absent account. Other failures must stop authentication.
    public static T? FindVaultEntry<T>(Func<T> retrieve) where T : class
    {
        try { return retrieve() ?? throw new DaemonProtocolException("The credential vault returned no entry."); }
        catch (Exception error) when (error.HResult == unchecked((int)0x80070490)) { return null; }
        catch (Exception error)
        {
            throw new DaemonProtocolException("The saved credential could not be read. Check access to the Windows vault.", error);
        }
    }

    public static string ValidatePassword(string? password) =>
        TokenFile.ResolveOverride(password, null) ?? throw new DaemonProtocolException("The saved credential is unreadable.");

    public static Task ApplyAsync(Guid opened, Guid current, bool forget, string value, Func<string?, Task> save)
    {
        if (opened != current) throw new OperationCanceledException("Workspace changed. Reopen settings.");
        if (forget) return save(null);
        return save(TokenFile.ResolveOverride(value, null));
    }
}

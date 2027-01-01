namespace Sgian.Protocol;

/// <summary>Local credential changes are independent of daemon reachability and scopes.</summary>
public static class CredentialEditor
{
    public static Task ApplyAsync(Guid opened, Guid current, bool forget, string value, Func<string?, Task> save)
    {
        if (opened != current) throw new OperationCanceledException("Workspace changed. Reopen settings.");
        if (forget) return save(null);
        return save(TokenFile.ResolveOverride(value, null));
    }
}

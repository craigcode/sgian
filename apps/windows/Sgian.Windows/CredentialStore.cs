using Sgian.Protocol;
using Windows.Security.Credentials;

namespace Sgian.Windows;

/// <summary>
/// Per-workspace and per-machine client credentials (docs/design/client-identity.md)
/// in the Windows credential vault. The environment (SGIAN_CLIENT_TOKEN /
/// SGIAN_CLIENT_TOKEN_FILE) always wins so the SSH path keeps working.
/// </summary>
internal static class CredentialStore
{
    private const string Resource = "Sgian client credential";

    private static string? LoadAccount(string account)
    {
        var vault = new PasswordVault();
        var entry = CredentialEditor.FindVaultEntry(() => vault.Retrieve(Resource, account));
        if (entry is null) return null;
        entry.RetrievePassword();
        return CredentialEditor.ValidatePassword(entry.Password);
    }

    private static void SaveAccount(string account, string? token)
    {
        var vault = new PasswordVault();
        if (string.IsNullOrWhiteSpace(token))
        {
            var entry = CredentialEditor.FindVaultEntry(() => vault.Retrieve(Resource, account));
            if (entry is not null) vault.Remove(entry);
            return;
        }
        // Add replaces a matching resource/account. Do not delete a working
        // credential first, as a failed save could silently switch authority.
        vault.Add(new PasswordCredential(Resource, account, CredentialEditor.ValidatePassword(token)));
    }

    public static string? Load(string workspace) => LoadAccount(Path.GetFullPath(workspace));

    /// <summary>Store (replacing any previous entry) or, with null or blank, remove.</summary>
    public static void Save(string workspace, string? token) => SaveAccount(Path.GetFullPath(workspace), token);

    public static string? LoadMachine(SavedMachine machine) => LoadAccount(machine.CredentialAccount);

    public static void SaveMachine(SavedMachine machine, string? token) =>
        SaveAccount(machine.CredentialAccount, token);
}

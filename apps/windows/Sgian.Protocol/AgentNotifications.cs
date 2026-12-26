using System.Security.Cryptography;
using System.Text;

namespace Sgian.Protocol;

/// <summary>What a notification is about.</summary>
public enum AgentNotificationKind
{
    /// <summary>The agent is waiting on the person: a permission, a question.</summary>
    NeedsInput,
    /// <summary>A turn ended: the agent is idle after working.</summary>
    Finished,
}

public sealed record AgentNotificationMessage(AgentNotificationKind Kind, string Title, string Body);

/// <summary>The settings and the person's view, at the moment of the change.</summary>
/// <param name="Looking">The window is in front and this pane is the one selected in it.</param>
/// <param name="Exited">The pane's process has exited: its last turn ending is not news.</param>
public sealed record AgentNotificationContext(
    bool NotifyNeedsInput = true,
    bool NotifyFinished = true,
    bool Looking = false,
    bool Exited = false);

/// <summary>
/// What a change in an agent pane's attention is worth telling the person.
/// The same rules as the macOS client (docs/design/native-notifications.md);
/// pure, so they are tested without the notification platform.
/// </summary>
public static class AgentNotificationPolicy
{
    public static AgentNotificationMessage? Message(
        string? from,
        string? to,
        string pane,
        string? agent,
        string? tool,
        AgentStatusNote? status,
        AgentNotificationContext context)
    {
        if (string.Equals(from, to, StringComparison.Ordinal) || context.Looking) return null;
        var who = string.IsNullOrWhiteSpace(agent) ? pane : $"{pane} ({agent})";
        if (to == "needs_input" && context.NotifyNeedsInput)
        {
            // A program's own words (OSC 7501) say more than a tool name.
            var body = status?.Line
                ?? (tool is null ? null : $"Wants to use {tool}. Approve or deny it in the pane.")
                ?? "Waiting for your input.";
            var title = status?.Kind switch
            {
                "permission" => $"{who} asks permission",
                "question" => $"{who} has a question",
                "auth" => $"{who} needs you to sign in",
                _ => $"{who} needs you",
            };
            return new AgentNotificationMessage(AgentNotificationKind.NeedsInput, title, body);
        }
        if (to == "idle" && from == "working" && context.NotifyFinished && !context.Exited)
        {
            return status?.IsError == true
                ? new AgentNotificationMessage(AgentNotificationKind.Finished, $"{who} failed",
                    status.Line ?? "The program reported an error.")
                : new AgentNotificationMessage(AgentNotificationKind.Finished, $"{who} finished",
                    status?.Line ?? "The agent's turn is done.");
        }
        return null;
    }

    /// <summary>
    /// The notification group for a workspace and kind. With the pane id as
    /// tag, a newer notification replaces the last for that pane instead of
    /// piling up, and two windows on different workspaces do not collide.
    /// Short, because Windows limits a tag and a group to 64 characters.
    /// </summary>
    public static string Group(string workspace, AgentNotificationKind kind)
    {
        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(workspace)))[..12].ToLowerInvariant();
        return (kind == AgentNotificationKind.NeedsInput ? "needs_input-" : "finished-") + hash;
    }

    /// <summary>The workspace part of a group, which a click carries back to find its window.</summary>
    public static string WorkspaceKey(string workspace) => Group(workspace, AgentNotificationKind.Finished)["finished-".Length..];
}

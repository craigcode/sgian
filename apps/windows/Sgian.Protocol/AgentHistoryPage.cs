using System.Text.Json;
using System.Text.Json.Serialization;

namespace Sgian.Protocol;

/// <summary>A read-only slice. It never supplies pending permissions or live turn state.</summary>
public sealed record EarlierAgentMessages(IReadOnlyList<ChatMessage> Messages, ulong? NextBefore);

public sealed record AgentHistoryPage
{
    [JsonPropertyName("events")]
    public IReadOnlyList<JsonElement> Events { get; init; } = [];

    [JsonPropertyName("has_more")]
    public bool HasMore { get; init; }

    public static IReadOnlyDictionary<string, object?> Request(string paneId, ulong before)
    {
        var request = new Dictionary<string, object?>
        {
            ["command"] = "agent_history",
            ["pane_id"] = paneId,
        };
        // Zero means the snapshot had no room for even the newest event.
        if (before != 0) request["before_seq"] = before;
        return request;
    }

    public EarlierAgentMessages Read(ulong before)
    {
        ulong? first = null;
        ulong last = 0;
        foreach (var item in Events)
        {
            if (item.ValueKind != JsonValueKind.Object || !item.TryGetProperty("seq", out var value)
                || value.ValueKind != JsonValueKind.Number || !value.TryGetUInt64(out var seq)
                || seq <= last || (before != 0 && seq >= before))
            {
                throw new DaemonProtocolException("The earlier messages arrived out of order.");
            }
            first ??= seq;
            last = seq;
        }
        if (HasMore && first is null)
            throw new DaemonProtocolException("The daemon returned an empty history page with more to load.");

        // Replay separately. A past permission_request must never become an
        // actionable permission or replace a live request awaiting approval.
        var history = new AgentChatState();
        history.Replay(Events);
        return new EarlierAgentMessages(history.Messages, HasMore ? first : null);
    }
}

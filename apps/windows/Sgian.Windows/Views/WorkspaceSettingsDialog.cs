using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Sgian.Protocol;
using Sgian.Windows.ViewModels;

namespace Sgian.Windows.Views;

internal static class WorkspaceSettingsDialog
{
    public static async Task ShowAsync(XamlRoot root, WorkspaceViewModel model)
    {
        var generation = model.Generation;
        var panel = new StackPanel { Spacing = 12, MinWidth = 440 };
        var message = new TextBlock { TextWrapping = TextWrapping.Wrap };
        AutomationProperties.SetLiveSetting(message, AutomationLiveSetting.Polite);
        var target = model.ActiveMachine?.Name ?? Path.GetFileName(model.WorkspacePath);
        var dialog = new ContentDialog
        {
            XamlRoot = root, Title = $"Settings · {target}",
            Content = new ScrollViewer { Content = panel, MaxHeight = 520 },
            CloseButtonText = "Close",
        };

        // Saving or forgetting a credential is local, even if the prior
        // credential has expired. It must never issue a write_config request.
        panel.Children.Add(new TextBlock { Text = "Identity", FontWeight = Microsoft.UI.Text.FontWeights.SemiBold });
        if (model.CredentialFromEnvironment)
        {
            panel.Children.Add(new TextBlock { Text = "The environment credential overrides the Windows vault.", TextWrapping = TextWrapping.Wrap });
        }
        else
        {
            var credential = new PasswordBox { Header = "Client credential (sgc_…, from `sgian ctl identity issue`)" };
            panel.Children.Add(credential);
            var actions = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
            var use = new Button { Content = "Use credential", IsEnabled = false };
            credential.PasswordChanged += (_, _) => use.IsEnabled = !string.IsNullOrWhiteSpace(credential.Password);
            var stored = true;
            try { stored = model.HasStoredCredential; }
            catch (Exception)
            {
                panel.Children.Add(new TextBlock { Text = "The saved credential could not be read. Check access to the Windows vault.", TextWrapping = TextWrapping.Wrap });
            }
            var forget = new Button { Content = "Forget vault credential" };
            async Task ApplyCredentialAsync(bool remove)
            {
                try
                {
                    var value = credential.Password;
                    credential.Password = "";
                    dialog.Hide();
                    await CredentialEditor.ApplyAsync(generation, model.Generation, remove, value, model.SetClientCredentialAsync);
                }
                catch (Exception error) { model.ReportError(error.Message); }
            }
            use.Click += async (_, _) => await ApplyCredentialAsync(false);
            forget.Click += async (_, _) => await ApplyCredentialAsync(true);
            actions.Children.Add(use);
            if (stored) actions.Children.Add(forget);
            panel.Children.Add(actions);
            panel.Children.Add(new TextBlock {
                Text = "Changing a vault credential reconnects immediately and discards unsaved settings. A configured machine token file remains in use after forgetting the vault entry.",
                TextWrapping = TextWrapping.Wrap });
        }
        panel.Children.Add(message);
        JsonObject config;
        try { config = await model.ReadConfigurationAsync(); }
        catch (Exception error)
        {
            if (generation != model.Generation) return;
            message.Text = $"Workspace settings unavailable. {error.Message}";
            await dialog.ShowAsync();
            return;
        }
        if (generation != model.Generation) return;
        panel.Children.Add(new TextBlock { Text = $"Acting as {model.Holder}", TextWrapping = TextWrapping.Wrap });
        var font = new Slider { Header = "Terminal font size", Minimum = 9, Maximum = 30, StepFrequency = 1, Value = model.TerminalFontSize };
        font.ValueChanged += (_, args) => model.TerminalFontSize = args.NewValue;
        panel.Children.Add(font);
        var screenReader = new ToggleSwitch { Header = "Screen reader support", IsOn = model.ScreenReaderMode, OnContent = "On", OffContent = "Off" };
        screenReader.Toggled += (_, _) => model.ScreenReaderMode = screenReader.IsOn;
        panel.Children.Add(screenReader);
        panel.Children.Add(new TextBlock { Text = "Exposes each terminal's rows to Narrator and other assistive technology. Costs some performance on heavy output. A per-PC setting.", TextWrapping = TextWrapping.Wrap });
        var notifyNeedsInput = new ToggleSwitch { Header = "Notify when an agent needs you", IsOn = model.NotifyNeedsInput, OnContent = "On", OffContent = "Off" };
        notifyNeedsInput.Toggled += (_, _) => model.NotifyNeedsInput = notifyNeedsInput.IsOn;
        panel.Children.Add(notifyNeedsInput);
        var notifyFinished = new ToggleSwitch { Header = "Notify when an agent finishes", IsOn = model.NotifyFinished, OnContent = "On", OffContent = "Off" };
        notifyFinished.Toggled += (_, _) => model.NotifyFinished = notifyFinished.IsOn;
        panel.Children.Add(notifyFinished);
        panel.Children.Add(new TextBlock { Text = "Windows notifications for panes you are not looking at. Turn them off for Sgian in Windows Settings to silence them everywhere. A per-PC setting.", TextWrapping = TextWrapping.Wrap });
        TextBox Field(string title, string key, bool multiline = false)
        {
            var box = new TextBox { Header = title, Text = config[key]?.GetValue<string>() ?? "", AcceptsReturn = multiline };
            panel.Children.Add(box); return box;
        }
        var shell = Field("Shell executable", "shell");
        var shellArgs = new TextBox { Header = "Shell arguments (one per line)", AcceptsReturn = true,
            Text = string.Join("\n", config["shell_args"]?.AsArray().Select(item => item?.GetValue<string>()) ?? []) };
        panel.Children.Add(shellArgs);
        var claude = Field("Claude executable (optional)", "agent_claude_bin");
        var droid = Field("Droid executable (optional)", "agent_droid_bin");
        var codex = Field("Codex executable (optional)", "agent_codex_bin");
        var gemini = Field("Gemini executable (optional)", "agent_gemini_bin");
        panel.Children.Add(new TextBlock { Text = "Agents use the provider CLI’s existing installation and login. Changes apply to newly started sessions.", TextWrapping = TextWrapping.Wrap });
        var permissions = new ComboBox { Header = "Agent permission mode", ItemsSource = new[] { "manual", "auto", "dontAsk", "bypassPermissions" }, SelectedItem = config["agent_permission_mode"]?.GetValue<string>() ?? "manual", HorizontalAlignment = HorizontalAlignment.Stretch };
        panel.Children.Add(permissions);
        panel.Children.Add(new TextBlock { Text = "Manual asks for approval. Other modes can run tools without asking.", TextWrapping = TextWrapping.Wrap });
        var restore = new ComboBox { Header = "Session restoration", ItemsSource = new[] { "auto_respawn", "restore_on_demand" }, SelectedItem = config["restore_policy"]?.GetValue<string>() ?? "auto_respawn", HorizontalAlignment = HorizontalAlignment.Stretch };
        panel.Children.Add(restore);
        var profiles = (config["profiles"]?.DeepClone() as JsonArray) ?? new JsonArray();
        var profileList = new StackPanel { Spacing = 6 };
        void RefreshProfiles()
        {
            profileList.Children.Clear();
            foreach (var item in profiles.ToList())
            {
                if (item is null) continue;
                var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
                // The daemon omits an unset kind; infer it as the daemon does and name the backend.
                var profileName = item["name"]?.GetValue<string>() ?? "profile";
                var rowBackend = item["agent_backend"]?.GetValue<string>();
                var rowIsAgent = WorkspaceStartup.IsAgentProfile(item["kind"]?.GetValue<string>(), rowBackend, item["agent_model"]?.GetValue<string>());
                row.Children.Add(new TextBlock { Text = $"{profileName} · {(rowIsAgent ? $"agent ({rowBackend ?? "claude"})" : "shell")}", VerticalAlignment = VerticalAlignment.Center });
                var remove = new Button { Content = "Remove" };
                AutomationProperties.SetName(remove, $"Remove profile {profileName}");
                remove.Click += (_, _) => { profiles.Remove(item); RefreshProfiles(); };
                row.Children.Add(remove); profileList.Children.Add(row);
            }
        }
        panel.Children.Add(new TextBlock { Text = "Profiles", FontWeight = Microsoft.UI.Text.FontWeights.SemiBold });
        panel.Children.Add(profileList); RefreshProfiles();
        var name = new TextBox { Header = "New profile name" };
        var kind = new ComboBox { Header = "Profile type", ItemsSource = new[] { "shell", "claude", "droid", "codex", "gemini", "antigravity" }, SelectedIndex = 0 };
        var profileModel = new TextBox { Header = "Agent model (optional)" };
        panel.Children.Add(name); panel.Children.Add(kind); panel.Children.Add(profileModel);
        var add = new Button { Content = "Add profile" };
        add.Click += (_, _) =>
        {
            var title = name.Text.Trim();
            if (title.Length == 0 || profiles.Any(item => item?["name"]?.GetValue<string>() == title)) { message.Text = "Enter a unique profile name."; return; }
            var type = kind.SelectedItem as string ?? "shell";
            var profile = new JsonObject { ["name"] = title, ["kind"] = type == "shell" ? "shell" : "agent" };
            // The daemon's profile schema names these agent_backend / agent_model and rejects unknown fields (issue #31).
            if (type != "shell") { profile["agent_backend"] = type; if (!string.IsNullOrWhiteSpace(profileModel.Text)) profile["agent_model"] = profileModel.Text.Trim(); }
            profiles.Add(profile); RefreshProfiles(); name.Text = ""; message.Text = "Save to apply the new profile.";
        };
        panel.Children.Add(add);
        dialog.PrimaryButtonText = "Save workspace settings";
        dialog.PrimaryButtonClick += async (_, args) =>
        {
            var deferral = args.GetDeferral();
            dialog.IsPrimaryButtonEnabled = false;
            try
            {
                var next = (JsonObject)config.DeepClone();
                next["shell"] = string.IsNullOrWhiteSpace(shell.Text) ? null : shell.Text;
                var parsedShellArgs = shellArgs.Text
                    .Split('\n', StringSplitOptions.RemoveEmptyEntries)
                    .Select(value => value.TrimEnd('\r'))
                    .Where(value => value.Length > 0)
                    .Select(value => (JsonNode?)JsonValue.Create(value))
                    .ToArray();
                next["shell_args"] = parsedShellArgs.Length == 0 ? null : new JsonArray(parsedShellArgs);
                next["agent_claude_bin"] = string.IsNullOrWhiteSpace(claude.Text) ? null : claude.Text;
                next["agent_droid_bin"] = string.IsNullOrWhiteSpace(droid.Text) ? null : droid.Text;
                next["agent_codex_bin"] = string.IsNullOrWhiteSpace(codex.Text) ? null : codex.Text;
                next["agent_gemini_bin"] = string.IsNullOrWhiteSpace(gemini.Text) ? null : gemini.Text;
                next["agent_permission_mode"] = permissions.SelectedItem as string;
                next["restore_policy"] = restore.SelectedItem as string;
                next["profiles"] = profiles.DeepClone();
                await model.WriteConfigurationAsync(next, generation);
            }
            catch (Exception error) { args.Cancel = true; message.Text = error.Message; }
            finally { dialog.IsPrimaryButtonEnabled = true; deferral.Complete(); }
        };
        await dialog.ShowAsync();
    }
}

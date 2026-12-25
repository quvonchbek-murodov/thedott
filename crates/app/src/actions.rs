use gpui_kit::*;

actions!(
    thedott,
    [
        About,
        ShowSettings,
        ShowShortcuts,
        ShowLicenses,
        Hide,
        HideOthers,
        ShowAll,
        Quit, //
        NewTerminal,
        NewWindow,
        ShowQuickOpen,
        SearchCommands,
        ShowSnippets,
        SearchFiles,
        SplitTerminal,
        SeparateTerminals,
        ToggleBookmark,
        Close,
        Save, //
        FindNext,
        FindPrevious, //
        ToggleSidebar,
        ToggleFiles,
        ToggleHiddenFiles,
        ShowEditor,
        ShowTerminal,
        BiggerText,
        SmallerText,
        DefaultTextSize, //
        GoToLocalShell,
        NewAgentTask,
        CompareAttempts,
        ResumeSession,
        ShowRecap,
        SearchConversation,
        ShowUsage,
        ShowAgentSetup,
        ShowWorktrees,
        ShowCheck,
        ShowPipeline,
        ReviewPlan,
        CopyRunbook,
        GoToWaiting,
        ReviewChanges,
        ToggleOverview,
        ShowCluster,
        ShowDocker,
        RunOnHosts,
        SendToAgent,
        QueueMessage,
        PreviousCommand,
        NextCommand,
        GoToLatestOutput,
        CopyLastOutput,
        CopyLastAnswer,
        FilterOutput,
        ClearTerminal, //
        Minimize,
        Zoom,
    ]
);

/// Shows the terminal with this place in the sidebar, counted from 0.
#[derive(Clone, Copy, PartialEq, Debug, Action)]
#[action(namespace = thedott, no_json)]
pub struct GoToTerminal(pub usize);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", ShowSettings, None),
        KeyBinding::new("cmd-/", ShowShortcuts, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-t", NewTerminal, None),
        KeyBinding::new("cmd-n", NewWindow, None),
        KeyBinding::new("cmd-p", ShowQuickOpen, None),
        KeyBinding::new("cmd-r", SearchCommands, None),
        KeyBinding::new("cmd-shift-s", ShowSnippets, None),
        KeyBinding::new("cmd-shift-f", SearchFiles, None),
        KeyBinding::new("cmd-d", SplitTerminal, None),
        KeyBinding::new("cmd-shift-d", SeparateTerminals, None),
        KeyBinding::new("cmd-shift-b", ToggleBookmark, None),
        KeyBinding::new("cmd-w", Close, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-g", FindNext, None),
        KeyBinding::new("cmd-shift-g", FindPrevious, None),
        KeyBinding::new("ctrl-cmd-s", ToggleSidebar, None),
        KeyBinding::new("cmd-alt-0", ToggleFiles, None),
        KeyBinding::new("cmd-shift-.", ToggleHiddenFiles, None),
        KeyBinding::new("cmd-e", ShowEditor, None),
        KeyBinding::new("cmd-j", ShowTerminal, None),
        KeyBinding::new("cmd-=", BiggerText, None),
        KeyBinding::new("cmd-+", BiggerText, None),
        KeyBinding::new("cmd--", SmallerText, None),
        KeyBinding::new("cmd-0", DefaultTextSize, None),
        KeyBinding::new("cmd-shift-t", NewAgentTask, None),
        KeyBinding::new("cmd-alt-r", ResumeSession, None),
        KeyBinding::new("cmd-shift-e", ShowRecap, None),
        KeyBinding::new("cmd-shift-r", ReviewChanges, None),
        KeyBinding::new("cmd-shift-h", RunOnHosts, None),
        KeyBinding::new("cmd-shift-o", ToggleOverview, None),
        KeyBinding::new("cmd-shift-enter", SendToAgent, None),
        KeyBinding::new("cmd-alt-enter", QueueMessage, None),
        KeyBinding::new("cmd-shift-a", GoToWaiting, None),
        KeyBinding::new("cmd-shift-l", GoToLocalShell, None),
        KeyBinding::new("cmd-shift-up", PreviousCommand, Some("Terminal")),
        KeyBinding::new("cmd-shift-down", NextCommand, Some("Terminal")),
        KeyBinding::new("cmd-down", GoToLatestOutput, Some("Terminal")),
        KeyBinding::new("cmd-shift-c", CopyLastOutput, None),
        KeyBinding::new("cmd-alt-f", FilterOutput, None),
        KeyBinding::new("cmd-k", ClearTerminal, Some("Terminal")),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    let terminals = ["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9"];
    cx.bind_keys(
        terminals.into_iter().enumerate().map(|(index, keys)| KeyBinding::new(keys, GoToTerminal(index), None)),
    );
}

fn main() {
    // `sgian serve` embeds ../dist with include_dir!, which needs the directory
    // to exist at compile time. A daemon-only build (cargo test in CI) has no
    // frontend build; an empty directory then serves nothing, and `serve`
    // says so at runtime.
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dist");
    let _ = std::fs::create_dir_all(&dist);
    println!("cargo:rerun-if-changed={}", dist.display());
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "bootstrap_workspace",
            "list_saved_machines",
            "connect_machine",
            "connect_local_workspace",
            "set_machine_client_token",
            "create_pane",
            "close_pane",
            "rename_pane",
            "ensure_pane_terminal",
            "restart_pane_terminal",
            "write_to_pane",
            "resize_pane_terminal",
            "set_active_pane",
            "update_workspace_layout",
            "get_config",
            "write_config",
            "create_agent_pane",
            "send_agent_message",
            "agent_approval",
            "interrupt_agent",
            "remove_queued_agent_message",
            "client_holder",
            "take_lease",
            "release_lease",
            "lease_status",
            "project_notes",
            "worktree_list",
            "worktree_create",
            "worktree_remove",
            "git_diff",
            "checkpoint_list",
            "checkpoint_create",
            "checkpoint_restore",
            "git_branch_status",
            "git_commit",
            "git_push",
            "pr_status",
            "pr_create",
            "pr_check_log",
            "install_update",
            "ui_smoke_enabled",
            "complete_ui_smoke",
        ]),
    ))
    .expect("failed to build Sgian Tauri app");
}

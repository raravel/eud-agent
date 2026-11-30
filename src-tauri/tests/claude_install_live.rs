#[cfg(windows)]
#[tokio::test]
#[ignore = "downloads the official Claude executable"]
async fn installs_official_claude_in_clean_profile() {
    let root = std::env::temp_dir().join(format!("claude-install-test-{}", uuid::Uuid::new_v4()));
    let dirs = eud_agent_lib::config::DataDirs::from_bases(
        &root.join("roaming"), &root.join("local"),
    );
    eud_agent_lib::claude_auth::install(&dirs).await.unwrap();
    assert!(dirs.claude_bin_dir().join("claude.exe").is_file());
    std::fs::remove_dir_all(root).unwrap();
}

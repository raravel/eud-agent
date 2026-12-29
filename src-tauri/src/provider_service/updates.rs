use super::{ProviderId, ProviderService};
use crate::{bootstrap, claude_auth, config::DataDirs};
use semver::Version;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, Ordering},
    time::Duration,
};
use tauri::ipc::Channel;

#[derive(Clone, serde::Serialize)]
pub struct Update {
    managed: bool,
    current: Option<String>,
    latest: Option<String>,
    percent: Option<u8>,
    updated: bool,
}

struct Progress<'a> {
    channel: &'a Channel<Update>,
    state: &'a Update,
    last: AtomicU8,
    part: AtomicU8,
}

impl Progress<'_> {
    fn report(&self, percent: u8) {
        let percent = percent.min(99);
        if self.last.fetch_max(percent, Ordering::Relaxed) < percent {
            let _ = self.channel.send(Update {
                percent: Some(percent),
                ..self.state.clone()
            });
        }
    }
}

impl bootstrap::ProgressEmitter for Progress<'_> {
    fn emit(&self, stage: &str, pct: u8, _: &str) {
        if stage == "codex_install" && pct == 0 {
            self.part.fetch_add(1, Ordering::Relaxed);
        } else if stage == "bootstrap" {
            let offset = self.part.load(Ordering::Relaxed).saturating_sub(1) as u16;
            self.report(((100 * offset + pct as u16) / 3) as u8);
        }
    }
}

fn executable(dirs: &DataDirs, provider: ProviderId) -> Result<(PathBuf, bool), String> {
    let config = dirs.load_config().map_err(|_| "config")?;
    let (path, managed, custom) = match provider {
        ProviderId::Codex => (
            crate::codex_client::resolve_codex_cmd_for(dirs, &config).map_err(|_| "missing")?,
            dirs.codex_bin_dir().join(bootstrap::CODEX_BIN_FILENAME),
            config.providers.codex.executable_override,
        ),
        ProviderId::ClaudeCode => (
            claude_auth::resolve_claude_cmd(dirs, &config).map_err(|_| "missing")?,
            dirs.claude_bin_dir().join(claude_auth::CLAUDE_BIN_FILENAME),
            config.providers.claude_code.executable_override,
        ),
        _ => return Err("unsupported".into()),
    };
    let owned = path == managed
        && custom.as_deref().unwrap_or("").trim().is_empty()
        && (provider != ProviderId::Codex || cfg!(windows))
        && !managed.is_symlink()
        && !managed.parent().is_some_and(Path::is_symlink);
    Ok((path, owned))
}

fn parse_version(raw: &str) -> Result<Version, String> {
    raw.split_whitespace()
        .find_map(|word| {
            Version::parse(word.trim_start_matches("rust-").trim_start_matches('v')).ok()
        })
        .ok_or_else(|| "version".into())
}

async fn version(path: &Path) -> Result<Version, String> {
    let mut cmd = tokio::process::Command::new(path);
    cmd.arg("--version")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DISABLE_UPDATES", "1");
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .map_err(|_| "version")?
        .map_err(|_| "version")?;
    if !out.status.success() {
        return Err("version".into());
    }
    parse_version(&String::from_utf8_lossy(&out.stdout))
}

#[tauri::command]
pub async fn provider_cli_update(
    service: tauri::State<'_, ProviderService>,
    provider: ProviderId,
    apply: bool,
    automatic: bool,
    progress: Channel<Update>,
) -> Result<Update, String> {
    let (slot, lock) = match provider {
        ProviderId::Codex => (0, &service.inner.codex_lock),
        ProviderId::ClaudeCode => (1, &service.inner.claude_lock),
        _ => return Err("unsupported".into()),
    };
    let _single = service.inner.update_locks[slot]
        .try_lock()
        .map_err(|_| "busy")?;
    let dirs = service.dirs();
    let (path, managed) = executable(dirs, provider)?;
    let mut state = Update {
        managed,
        current: None,
        latest: None,
        percent: None,
        updated: false,
    };
    if automatic && !managed {
        return Ok(state);
    }
    let _ = progress.send(state.clone());
    let current = version(&path).await?;
    state.current = Some(current.to_string());
    let _ = progress.send(state.clone());
    enum Release {
        Codex(bootstrap::CodexReleaseSpec),
        Claude(reqwest::Client, String),
    }
    let (latest, release) = if provider == ProviderId::Codex {
        let release = bootstrap::fetch_codex_release()
            .await
            .map_err(|_| "network")?;
        (parse_version(&release.version)?, Release::Codex(release))
    } else {
        let (client, tag) =
            tokio::time::timeout(Duration::from_secs(20), claude_auth::latest_release())
                .await
                .map_err(|_| "network")?
                .map_err(|_| "network")?;
        (parse_version(&tag)?, Release::Claude(client, tag))
    };
    state.latest = Some(latest.to_string());
    if !managed || !apply || latest <= current {
        return Ok(state);
    }
    state.percent = Some(0);
    let _ = progress.send(state.clone());
    if service.is_busy(provider) {
        return Err("busy".into());
    }
    let bin = path.parent().ok_or("missing")?;
    let stage = tempfile::tempdir_in(bin.parent().ok_or("missing")?).map_err(|_| "install")?;
    let reporter = Progress {
        channel: &progress,
        state: &state,
        last: AtomicU8::new(0),
        part: AtomicU8::new(0),
    };
    let staged = match release {
        Release::Codex(spec) => tokio::time::timeout(
            Duration::from_secs(600),
            bootstrap::install_codex_release(stage.path(), &spec, &reporter),
        )
        .await
        .map_err(|_| "network")?
        .map_err(|_| "download")?,
        Release::Claude(client, tag) => {
            let file = stage.path().join(claude_auth::CLAUDE_BIN_FILENAME);
            claude_auth::download_release(&client, &tag, &file, |pct| reporter.report(pct))
                .await
                .map_err(|_| "download")?;
            file
        }
    };
    if version(&staged).await? != latest {
        return Err("version".into());
    }
    let _guard = lock.lock().await;
    if service.is_busy(provider)
        || executable(dirs, provider)? != (path.clone(), true)
        || version(&path).await? != current
    {
        return Err("busy".into());
    }
    let busy = service.inner.busy.lock();
    if busy.contains_key(&provider) {
        return Err("busy".into());
    }
    if provider == ProviderId::Codex {
        bootstrap::swap_codex_bin(bin, stage.path()).map_err(|_| "install")?;
    } else {
        std::fs::rename(staged, path).map_err(|_| "install")?;
    }
    drop(busy);
    state.current = state.latest.clone();
    state.updated = true;
    state.percent = None;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "downloads and verifies the official Claude Code executable"]
    async fn claude_update_download_smoke() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(claude_auth::CLAUDE_BIN_FILENAME);
        let (client, tag) = claude_auth::latest_release().await.unwrap();
        let progress = AtomicU8::new(0);
        claude_auth::download_release(&client, &tag, &path, |pct| {
            progress.store(pct, Ordering::Relaxed);
        })
        .await
        .unwrap();
        assert_eq!(progress.load(Ordering::Relaxed), 100);
        assert_eq!(version(&path).await.unwrap(), parse_version(&tag).unwrap());
    }

    #[test]
    fn cli_update_versions_compare_numerically() {
        assert!(
            parse_version("rust-v0.180.0").unwrap() > parse_version("codex-cli 0.99.0").unwrap()
        );
        assert_eq!(
            parse_version("2.1.222 (Claude Code)").unwrap(),
            Version::new(2, 1, 222)
        );
        assert!(parse_version("invalid").is_err());
    }

    #[test]
    fn cli_update_respects_external_override() {
        let root = tempfile::tempdir().unwrap();
        let dirs = DataDirs::from_bases(root.path(), root.path());
        std::fs::create_dir_all(dirs.claude_bin_dir()).unwrap();
        let file = dirs.claude_bin_dir().join(claude_auth::CLAUDE_BIN_FILENAME);
        std::fs::write(&file, b"").unwrap();
        assert!(executable(&dirs, ProviderId::ClaudeCode).unwrap().1);
        let mut config = dirs.load_config().unwrap();
        config.providers.claude_code.executable_override =
            Some(file.to_string_lossy().into_owned());
        dirs.save_config(&config).unwrap();
        assert!(!executable(&dirs, ProviderId::ClaudeCode).unwrap().1);
    }
}

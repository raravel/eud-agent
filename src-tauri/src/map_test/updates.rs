use super::*;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(super) struct Asset {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(super) struct Release {
    pub engine: String,
    pub tag: String,
    pub files: [Asset; 5],
}

fn version(s: &str) -> Option<[u32; 3]> {
    s.split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        })
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()
}

impl Release {
    pub fn legacy() -> Self {
        Self {
            engine: ENGINE_VERSION.into(),
            tag: MOD_RELEASE.into(),
            files: std::array::from_fn(|i| {
                let (sha256, bytes) = if i == 0 {
                    (ENGINE_SHA256, ENGINE_BYTES)
                } else {
                    (MOD_JARS[i - 1].sha256, MOD_JARS[i - 1].bytes)
                };
                Asset {
                    sha256: sha256.into(),
                    bytes,
                }
            }),
        }
    }

    pub fn key(&self) -> anyhow::Result<([u32; 3], u32)> {
        let (base, revision) = self
            .tag
            .strip_prefix('v')
            .and_then(|s| s.split_once("-eud."))
            .context("Invalid EUD tag")?;
        let key = (
            version(base).context("Invalid mod version")?,
            revision.parse::<u32>()?,
        );
        if version(&self.engine).is_none()
            || self.tag != format!("v{base}-eud.{}", key.1)
            || self.files.iter().any(|f| {
                !(1..=MAX_ENGINE_BYTES).contains(&f.bytes)
                    || f.sha256.len() != 64
                    || !f.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            bail!("Invalid SC4J release");
        }
        Ok(key)
    }

    pub fn bundle(&self) -> String {
        format!("sc4j-{}+scr-{}", self.engine, self.tag)
    }

    pub fn url(&self, index: usize) -> String {
        if index == 0 {
            if self.engine == ENGINE_VERSION {
                return ENGINE_URL.into();
            }
            return format!("https://github.com/fogofwarlabs/sc4j/releases/download/v{0}/SC4J-{0}-windows-x64.zip", self.engine);
        }
        format!(
            "https://github.com/raravel/sc4j-scr/releases/download/{}/{}",
            self.tag,
            MOD_JARS[index - 1].file
        )
    }

    pub fn active(dirs: &DataDirs) -> Self {
        fs::read(root_dir(dirs).join("active.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|r| r.key().is_ok())
            .unwrap_or_else(Self::legacy)
    }

    pub async fn latest() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("eud-agent")
            .build()?;
        let mut response = client
            .get("https://github.com/raravel/sc4j-scr/releases/latest/download/runtime.json")
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            let mut published = Self::legacy();
            published.tag = "v0.1.10-eud.3".into();
            published.files[2] = Asset {
                sha256: "ed0f441dac40a2d85fe6ead678cabf1dea03403c87c094fd4c47f62a5573536f".into(),
                bytes: 156944,
            };
            return Ok(published);
        }
        response.error_for_status_ref()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > 16384 {
                bail!("Oversized runtime manifest");
            }
            bytes.extend_from_slice(&chunk);
        }
        let release: Self = serde_json::from_slice(&bytes)?;
        release.key()?;
        Ok(release)
    }
}

pub(super) static FAILED: AtomicBool = AtomicBool::new(false);

pub(super) async fn update(dirs: &DataDirs, app: tauri::AppHandle) -> Result<(), String> {
    if INSTALLING.swap(true, Ordering::AcqRel) {
        return Err(crate::tr!("map_test.install_running").to_string());
    }
    let result = ensure_installed(dirs, &crate::bootstrap::TauriEmitter(app)).await;
    FAILED.store(result.is_err(), Ordering::Release);
    refresh_availability(dirs);
    INSTALLING.store(false, Ordering::Release);
    result.map(|_| ()).map_err(|error| {
        crate::tr!("map_test.install_failed", error = format!("{error:#}")).to_string()
    })
}

pub fn start_updates(app: tauri::AppHandle, dirs: DataDirs) {
    if !cfg!(windows) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let mut checks = tokio::time::interval(Duration::from_secs(86400));
        checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            checks.tick().await;
            if dirs.load_config().is_ok_and(|c| c.map_test.enabled) {
                if let Err(error) = update(&dirs, app.clone()).await {
                    eprintln!("{error}");
                }
            }
        }
    });
}

#[test]
fn validate_release_order_and_paths() {
    let mut r = Release::legacy();
    assert_eq!(r.bundle(), BUNDLE);
    let old = r.key().unwrap();
    r.tag = "v0.3.0-eud.10".into();
    r.engine = "0.3.0".into();
    assert!(r.key().unwrap() > old);
    assert!(r.url(0).ends_with("SC4J-0.3.0-windows-x64.zip"));
    r.engine = "../bad".into();
    assert!(r.key().is_err());
    r.engine = "0.3.0".into();
    r.tag = "v0.3.0-eud.11-beta".into();
    assert!(r.key().is_err());
}

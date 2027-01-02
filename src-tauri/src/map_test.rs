//! Map runtime tests (Windows only).
//!
//! A built map is played headless by game clients (`game.rs`), one per human player, on the compatible
//! SC4J runtime with the mod of `raravel/sc4j-scr-eud-agent`. The pinned engine and mod release are
//! installed together in one directory under LocalAppData, named after both versions (`BUNDLE`). While
//! the runtime is enabled and installed, `build_run` adds a short crash check (`runtime`) to a
//! successful build and the model is offered `map_test_run`, which runs the project's tests
//! (`map_test/test_driver.rs`), and the tools `game_*`, which keep a game open.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Context};
use futures_util::future::join_all;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::bootstrap::process_tree::ProcessCancellation;
use crate::bootstrap::{sha256_file, ProgressEmitter};
use crate::config::DataDirs;
use crate::game::client::StartFailure;
use crate::game::group::{cancellable, report, GameGroup, Limits};
use crate::game::launch::{first_humans, human_slots, GameOptions};
use crate::game::trace::{read_profile, start_profile, Trace};
pub mod debug;
pub mod test_driver;
use test_driver::TestFiles;

/// The SC4J engine release whose runtime (JDK and engine jars) runs the clients.
pub const ENGINE_VERSION: &str = "0.5.0";
const ENGINE_URL: &str =
    "https://github.com/fogofwarlabs/sc4j/releases/download/v0.5.0/SC4J-0.5.0-windows-x64.zip";
const ENGINE_SHA256: &str = "c61ff9a221a64b4cd8ff171d788600bf8131718d2ed85403d9e857aeb0844b4e";
const ENGINE_BYTES: u64 = 164_615_913;
const ENGINE_ARCHIVE: &str = "SC4J-0.5.0-windows-x64.zip";
/// The single top folder of the engine archive.
const ENGINE_ROOT: &str = "SC4J-0.5.0";
/// The parts of the engine distribution the clients need: the JDK, the engine jars and the licence texts.
const ENGINE_KEPT: [&str; 5] = ["java/", "runtime/", "licenses/", "LICENSE", "NOTICE"];
const MAX_ENGINE_FILES: usize = 4_000;
const MAX_ENGINE_BYTES: u64 = 768 * 1024 * 1024;

/// The release of `raravel/sc4j-scr-eud-agent` holding the SC:R mod built for [`ENGINE_VERSION`].
pub const MOD_RELEASE: &str = "v0.1.1";

/// A jar of [`MOD_RELEASE`], downloaded from that release.
struct ModJar {
    file: &'static str,
    sha256: &'static str,
    bytes: u64,
}

/// The SC:R mod.
const MOD_JARS: [ModJar; 1] = [
    ModJar {
        file: "scr-eud-agent.jar",
        sha256: "a9cde57f0270b2510076b83669ebdf9dc6d83e3896f1edf4cc637b5b6361fff8",
        bytes: 6_250_446,
    },
];

/// The install folder name: one immutable bundle per pinned engine and mod release.
pub const BUNDLE: &str = "sc4j-0.5.0+scr-eud-agent-v0.1.1";
const MARKER: &str = ".maptest-install.json";
/// Windows refuses to rename a folder while another program has a file in it open. A virus scanner can read
/// the extracted files for several seconds, longer than `memory::retry_transient` waits (2.5 s), so the
/// rename of the finished install is tried for about 30 s.
const PUBLISH_ATTEMPTS: u32 = 60;
const PUBLISH_RETRY_DELAY: Duration = Duration::from_millis(500);
/// The TypeScript declarations of the objects that test scripts use: the jar below the bundle folder and the
/// entry in it.
const DECLARATIONS: [(&str, &str); 3] = [
    ("engine/runtime/lib/sc4j-engine-0.5.0.jar", "org/fogofwarlabs/sc4j/engine/app/control/control.d.ts"),
    ("scr-eud-agent.jar", "org/fogofwarlabs/sc4j/scr/client/control/scr-control.d.ts"),
    ("scr-eud-agent.jar", "io/github/raravel/screudagent/scr-eud-agent.d.ts"),
];

/// The frames of the crash check after a successful build (about 100 s of game time at the fastest speed).
pub const CRASH_CHECK_FRAMES: u32 = 2400;
/// The wall time one frame may take before the run counts as hung.
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// The wall time a run may take beyond its time limit: for the start of the clients, a last tick that does
/// not end, the report and the end of the clients.
pub const RESPONSE_LIMIT: Duration = Duration::from_secs(40);
/// The longest wall time of one run.
pub const RUN_TIME_LIMIT: Duration = Duration::from_secs(120);
/// A run is not started with less than this left of its tool call's budget.
pub const MIN_RUN_TIME: Duration = Duration::from_secs(15);
/// The ticks before a test or a profile starts: in them the map runs the triggers that prepare it, and a
/// debug map writes the header that locates its trace stack.
const START_TICKS: u32 = 2;

static AVAILABLE: AtomicBool = AtomicBool::new(false);
/// Why map tests are off although they are enabled: the last install failed, or a client could not start for
/// a reason that [`note_failure`] keeps.
static PROBLEM: Mutex<Option<String>> = Mutex::new(None);
/// Gets the changes of [`available`].
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// Whether map tests are offered: enabled in Settings, installed and not known to fail (Windows only).
pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

/// Re-reads the Settings switch and the installed runtime, and returns [`available`].
pub fn refresh_availability(dirs: &DataDirs) -> bool {
    let enabled = dirs
        .load_config()
        .map(|config| config.map_test.enabled)
        .unwrap_or(false);
    let ready = cfg!(windows) && enabled && PROBLEM.lock().is_none() && installed(dirs).is_ok();
    AVAILABLE.store(ready, Ordering::Relaxed);
    ready
}

/// Turns map tests off if a client failed because the computer has no OpenGL 3.3 or because the mod does not
/// know the StarCraft build. They stay off until the app starts again or the user turns them on in Settings.
pub fn note_failure(failure: &StartFailure) {
    let problem = match failure.reason {
        "no_graphics" => crate::tr!("map_test.no_graphics", error = failure.message),
        "starcraft_version" => crate::tr!("map_test.starcraft_version", error = failure.message),
        _ => return,
    };
    *PROBLEM.lock() = Some(problem);
    AVAILABLE.store(false, Ordering::Relaxed);
    if let Some(app) = APP.get().cloned() {
        tauri::async_runtime::spawn(
            async move { crate::game::play::announce_availability(&app).await },
        );
    }
}

/// The installed runtime: the java launcher, the engine and the mod.
#[derive(Debug, Clone)]
pub struct RuntimePaths {
    pub java: PathBuf,
    /// The SC4J install folder.
    pub engine: PathBuf,
    /// The jar of the SC:R mod.
    pub game: PathBuf,
    /// The settings of the play window, kept between games and app versions.
    pub play_settings: PathBuf,
}

impl RuntimePaths {
    /// Writes the files of [`DECLARATIONS`] to `build/test/api/` of a project, where the model reads them. A
    /// file that already has the size of its entry is not written again.
    pub fn write_declarations(&self, project: &Path) {
        let folder = project.join("build").join("test").join("api");
        for (jar, entry) in DECLARATIONS {
            let name = entry.rsplit('/').next().unwrap_or(entry);
            if let Err(error) = self.write_declaration(jar, entry, &folder.join(name)) {
                eprintln!("eud-agent: {name} could not be written: {error:#}");
            }
        }
    }

    fn write_declaration(&self, jar: &str, entry: &str, target: &Path) -> anyhow::Result<()> {
        let root = self.engine.parent().context("the engine has no folder")?;
        let mut jar = zip::ZipArchive::new(File::open(root.join(jar))?)?;
        let mut entry = jar.by_name(entry)?;
        if fs::metadata(target).is_ok_and(|metadata| metadata.len() == entry.size()) {
            return Ok(());
        }
        fs::create_dir_all(target.parent().context("the declaration has no folder")?)?;
        std::io::copy(&mut entry, &mut File::create(target)?)?;
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledFile {
    path: String,
    bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct InstallMarker {
    bundle: String,
    engine_sha256: String,
    /// The SHA-256 of every [`MOD_JARS`] file, in that order.
    jar_sha256: Vec<String>,
    files: Vec<InstalledFile>,
}

fn root_dir(dirs: &DataDirs) -> PathBuf {
    dirs.app_local_data().join("maptest")
}


fn is_reparse(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    false
}

fn require_plain_directory(path: &Path) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("맵 테스트 폴더가 없습니다: {}", path.display()))?;
    if !metadata.file_type().is_dir() || is_reparse(&metadata) {
        bail!("맵 테스트 폴더가 일반 폴더가 아닙니다: {}", path.display());
    }
    Ok(())
}

/// Validates the installed bundle without hashing it (the archive and jars were hashed when installed):
/// the marker names this bundle's pins, and every listed file is a plain file of the listed size.
pub fn installed(dirs: &DataDirs) -> anyhow::Result<RuntimePaths> {
    validate_runtime(&root_dir(dirs).join(BUNDLE), dirs)
}

fn validate_runtime(dir: &Path, dirs: &DataDirs) -> anyhow::Result<RuntimePaths> {
    require_plain_directory(&dir)?;
    let marker_path = dir.join(MARKER);
    let metadata = fs::symlink_metadata(&marker_path).context("맵 테스트 설치 표식이 없습니다.")?;
    if !metadata.file_type().is_file() || is_reparse(&metadata) || metadata.len() > 1024 * 1024 {
        bail!("맵 테스트 설치 표식이 일반 파일이 아닙니다.");
    }
    let marker: InstallMarker = serde_json::from_slice(&fs::read(&marker_path)?)
        .context("맵 테스트 설치 표식이 올바르지 않습니다.")?;
    if marker.bundle != BUNDLE
        || marker.engine_sha256 != ENGINE_SHA256
        || !marker.jar_sha256.iter().eq(MOD_JARS.iter().map(|jar| jar.sha256))
    {
        bail!("맵 테스트 설치 표식의 버전이 맞지 않습니다.");
    }
    let mut listed = HashSet::new();
    for file in &marker.files {
        let relative = safe_relative_path(&file.path)?;
        let path = dir.join(&relative);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("맵 테스트 설치 파일이 없습니다: {}", file.path))?;
        if !metadata.file_type().is_file() || is_reparse(&metadata) || metadata.len() != file.bytes {
            bail!("맵 테스트 설치 파일이 손상되었습니다: {}", file.path);
        }
        listed.insert(file.path.to_lowercase());
    }
    let java = if cfg!(windows) { "engine/java/bin/java.exe" } else { "engine/java/bin/java" };
    for required in std::iter::once(java).chain(MOD_JARS.iter().map(|jar| jar.file)) {
        if !listed.contains(required) {
            bail!("맵 테스트 설치에 {required}이(가) 없습니다.");
        }
    }
    Ok(RuntimePaths {
        java: dir.join(java),
        engine: dir.join("engine"),
        game: dir.join(MOD_JARS[0].file),
        play_settings: dirs.app_local_data().join("game-settings.json"),
    })
}

/// A relative archive or marker path: `/`-separated, no root, drive, `..`, `.`, empty or Windows-reserved component.
fn safe_relative_path(name: &str) -> anyhow::Result<PathBuf> {
    if name.is_empty() || name.contains('\\') || name.contains('\0') {
        bail!("맵 테스트 파일 경로가 올바르지 않습니다: {name}");
    }
    let trimmed = name.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.as_bytes().get(1) == Some(&b':') {
        bail!("맵 테스트 파일 경로가 절대 경로입니다: {name}");
    }
    let mut path = PathBuf::new();
    for component in trimmed.split('/') {
        if component.is_empty()
            || matches!(component, "." | "..")
            || component.ends_with(['.', ' '])
            || component
                .chars()
                .any(|character| character.is_control() || "<>:\"|?*".contains(character))
        {
            bail!("맵 테스트 파일 경로가 설치 폴더를 벗어납니다: {name}");
        }
        path.push(component);
    }
    Ok(path)
}

/// The engine archive entry below [`ENGINE_ROOT`] the runtime keeps, or `None` for a skipped one.
fn kept_engine_entry(name: &str) -> anyhow::Result<Option<String>> {
    let Some(rest) = name.strip_prefix(ENGINE_ROOT).and_then(|rest| rest.strip_prefix('/')) else {
        if name.trim_end_matches('/') == ENGINE_ROOT {
            return Ok(None);
        }
        bail!("엔진 압축 파일에 예상하지 못한 항목이 있습니다: {name}");
    };
    if rest.is_empty() {
        return Ok(None);
    }
    let kept = ENGINE_KEPT
        .iter()
        .any(|prefix| if prefix.ends_with('/') { rest.starts_with(prefix) } else { rest == *prefix });
    Ok(kept.then(|| rest.to_string()))
}

fn extract_engine(archive_path: &Path, destination: &Path) -> anyhow::Result<Vec<InstalledFile>> {
    let mut archive = zip::ZipArchive::new(File::open(archive_path)?)
        .context("엔진 배포 파일이 올바른 ZIP이 아닙니다.")?;
    if archive.is_empty() || archive.len() > MAX_ENGINE_FILES {
        bail!("엔진 압축 파일의 항목 수가 허용 범위를 벗어났습니다.");
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name().to_owned();
        let Some(relative_name) = kept_engine_entry(&name)? else {
            continue;
        };
        let relative = safe_relative_path(&relative_name)?;
        if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            bail!("엔진 압축 파일에 심볼릭 링크가 있습니다: {name}");
        }
        if !seen.insert(relative_name.trim_end_matches('/').to_lowercase()) {
            bail!("엔진 압축 파일에 중복 경로가 있습니다: {name}");
        }
        let output = destination.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&output)?;
            continue;
        }
        let bytes = entry.size();
        total = total.checked_add(bytes).context("엔진 압축 해제 크기가 넘쳤습니다.")?;
        if total > MAX_ENGINE_BYTES {
            bail!("엔진 압축 해제 크기가 허용 범위를 벗어났습니다.");
        }
        fs::create_dir_all(output.parent().context("엔진 파일에 상위 폴더가 없습니다.")?)?;
        let mut file = File::create_new(&output)?;
        std::io::copy(&mut entry, &mut file)?;
        file.flush()?;
        if file.metadata()?.len() != bytes {
            bail!("엔진 파일이 완전히 기록되지 않았습니다: {name}");
        }
        files.push(InstalledFile {
            path: format!("engine/{}", relative_name),
            bytes,
        });
    }
    Ok(files)
}

pub async fn ensure_installed(
    dirs: &DataDirs,
    emitter: &(dyn ProgressEmitter + Send + Sync),
) -> anyhow::Result<RuntimePaths> {
    if !cfg!(windows) {
        bail!("맵 실행 테스트는 Windows에서만 쓸 수 있습니다.");
    }
    let root = root_dir(dirs);
    fs::create_dir_all(&root)?;
    require_plain_directory(&root)?;
    let target = root.join(BUNDLE);
    if let Ok(runtime) = validate_runtime(&target, dirs) {
        remove_others(&root);
        return Ok(runtime);
    }
    let staging = root.join(format!(".staging-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&staging)?;
    let mut downloads = vec![(ENGINE_URL.to_string(), ENGINE_ARCHIVE, ENGINE_SHA256, ENGINE_BYTES)];
    for jar in &MOD_JARS {
        let url = format!(
            "https://github.com/raravel/sc4j-scr-eud-agent/releases/download/{MOD_RELEASE}/{}",
            jar.file
        );
        downloads.push((url, jar.file, jar.sha256, jar.bytes));
    }
    let result = async {
        for (index, (url, file, sha256, size)) in downloads.into_iter().enumerate() {
            let target = staging.join(file);
            // The engine archive takes 90% of the bar, each jar 2%.
            let stage = Stage {
                inner: emitter,
                first: if index == 0 { 0 } else { 90 + 2 * (index as u8 - 1) },
                span: if index == 0 { 90 } else { 2 },
            };
            tokio::time::timeout(
                Duration::from_secs(600),
                crate::bootstrap::download_to_tmp(&url, &target, file, &stage),
            ).await.context("SC4J download timed out")??;
            let bytes = fs::metadata(&target)?.len();
            if bytes != size {
                bail!(
                    "{}의 크기가 고정값과 다릅니다 ({bytes} != {}).",
                    file,
                    size
                );
            }
            if !sha256_file(&target)?.eq_ignore_ascii_case(sha256) {
                bail!("{file} SHA-256 mismatch");
            }
        }
        emitter.emit("map_test_install", 98, "extract");
        let payload = staging.join("payload");
        let staged = staging.clone();
        let dirs_copy = dirs.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            fs::create_dir(&payload)?;
            let mut files = extract_engine(&staged.join(ENGINE_ARCHIVE), &payload.join("engine"))?;
            for jar in &MOD_JARS {
                fs::rename(staged.join(jar.file), payload.join(jar.file))?;
                files.push(InstalledFile {
                    path: jar.file.to_string(),
                    bytes: jar.bytes,
                });
            }
            files.sort_by(|left, right| left.path.cmp(&right.path));
            let marker = InstallMarker {
                bundle: BUNDLE.to_string(),
                engine_sha256: ENGINE_SHA256.to_string(),
                jar_sha256: MOD_JARS.iter().map(|jar| jar.sha256.to_string()).collect(),
                files,
            };
            fs::write(payload.join(MARKER), serde_json::to_vec(&marker)?)?;
            validate_runtime(&payload, &dirs_copy)?;
            Ok(())
        })
        .await
        .context("맵 테스트 압축 해제 작업이 중단되었습니다.")??;
        if target.exists() {
            fs::remove_dir_all(&target).context("손상된 맵 테스트 설치를 지우지 못했습니다.")?;
        }
        let mut attempts = 1;
        while let Err(error) = fs::rename(staging.join("payload"), &target) {
            let held = error
                .raw_os_error()
                .is_some_and(|code| crate::memory::TRANSIENT_OS_ERRORS.contains(&code));
            if !held || attempts == PUBLISH_ATTEMPTS {
                return Err(error).context("맵 테스트 설치를 게시하지 못했습니다.");
            }
            attempts += 1;
            tokio::time::sleep(PUBLISH_RETRY_DELAY).await;
        }
        validate_runtime(&target, dirs)
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    if result.is_ok() {
        remove_others(&root);
        emitter.emit("map_test_install", 100, "done");
    }
    result
}

/// Deletes the bundles of other app versions and the staging folders of interrupted installs. Files that are
/// in use stay until the next start of the app.
fn remove_others(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.file_name() != BUNDLE && require_plain_directory(&entry.path()).is_ok() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Maps a download's own 0..=100 onto its share of the install progress.
struct Stage<'a> {
    inner: &'a (dyn ProgressEmitter + Send + Sync),
    first: u8,
    span: u8,
}

impl ProgressEmitter for Stage<'_> {
    fn emit(&self, _stage: &str, pct: u8, detail: &str) {
        let scaled = self.first as u32 + self.span as u32 * pct.min(100) as u32 / 100;
        self.inner.emit("map_test_install", scaled as u8, detail);
    }
}

/// Deletes every downloaded runtime file.
pub fn remove_installed(dirs: &DataDirs) -> anyhow::Result<()> {
    let root = root_dir(dirs);
    match fs::symlink_metadata(&root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(_) => require_plain_directory(&root)?,
    }
    fs::remove_dir_all(&root).context("맵 테스트 파일을 지우지 못했습니다. 실행 중인 테스트가 끝난 뒤 다시 시도하세요.")?;
    Ok(())
}

/// One run of a map.
#[derive(Debug, Clone)]
pub struct RunRequest<'a> {
    pub map: &'a Path,
    /// The map it was built from.
    pub source_map: Option<&'a Path>,
    /// A test file, or the folder of a test for several players. Without it the map runs by itself.
    pub script: Option<&'a Path>,
    /// The ticks of a run without a test.
    pub frames: Option<u32>,
    /// The trace file of a debug build.
    pub epmap: Option<&'a Path>,
    pub profile: bool,
    pub time_limit: Duration,
    /// Where the screenshots of a test are written.
    pub shots_dir: Option<&'a Path>,
    pub gallery: Option<&'a crate::game::gallery::Gallery>,
    /// The humans of a run without a script (1..=8; the map's human slots cap it).
    pub players: Option<u8>,
    /// Where a multiplayer run writes the desync dump of each player at the first Sync mismatch.
    pub desync_dir: Option<&'a Path>,
}

/// Plays a map and returns its report. `Err` only when the run could not happen at all
/// (not installed, no StarCraft data, a cancelled call); a map failure or a failed start is a report.
pub fn run(
    dirs: &DataDirs,
    request: &RunRequest<'_>,
    cancellation: Option<&ProcessCancellation>,
) -> Result<Value, String> {
    run_inner(dirs, request, cancellation, None)
}

fn run_inner(
    dirs: &DataDirs,
    request: &RunRequest<'_>,
    cancellation: Option<&ProcessCancellation>,
    debug: Option<&debug::Session>,
) -> Result<Value, String> {
    let runtime = installed(dirs).map_err(|error| {
        format!("맵 실행 테스트가 설치되어 있지 않습니다: {error}. 사용자가 설정 → 컴파일에서 맵 실행 테스트를 켜야 합니다.")
    })?;
    let starcraft = crate::map_context::resolve_starcraft_path(dirs)?;
    let slots = human_slots(request.map, request.source_map);
    let files = match request.script.map(TestFiles::read).transpose() {
        Ok(files) => files,
        Err(error) => return Ok(test_error(&error)),
    };
    let humans = match &files {
        Some(files) => match files.humans(&slots) {
            Ok(humans) => humans,
            Err(error) => return Ok(test_error(&error)),
        },
        None => debug
            .and_then(|debug| debug.humans.clone())
            .unwrap_or_else(|| first_humans(&slots, usize::from(request.players.unwrap_or(1)))),
    };
    let options = GameOptions {
        map: request.map.to_path_buf(),
        starcraft,
        humans,
        force_lan: files.as_ref().is_some_and(TestFiles::force_lan),
        slots,
        window: false,
    };
    let played = crate::game::block_on(cancellable(
        async {
            let run = async {
                let group = GameGroup::start(&runtime, &options).await?;
                if let Some(gallery) = request.gallery {
                    gallery.attach(&group);
                }
                let report = play(&group, request, files.as_ref(), debug).await;
                group.close().await;
                Ok(report)
            };
            tokio::time::timeout(request.time_limit + RESPONSE_LIMIT, run)
                .await
                .unwrap_or_else(|_| Err(StartFailure::other("게임이 응답하지 않아 닫았습니다.")))
        },
        cancellation,
    ));
    match played {
        None => Err("맵 테스트가 취소되었습니다.".to_string()),
        Some(Ok(report)) => Ok(report),
        Some(Err(failure)) => {
            note_failure(&failure);
            Ok(json!({"runtime": skipped(failure.reason, Some(failure.message))}))
        }
    }
}

/// The report of a test that cannot be played as it is written.
fn test_error(error: &str) -> Value {
    json!({
        "runtime": {"status": "skipped", "reason": "test_error"},
        "script": {"status": "error", "error": error},
    })
}

async fn play(
    group: &GameGroup,
    request: &RunRequest<'_>,
    files: Option<&TestFiles>,
    debug: Option<&debug::Session>,
) -> Value {
    let trace = request.epmap.and_then(Trace::read);
    let limits = Limits {
        time: request.time_limit,
        tick: FRAME_TIMEOUT,
    };
    let first = &group.clients()[0];
    let frames = request.frames.unwrap_or(CRASH_CHECK_FRAMES);
    let mut ticks = frames;
    if let Some(debug) = debug {
        debug.start(group).await;
    }
    if request.profile || files.is_some() {
        let clients = group.clients().iter();
        join_all(clients.map(|client| client.advance(START_TICKS, limits.time, limits.tick))).await;
        ticks = ticks.saturating_sub(START_TICKS).max(1);
    }
    if request.profile {
        start_profile(first, trace.as_ref()).await;
    }
    let mut debugged = None;
    let (ends, script) = match (files, debug) {
        (Some(files), _) => {
            let (ends, script) =
                test_driver::play(group, files, limits, trace.as_ref(), request.shots_dir).await;
            if let Some(debug) = debug {
                debugged = Some(debug.recorded(group).await);
            }
            (ends, Some(script))
        }
        (None, Some(debug)) => {
            let (ends, section) = debug.play(group, frames, limits, trace.as_ref()).await;
            debugged = Some(section);
            (ends, None)
        }
        (None, None) => (group.advance(ticks, limits, trace.as_ref()).await, None),
    };
    let mut report = report(group.humans(), &ends, files.is_none().then_some(frames));
    if report["runtime"]["status"] == "desync" {
        if let Some(folder) = request.desync_dir {
            report["runtime"]["dumps"] = json!(group.take_desync_dumps(folder));
        }
    }
    if let Some(script) = script {
        if script["status"] == "incomplete" && report["runtime"]["status"] == "ok" {
            report["runtime"]["stoppedBy"] = json!("time_limit");
        }
        report["script"] = script;
        let console = test_console(group);
        if !console.is_null() {
            report["js"] = console;
        }
    }
    if request.profile {
        if let Some(profile) = read_profile(first, trace.as_ref()).await {
            report["profile"] = profile;
        }
    }
    if let Some(mut debugged) = debugged {
        debugged["setup"] = json!(group.humans());
        report["debug"] = debugged;
    }
    report
}

/// The console lines of every client, or null without any.
fn test_console(group: &GameGroup) -> Value {
    let several = group.clients().len() > 1;
    let mut lines = Vec::new();
    let mut omitted = 0;
    for (index, client) in group.clients().iter().enumerate() {
        let (console, dropped) = client.take_console();
        omitted += dropped;
        for line in console {
            let mut shown = json!(line);
            if several {
                shown["player"] = json!(index + 1);
            }
            lines.push(shown);
        }
    }
    if lines.is_empty() {
        return Value::Null;
    }
    json!({"log": lines, "omittedLines": omitted})
}

/// The `runtime` summary of a crash check for the `build_run` observation.
pub fn crash_check_summary(report: &Value) -> Value {
    let mut runtime = report
        .get("runtime")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    copy_field(report, &mut runtime, "framesRun");
    copy_field(report, &mut runtime, "framesPlanned");
    copy_field(report, &mut runtime, "players");
    add_status_note(&mut runtime);
    Value::Object(runtime)
}

/// The `runtime` of a crash check that did not run.
pub fn skipped(reason: &str, detail: Option<String>) -> Value {
    let mut runtime = json!({"status": "skipped", "reason": reason});
    if let Some(detail) = detail {
        runtime["detail"] = Value::String(detail);
    }
    runtime
}

fn copy_field(from: &Value, to: &mut Map<String, Value>, key: &str) {
    if let Some(value) = from.get(key) {
        to.insert(key.to_string(), value.clone());
    }
}

/// Adds the model-facing reading of a runtime status.
fn add_status_note(runtime: &mut Map<String, Value>) {
    let note = match runtime.get("status").and_then(Value::as_str) {
        Some("unsupported") => Some(
            "에뮬레이터가 지원하지 않는 기법입니다. 맵 버그가 아니므로 이 결과 때문에 코드를 바꾸지 마세요. 실제 게임 확인을 사용자에게 맡기세요.",
        ),
        Some("failed") => Some(
            "맵이 에뮬레이터에서 실행 중 멈췄습니다. address가 있으면 EUD가 읽거나 쓴 잘못된 주소입니다. 같은 턴 안에서 원인을 고치세요. 위치가 필요하면 map_test_run {trace: true}로 실행 중이던 EPS 줄을 확인하세요.",
        ),
        Some("hang") => Some(
            "프레임 하나가 끝나지 않았습니다(트리거 무한 루프 의심). map_test_run {trace: true}로 멈춘 EPS 줄을 확인하고 고치세요.",
        ),
        Some("desync") => Some(
            "멀티플레이 디싱크입니다: 플레이어마다 게임 상태가 달라졌습니다. 실제 게임이면 이 프레임쯤 튕기거나 서로 다른 게임이 됩니다. 로컬 플레이어 조건(getuserplayerid(), IsUserCP()) 안에서 공유 상태(유닛, 자원, 데스, 스위치, 공유 변수, eprintf/CreateUnit 등)를 바꾸는 코드를 찾아 고치세요. dumps의 덤프 파일에 플레이어별 상태가 있습니다.",
        ),
        Some("skipped") => Some(
            "맵을 실행하지 못했거나 실행이 중간에 끊겼습니다(reason). 맵이 통과한 것도 실패한 것도 아니므로 이 결과 때문에 맵 코드를 바꾸지 마세요.",
        ),
        _ => None,
    };
    if let Some(note) = note {
        runtime.insert("note".to_string(), Value::String(note.to_string()));
    }
    if runtime.get("stoppedBy").and_then(Value::as_str) == Some("time_limit") {
        runtime.insert(
            "note".to_string(),
            Value::String("시간 한도 안에 다 돌지 못했습니다. 실패가 아니며 framesRun까지만 확인되었습니다.".to_string()),
        );
    }
}

/// Bounds one script report for the model: passed text checks drop the screen they read, and long lists are cut.
pub fn test_report_for_model(path: &str, report: &Value) -> Value {
    let mut out = Map::new();
    out.insert("path".to_string(), Value::String(path.to_string()));
    let script = report.get("script").cloned().unwrap_or(Value::Null);
    let status = script
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("error")
        .to_string();
    let result = match status.as_str() {
        "passed" => "passed",
        "failed" | "incomplete" => "failed",
        "inconclusive" => "inconclusive",
        _ => "error",
    };
    let runtime_status = report.pointer("/runtime/status").and_then(Value::as_str);
    let result = match runtime_status {
        Some("failed" | "hang" | "desync") => "failed",
        Some("unsupported") => "inconclusive",
        Some("skipped")
            if matches!(status.as_str(), "passed" | "incomplete") || script.is_null() =>
        {
            "not_run"
        }
        _ => result,
    };
    out.insert("result".to_string(), Value::String(result.to_string()));
    out.insert("scriptStatus".to_string(), Value::String(status));
    let mut runtime = report
        .get("runtime")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    add_status_note(&mut runtime);
    out.insert("runtime".to_string(), Value::Object(runtime));
    if let Some(expects) = script.get("expects").and_then(Value::as_array) {
        let bounded: Vec<Value> = expects
            .iter()
            .take(100)
            .map(|expect| {
                let mut expect = expect.clone();
                if expect.get("ok") == Some(&Value::Bool(true)) && expect.get("actual").is_some_and(Value::is_array) {
                    if let Some(object) = expect.as_object_mut() {
                        object.remove("actual");
                    }
                }
                expect
            })
            .collect();
        out.insert("expects".to_string(), Value::Array(bounded));
        if expects.len() > 100 {
            out.insert("omittedExpects".to_string(), json!(expects.len() - 100));
        }
    }
    for key in ["error", "noChecks"] {
        copy_field(&script, &mut out, key);
    }
    for key in [
        "framesRun",
        "framesPlanned",
        "players",
        "screenText",
        "playerScreens",
        "units",
        "profile",
    ] {
        copy_field(report, &mut out, key);
    }
    if let Some(shots) = script.get("shots").and_then(Value::as_array) {
        out.insert("shots".to_string(), Value::Array(shots.iter().take(16).cloned().collect()));
    }
    if let Some(log) = js_log_for_model(report) {
        out.insert("jsLog".to_string(), log);
    }
    Value::Object(out)
}

/// The most script log lines one test result shows the model: the newest, which hold the error that ended it.
const JS_LOG_LINES: usize = 30;
/// The longest log message shown, in characters.
const JS_LOG_MESSAGE_CHARS: usize = 300;

/// The newest lines of a JavaScript test's log (`console.*` and the script errors), or `None` without any.
fn js_log_for_model(report: &Value) -> Option<Value> {
    let lines = report.get("js")?.get("log")?.as_array()?;
    if lines.is_empty() {
        return None;
    }
    let skip = lines.len().saturating_sub(JS_LOG_LINES);
    let shown: Vec<Value> = lines[skip..]
        .iter()
        .map(|line| {
            let mut line = line.clone();
            if let Some(message) = line.get("message").and_then(Value::as_str) {
                if message.chars().count() > JS_LOG_MESSAGE_CHARS {
                    let cut: String = message.chars().take(JS_LOG_MESSAGE_CHARS).collect();
                    line["message"] = Value::String(format!("{cut}…"));
                }
            }
            line
        })
        .collect();
    let mut log = json!({"lines": shown});
    let omitted = skip as u64
        + report
            .get("js")
            .and_then(|js| js.get("omittedLines"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
    if omitted > 0 {
        log["omittedLines"] = json!(omitted);
    }
    Some(log)
}

/// The most shots one `map_test_run` shows the model as pictures; later ones are listed by path.
pub const SHOTS_SHOWN: usize = 4;

/// Puts up to [`SHOTS_SHOWN`] screenshots side by side, two to a row, as one PNG image envelope
/// (`{mimeType, width, height, data}`): a tool result carries one image.
pub fn shot_sheet(files: &[PathBuf]) -> Result<Value, String> {
    use base64::Engine as _;
    let mut pictures = Vec::new();
    for file in files.iter().take(SHOTS_SHOWN) {
        let picture = image::open(file)
            .map_err(|error| format!("스크린샷 {}을(를) 읽지 못했습니다: {error}", file.display()))?
            .to_rgb8();
        pictures.push(picture);
    }
    if pictures.is_empty() {
        return Err("스크린샷이 없습니다.".to_string());
    }
    let cell_width = pictures.iter().map(|picture| picture.width()).max().unwrap_or(0);
    let cell_height = pictures.iter().map(|picture| picture.height()).max().unwrap_or(0);
    let columns = pictures.len().min(2) as u32;
    let rows = (pictures.len() as u32).div_ceil(2);
    let mut sheet = image::RgbImage::new(cell_width * columns, cell_height * rows);
    for (index, picture) in pictures.iter().enumerate() {
        let index = index as u32;
        image::imageops::replace(
            &mut sheet,
            picture,
            i64::from((index % 2) * cell_width),
            i64::from((index / 2) * cell_height),
        );
    }
    let (width, height) = sheet.dimensions();
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(sheet)
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .map_err(|error| format!("스크린샷을 묶지 못했습니다: {error}"))?;
    Ok(json!({
        "mimeType": "image/png",
        "width": width,
        "height": height,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Settings → 컴파일 → 맵 실행 테스트.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapTestSettingsView {
    /// Windows only.
    pub supported: bool,
    pub enabled: bool,
    pub installed: bool,
    pub installing: bool,
    /// Why the installed tests cannot run, or why the download failed.
    pub problem: Option<String>,
    pub bundle: String,
    pub download_bytes: u64,
}

fn settings_view(dirs: &DataDirs) -> MapTestSettingsView {
    let enabled = dirs
        .load_config()
        .map(|config| config.map_test.enabled)
        .unwrap_or(false);
    let installed = installed(dirs).is_ok();
    MapTestSettingsView {
        supported: cfg!(windows),
        enabled,
        installed,
        installing: INSTALLING.load(Ordering::Relaxed),
        problem: PROBLEM.lock().clone().filter(|_| enabled),
        bundle: BUNDLE.to_string(),
        download_bytes: ENGINE_BYTES + MOD_JARS.iter().map(|jar| jar.bytes).sum::<u64>(),
    }
}

/// Installs the files of this app version if they are missing, and offers map tests.
async fn install(dirs: &DataDirs, app: &tauri::AppHandle) -> Result<(), String> {
    if INSTALLING.swap(true, Ordering::AcqRel) {
        return Err(crate::tr!("map_test.install_running"));
    }
    *PROBLEM.lock() = None;
    let result = ensure_installed(dirs, &crate::bootstrap::TauriEmitter(app.clone()))
        .await
        .map(|_| ())
        .map_err(|error| crate::tr!("map_test.install_failed", error = format!("{error:#}")));
    *PROBLEM.lock() = result.as_ref().err().cloned();
    refresh_availability(dirs);
    INSTALLING.store(false, Ordering::Release);
    crate::game::play::announce_availability(app).await;
    result
}

/// Called at the start of the app: deletes old run folders, and installs the files of this app version in the
/// background if map tests are enabled.
pub fn start_install(app: tauri::AppHandle, dirs: DataDirs) {
    let _ = APP.set(app.clone());
    std::thread::spawn(crate::game::group::remove_old_folders);
    if !cfg!(windows)
        || !dirs
            .load_config()
            .is_ok_and(|config| config.map_test.enabled)
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Err(error) = install(&dirs, &app).await {
            eprintln!("eud-agent: {error}");
        }
    });
}

fn save_enabled(dirs: &DataDirs, enabled: bool) -> Result<(), String> {
    let mut config = dirs.load_config().map_err(|error| error.to_string())?;
    if config.map_test.enabled != enabled {
        config.map_test.enabled = enabled;
        dirs.save_config(&config).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Reads the map test switch and install state.
#[tauri::command]
pub async fn map_test_settings(
    state: tauri::State<'_, crate::ipc::AppManaged>,
) -> Result<MapTestSettingsView, String> {
    let dirs = state.dirs().clone();
    tauri::async_runtime::spawn_blocking(move || settings_view(&dirs))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn map_test_settings_save(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::ipc::AppManaged>,
    enabled: bool,
) -> Result<MapTestSettingsView, String> {
    let dirs = state.dirs().clone();
    if enabled && !cfg!(windows) {
        return Err(crate::tr!("map_test.unsupported").to_string());
    }
    save_enabled(&dirs, enabled)?;
    if enabled {
        install(&dirs, &app).await?;
    }
    let view = tauri::async_runtime::spawn_blocking(move || {
        refresh_availability(&dirs);
        Ok(settings_view(&dirs))
    })
    .await
    .map_err(|error| error.to_string())?;
    crate::game::play::announce_availability(&app).await;
    view
}

/// Turns map tests off and deletes the downloaded runtime.
#[tauri::command]
pub async fn map_test_remove(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::ipc::AppManaged>,
) -> Result<MapTestSettingsView, String> {
    if INSTALLING.load(Ordering::Acquire) {
        return Err(crate::tr!("map_test.install_running").to_string());
    }
    let dirs = state.dirs().clone();
    let view = tauri::async_runtime::spawn_blocking(move || {
        save_enabled(&dirs, false)?;
        refresh_availability(&dirs);
        remove_installed(&dirs)
            .map_err(|error| crate::tr!("map_test.remove_failed", error = format!("{error:#}")).to_string())?;
        Ok(settings_view(&dirs))
    })
    .await
    .map_err(|error| error.to_string())?;
    crate::game::play::announce_availability(&app).await;
    view
}

/// The report of a run without a script: `passed` when the map ran (to the end or the time limit), `inconclusive`
/// on an unsupported technique, `not_run` when it did not start, `failed` otherwise.
pub fn plain_report_for_model(report: &Value) -> Value {
    let mut runtime = report
        .get("runtime")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let result = match runtime.get("status").and_then(Value::as_str) {
        Some("ok") => "passed",
        Some("unsupported") => "inconclusive",
        Some("skipped") => "not_run",
        _ => "failed",
    };
    add_status_note(&mut runtime);
    let mut out = Map::new();
    out.insert("path".to_string(), Value::Null);
    out.insert("result".to_string(), Value::String(result.to_string()));
    out.insert("runtime".to_string(), Value::Object(runtime));
    for key in [
        "framesRun",
        "framesPlanned",
        "players",
        "screenText",
        "playerScreens",
        "units",
        "profile",
    ] {
        copy_field(report, &mut out, key);
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Silent;

    impl ProgressEmitter for Silent {
        fn emit(&self, _stage: &str, _pct: u8, _detail: &str) {}
    }

    /// Downloads the pinned bundle (about 171 MB) and validates it. Rerun after bumping a pin:
    /// `cargo test --lib -- --ignored map_test::tests::the_pinned_bundle_installs`. It installs below a
    /// temporary folder, or below `EUD_MAPTEST_LOCAL_BASE` (a `%LOCALAPPDATA%`-like base) when set.
    #[test]
    #[ignore = "downloads the pinned runtime from GitHub"]
    fn the_pinned_bundle_installs() {
        let temporary = std::env::temp_dir().join(format!("eud-maptest-{}", uuid::Uuid::new_v4().simple()));
        let local = std::env::var_os("EUD_MAPTEST_LOCAL_BASE")
            .map(PathBuf::from)
            .unwrap_or_else(|| temporary.join("local"));
        let dirs = DataDirs::from_bases(&temporary.join("roaming"), &local);
        let runtime = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(ensure_installed(&dirs, &Silent))
            .unwrap();
        assert!(runtime.java.is_file());
        assert!(installed(&dirs).is_ok());
        runtime.write_declarations(&temporary);
        for (_, entry) in DECLARATIONS {
            let name = entry.rsplit('/').next().unwrap();
            assert!(temporary.join("build/test/api").join(name).is_file(), "{name}");
        }
        let _ = fs::remove_dir_all(&temporary);
    }

    #[test]
    fn engine_entries_keep_only_the_runtime_parts() {
        assert_eq!(kept_engine_entry("SC4J-0.5.0/").unwrap(), None);
        assert_eq!(
            kept_engine_entry("SC4J-0.5.0/java/bin/java.exe").unwrap().as_deref(),
            Some("java/bin/java.exe")
        );
        assert_eq!(
            kept_engine_entry("SC4J-0.5.0/runtime/lib/sc4j-engine-0.5.0.jar").unwrap().as_deref(),
            Some("runtime/lib/sc4j-engine-0.5.0.jar")
        );
        assert_eq!(kept_engine_entry("SC4J-0.5.0/LICENSE").unwrap().as_deref(), Some("LICENSE"));
        assert_eq!(kept_engine_entry("SC4J-0.5.0/launcher/lib/a.jar").unwrap(), None);
        assert_eq!(kept_engine_entry("SC4J-0.5.0/SC4J.exe").unwrap(), None);
        assert!(kept_engine_entry("other/java/bin/java.exe").is_err());
    }

    #[test]
    fn relative_paths_refuse_escapes_and_reserved_names() {
        assert!(safe_relative_path("engine/java/bin/java.exe").is_ok());
        for bad in ["../x", "/x", "C:/x", "a\\b", "a/./b", "a/b.", "a/b?", ""] {
            assert!(safe_relative_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_new_bundle_replaces_those_of_earlier_versions() {
        let base = tempfile::tempdir().unwrap();
        let dirs = DataDirs::from_bases(&base.path().join("roaming"), &base.path().join("local"));
        let earlier = root_dir(&dirs).join("sc4j-0.1.9+scr-v0.1.10-eud.4");
        let current = root_dir(&dirs).join(BUNDLE);
        for folder in [&earlier, &current] {
            fs::create_dir_all(folder).unwrap();
        }
        remove_others(&root_dir(&dirs));
        assert!(!earlier.exists() && current.exists());
    }

    /// Plays a map in the installed engine and prints the report:
    /// `cargo test --lib -- --ignored --nocapture map_test::tests::a_map_plays_in_the_installed_engine`.
    /// `EUD_MAPTEST_LOCAL_BASE` is a `%LOCALAPPDATA%`-like base with the install, `EUD_MAPTEST_MAP` the map and
    /// `EUD_MAPTEST_SOURCE` the map it was built from. `EUD_MAPTEST_SCRIPT` is an optional test;
    /// `EUD_MAPTEST_PLAYERS` is the number of players of a run without a test.
    #[test]
    #[ignore = "needs the installed engine, StarCraft and a map"]
    fn a_map_plays_in_the_installed_engine() {
        let path = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let roaming = tempfile::tempdir().unwrap();
        let dirs = DataDirs::from_bases(roaming.path(), &path("EUD_MAPTEST_LOCAL_BASE").unwrap());
        let map = path("EUD_MAPTEST_MAP").unwrap();
        let script = path("EUD_MAPTEST_SCRIPT");
        let epmap = PathBuf::from(format!("{}.epmap", map.display()));
        let report = run(
            &dirs,
            &RunRequest {
                map: &map,
                source_map: path("EUD_MAPTEST_SOURCE").as_deref(),
                script: script.as_deref(),
                frames: None,
                epmap: epmap.is_file().then_some(epmap.as_path()),
                profile: epmap.is_file(),
                time_limit: RUN_TIME_LIMIT,
                shots_dir: Some(roaming.path()),
                gallery: None,
                players: std::env::var("EUD_MAPTEST_PLAYERS")
                    .ok()
                    .and_then(|players| players.parse().ok()),
                desync_dir: Some(roaming.path()),
            },
            None,
        )
        .unwrap();
        println!("{report:#}");
        assert_ne!(report["runtime"]["status"], "skipped");
    }

    #[test]
    fn a_test_cut_off_by_a_closed_client_did_not_run() {
        let report = |status: &str| {
            let report = json!({"runtime": {"status": status}, "script": {"status": "incomplete", "expects": []}});
            test_report_for_model("tests/a.test.js", &report)["result"].clone()
        };
        assert_eq!(report("skipped"), "not_run");
        assert_eq!(report("ok"), "failed");
    }

    #[test]
    fn crash_summary_adds_frames_and_the_unsupported_note() {
        let report = json!({
            "runtime": {"status": "unsupported", "frame": 1, "feature": "UnsupportedOperationException: x"},
            "framesRun": 1, "framesPlanned": 2400, "screenText": ["a"]
        });
        let summary = crash_check_summary(&report);
        assert_eq!(summary["status"], "unsupported");
        assert_eq!(summary["framesRun"], 1);
        assert!(summary["note"].as_str().unwrap().contains("바꾸지 마세요"));
        assert!(summary.get("screenText").is_none());
    }

    #[test]
    fn a_desync_fails_the_run_and_keeps_every_players_screen() {
        let players = json!([{"index": 1, "slot": 1, "name": "tester1"}, {"index": 2, "slot": 2, "name": "tester2"}]);
        let report = json!({
            "runtime": {"status": "desync", "frame": 107, "players": [1, 2], "dumps": ["a.txt", "b.txt"]},
            "players": players,
            "screenText": ["one"],
            "playerScreens": [{"player": 2, "screenText": ["two"]}],
            "framesRun": 107,
            "script": {"status": "failed", "expects": []}
        });

        let summary = crash_check_summary(&report);
        assert_eq!(summary["status"], "desync");
        assert_eq!(summary["players"], players);
        assert!(summary["note"].as_str().unwrap().contains("디싱크"));

        let plain = plain_report_for_model(&report);
        assert_eq!(plain["result"], "failed");
        assert_eq!(plain["playerScreens"][0]["screenText"][0], "two");

        let test = test_report_for_model("tests/mp.test.js", &report);
        assert_eq!(test["result"], "failed");
        assert_eq!(test["runtime"]["dumps"][1], "b.txt");
        assert_eq!(test["players"], players);
        assert_eq!(test["playerScreens"][0]["player"], 2);
    }

    #[test]
    fn a_time_limited_run_is_not_a_failure() {
        let report = json!({"runtime": {"status": "ok", "stoppedBy": "time_limit", "frame": 735}, "framesRun": 735});
        let summary = crash_check_summary(&report);
        assert!(summary["note"].as_str().unwrap().contains("실패가 아니며"));
    }

    #[test]
    fn test_reports_drop_the_screen_of_passed_text_checks() {
        let report = json!({
            "runtime": {"status": "ok"},
            "script": {"status": "failed", "expects": [
                {"line": 3, "expect": "expect text contains \"a\"", "ok": true, "actual": ["a"], "frame": 10},
                {"line": 4, "expect": "expect text contains \"b\"", "ok": false, "actual": ["a"], "frame": 10}
            ]},
            "framesRun": 10
        });
        let bounded = test_report_for_model("tests/a.mtest", &report);
        assert_eq!(bounded["result"], "failed");
        assert!(bounded["expects"][0].get("actual").is_none());
        assert_eq!(bounded["expects"][1]["actual"], json!(["a"]));
    }

    #[test]
    fn a_test_that_did_not_start_is_neither_passed_nor_failed() {
        let report = json!({"runtime": {"status": "skipped", "reason": "runner_error"}});
        assert_eq!(
            test_report_for_model("tests/a.test.js", &report)["result"],
            "not_run"
        );
        assert_eq!(plain_report_for_model(&report)["result"], "not_run");
        let bounded = test_report_for_model("tests/a.test.js", &test_error("old"));
        assert_eq!(bounded["result"], "error");
        assert_eq!(bounded["error"], "old");
    }

    #[test]
    fn javascript_test_reports_carry_the_error_the_stop_and_the_newest_log() {
        let lines: Vec<Value> = (0..40)
            .map(|index| json!({"frame": index, "level": "info", "module": "a.test.js", "message": format!("line {index}")}))
            .collect();
        let report = json!({
            "runtime": {"status": "ok", "stoppedBy": "time_limit"},
            "script": {"status": "incomplete", "expects": []},
            "js": {"log": lines, "omittedLines": 2}
        });
        let bounded = test_report_for_model("tests/a.test.js", &report);
        assert_eq!(bounded["result"], "failed");
        let log = bounded["jsLog"]["lines"].as_array().unwrap();
        assert_eq!(log.len(), JS_LOG_LINES);
        assert_eq!(log.last().unwrap()["message"], "line 39");
        assert_eq!(bounded["jsLog"]["omittedLines"], 12);

        let failed = json!({"runtime": {"status": "ok"},
                            "script": {"status": "error", "expects": [], "error": "test failed: boom (a.test.js:3)"}});
        let bounded = test_report_for_model("tests/a.test.js", &failed);
        assert_eq!(bounded["result"], "error");
        assert_eq!(bounded["error"], "test failed: boom (a.test.js:3)");
        assert!(bounded.get("jsLog").is_none());
    }

    #[test]
    fn test_reports_keep_the_shots() {
        let report = json!({
            "runtime": {"status": "ok"},
            "script": {"status": "passed", "expects": [], "shots": [
                {"line": 2, "name": "start", "frame": 60, "file": "C:/p/build/test/shots/a/start.png", "width": 640, "height": 480},
                {"line": 5, "name": "after", "frame": 90, "error": "unavailable: Window creation failed."}
            ]}
        });
        let bounded = test_report_for_model("tests/a.mtest", &report);
        assert_eq!(bounded["shots"][0]["name"], "start");
        assert_eq!(bounded["shots"][1]["error"], "unavailable: Window creation failed.");
    }

    #[test]
    fn shot_sheets_put_two_shots_per_row() {
        let dir = std::env::temp_dir().join(format!("eud-agent-shot-sheet-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = (0..5)
            .map(|index| {
                let file = dir.join(format!("{index}.png"));
                image::RgbImage::from_pixel(4, 3, image::Rgb([index * 40, 0, 0])).save(&file).unwrap();
                file
            })
            .collect();
        let size = |count: usize| {
            let sheet = shot_sheet(&files[..count]).unwrap();
            (sheet["width"].as_u64().unwrap(), sheet["height"].as_u64().unwrap())
        };
        assert_eq!(size(1), (4, 3));
        assert_eq!(size(2), (8, 3));
        assert_eq!(size(3), (8, 6));
        assert_eq!(size(5), (8, 6), "only the first four are drawn");
        let sheet = shot_sheet(&files[..3]).unwrap();
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(sheet["data"].as_str().unwrap())
            .unwrap();
        let picture = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!(picture.get_pixel(5, 1), &image::Rgb([40, 0, 0]));
        assert_eq!(picture.get_pixel(1, 4), &image::Rgb([80, 0, 0]));
        assert!(shot_sheet(&[]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}

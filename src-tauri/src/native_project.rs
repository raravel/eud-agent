//! Native EUD project authority.
//!
//! The canonical project is a versioned manifest, a real `src/` EPS tree, and sparse JSON
//! DAT overrides. No EUD Editor process, assembly, heartbeat, or file-IPC state participates in
//! reads or writes. All paths are project-relative, slash-separated, and confined beneath the
//! selected project root.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::e2_import::{
    E2ImportManifest, ProjectResource, ProjectResourceSnapshot, ProjectResourceSnapshotEntry,
};
use crate::memory::write_atomic_bytes;

pub const PROJECT_SCHEMA_VERSION: u32 = 2;
pub const LEGACY_PROJECT_SCHEMA_VERSION: u32 = 1;
pub const DAT_SCHEMA_VERSION: u32 = 1;
pub const PYTHON_LOCK_DOMAIN: &[u8] = b"eud-agent/python-lock/v1\0";
pub const PYTHON_LOCK_OS: &str = "windows";
pub const PYTHON_LOCK_ARCH: &str = "x86_64";
pub const MANAGED_UV_VERSION: &str = "0.11.3";
/// Canonical EUD Agent Project manifest filename.
pub const PROJECT_MANIFEST_FILE: &str = "project.eap";
/// Legacy manifest filename accepted only by explicit migration.
pub const LEGACY_PROJECT_MANIFEST_FILE: &str = "project.json";
pub const MAX_DAT_PATCH_CHANGES: usize = 300;
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Longest scenario title (UTF-8 bytes) the manifest stores for a build.
pub const MAX_SCENARIO_TITLE_BYTES: usize = 256;

const STANDARD_DAT_FILE: &str = "dat/standard.json";
const XDAT_FILE: &str = "dat/xdat.json";
const TBL_FILE: &str = "dat/tbl.json";
const REQUIREMENTS_FILE: &str = "dat/requirements.json";
const BUTTONS_FILE: &str = "dat/buttons.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectManifest {
    pub schema_version: u32,
    pub name: String,
    pub source_map: String,
    pub output_map: String,
    pub main_file: String,
    #[serde(default)]
    pub settings: ProjectSettings,
    #[serde(default)]
    pub plugins: Vec<EdsPlugin>,
    pub python_entrypoints: Vec<String>,
    pub python_dependencies: Vec<String>,
    pub python_lock: Option<PythonLock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_compatibility: Option<EditorCompatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2_import: Option<E2ImportManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectManifestV1 {
    schema_version: u32,
    name: String,
    source_map: String,
    output_map: String,
    main_file: String,
    #[serde(default)]
    settings: ProjectSettings,
    #[serde(default)]
    plugins: Vec<EdsPlugin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    editor_compatibility: Option<EditorCompatibility>,
}

impl From<ProjectManifestV1> for ProjectManifest {
    fn from(legacy: ProjectManifestV1) -> Self {
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            name: legacy.name,
            source_map: legacy.source_map,
            output_map: legacy.output_map,
            main_file: legacy.main_file,
            settings: legacy.settings,
            plugins: legacy.plugins,
            python_entrypoints: Vec::new(),
            python_dependencies: Vec::new(),
            python_lock: None,
            editor_compatibility: legacy.editor_compatibility,
            e2_import: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PythonLock {
    pub digest: String,
    pub target: PythonLockTarget,
    pub packages: Vec<PythonLockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PythonLockTarget {
    pub os: String,
    pub arch: String,
    pub python_abi: String,
    pub euddraft_fingerprint: String,
    pub uv_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PythonLockedPackage {
    pub name: String,
    pub version: String,
    pub wheel_filename: String,
    pub wheel_tags: Vec<String>,
    pub artifact_url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectSettings {
    #[serde(default)]
    pub shuffle_payload: bool,
    #[serde(default)]
    pub debug: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_unit_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_field_count: Option<u32>,
    #[serde(default = "default_sector_size")]
    pub sector_size: u32,
    #[serde(default)]
    pub use_custom_tbl: bool,
    /// In-game scenario title the build writes into the OUTPUT map's SPRP
    /// (`{title} {version}` after a release). The source map is untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_title: Option<String>,
    /// Release title the user named, reused by later releases instead of the
    /// source map's scenario title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_title: Option<String>,
}

fn default_sector_size() -> u32 {
    15
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            shuffle_payload: false,
            debug: false,
            decode_unit_name: None,
            object_field_count: None,
            sector_size: default_sector_size(),
            use_custom_tbl: false,
            output_title: None,
            release_title: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EdsPlugin {
    pub section: String,
    #[serde(default)]
    pub entries: Vec<EdsPluginEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EdsPluginEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditorCompatibility {
    pub source_e3s: String,
    pub source_sha256: String,
    #[serde(default)]
    pub opaque_records: Vec<OpaqueEditorRecord>,
    /// epScript import prefixes stripped when this project was imported from an E3S
    /// (`import TriggerEditor.leaf` -> `import leaf`). Export restores them; the field
    /// is additive so manifests written before it stay readable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editor_import_prefixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpaqueEditorRecord {
    pub record_id: u32,
    pub record_type: String,
    pub encoded: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NumericOverride {
    pub before: i64,
    pub after: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextOverride {
    pub before: String,
    pub after: String,
}

pub type NumericFields = BTreeMap<String, NumericOverride>;
pub type NumericObjects = BTreeMap<u32, NumericFields>;
pub type NumericTables = BTreeMap<String, NumericObjects>;
pub type TextObjects = BTreeMap<u32, TextOverride>;
pub type TextTables = BTreeMap<String, TextObjects>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NumericDatDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub tables: NumericTables,
}

impl Default for NumericDatDocument {
    fn default() -> Self {
        Self {
            schema_version: DAT_SCHEMA_VERSION,
            tables: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextDatDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub values: TextObjects,
}

impl Default for TextDatDocument {
    fn default() -> Self {
        Self {
            schema_version: DAT_SCHEMA_VERSION,
            values: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequirementDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub tables: TextTables,
}

impl Default for RequirementDocument {
    fn default() -> Self {
        Self {
            schema_version: DAT_SCHEMA_VERSION,
            tables: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NativeDatState {
    pub standard: NumericDatDocument,
    pub xdat: NumericDatDocument,
    pub tbl: TextDatDocument,
    pub requirements: RequirementDocument,
    pub buttons: TextDatDocument,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum NativeDatChange {
    Dat {
        dat: String,
        object_id: u32,
        field: String,
        before: i64,
        after: i64,
    },
    Xdat {
        dat: String,
        object_id: u32,
        field: String,
        before: i64,
        after: i64,
    },
    Tbl {
        index: u32,
        before: String,
        after: String,
    },
    Requirement {
        dat: String,
        object_id: u32,
        before: String,
        after: String,
    },
    Button {
        set_id: u32,
        before: String,
        after: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeDatPatch {
    pub changes: Vec<NativeDatChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedDatPatch {
    pub change_count: usize,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DatTarget {
    Dat {
        dat: String,
        object_id: u32,
        field: String,
    },
    Xdat {
        dat: String,
        object_id: u32,
        field: String,
    },
    Tbl(u32),
    Requirement {
        dat: String,
        object_id: u32,
    },
    Button(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatScalar {
    Number(i64),
    Text(String),
}

/// One sparse override exactly as the project stores it: which document holds
/// it, how to name it to the user, which target it addresses, and the `before`
/// value it claims is stock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatOverride {
    pub file: &'static str,
    pub label: String,
    pub target: DatTarget,
    pub before: DatScalar,
}

impl NativeDatChange {
    pub fn target(&self) -> DatTarget {
        match self {
            Self::Dat {
                dat,
                object_id,
                field,
                ..
            } => DatTarget::Dat {
                dat: dat.clone(),
                object_id: *object_id,
                field: field.clone(),
            },
            Self::Xdat {
                dat,
                object_id,
                field,
                ..
            } => DatTarget::Xdat {
                dat: dat.clone(),
                object_id: *object_id,
                field: field.clone(),
            },
            Self::Tbl { index, .. } => DatTarget::Tbl(*index),
            Self::Requirement { dat, object_id, .. } => DatTarget::Requirement {
                dat: dat.clone(),
                object_id: *object_id,
            },
            Self::Button { set_id, .. } => DatTarget::Button(*set_id),
        }
    }

    pub fn before(&self) -> DatScalar {
        match self {
            Self::Dat { before, .. } | Self::Xdat { before, .. } => DatScalar::Number(*before),
            Self::Tbl { before, .. }
            | Self::Requirement { before, .. }
            | Self::Button { before, .. } => DatScalar::Text(before.clone()),
        }
    }

    pub fn after(&self) -> DatScalar {
        match self {
            Self::Dat { after, .. } | Self::Xdat { after, .. } => DatScalar::Number(*after),
            Self::Tbl { after, .. }
            | Self::Requirement { after, .. }
            | Self::Button { after, .. } => DatScalar::Text(after.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeProjectStatus {
    pub name: String,
    pub root: String,
    pub source_map: String,
    pub output_map: String,
    pub main_file: String,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSourceFile {
    pub path: String,
    pub content: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSourceSnapshot {
    pub project: String,
    pub identity: String,
    pub main_file: String,
    pub files: Vec<NativeSourceFile>,
    pub revision: String,
}

#[derive(Debug, Clone)]
pub struct NativeProject {
    root: PathBuf,
    manifest_path: PathBuf,
    manifest: ProjectManifest,
    dat: NativeDatState,
}

impl NativeProject {
    pub fn create(root: &Path, manifest: ProjectManifest) -> Result<Self, String> {
        validate_manifest(&manifest)?;
        ensure_no_symlink_components(root)?;
        if root_exists_as_symlink(root)? {
            return Err("native project root must not be a symlink".to_string());
        }
        fs::create_dir_all(root).map_err(stringify_io)?;
        for directory in ["src", "dat", "plugins", "maps", "build"] {
            fs::create_dir_all(root.join(directory)).map_err(stringify_io)?;
        }
        let root = canonical_or_absolute(root)?;
        let project = Self {
            manifest_path: root.join(PROJECT_MANIFEST_FILE),
            root,
            manifest,
            dat: NativeDatState::default(),
        };
        project.validate_resources()?;
        project.save_manifest()?;
        project.save_dat_state()?;
        project.create_source(&project.manifest.main_file, "")?;
        validate_manifest_source_paths(&project)?;
        Ok(project)
    }

    /// Open the sole canonical `.eap` manifest in a project root.
    pub fn open(root: &Path) -> Result<Self, String> {
        ensure_no_symlink_components(root)?;
        let root = fs::canonicalize(root).map_err(|error| {
            format!(
                "native project root '{}' is unavailable: {error}",
                root.display()
            )
        })?;
        if !root.is_dir() {
            return Err(format!(
                "native project root is not a directory: {}",
                root.display()
            ));
        }
        let manifest_path = discover_manifest_path(&root)?;
        reject_legacy_authority(&root)?;
        Self::open_manifest(&manifest_path)
    }

    /// Open an explicitly selected canonical `.eap` file without substituting a sibling.
    pub fn open_manifest(path: &Path) -> Result<Self, String> {
        ensure_no_symlink_components(path)?;
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            format!(
                "native project manifest '{}' is unavailable: {error}",
                path.display()
            )
        })?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Err("native project manifest must be a regular, non-symlink file".to_string());
        }
        if !path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("eap"))
        {
            return Err("native project manifest must use the .eap extension".to_string());
        }
        let manifest_path = fs::canonicalize(path).map_err(stringify_io)?;
        let root = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "native project manifest has no parent directory".to_string())?;
        let manifest = read_project_manifest_v2(&manifest_path)?;
        validate_manifest(&manifest)?;
        let project = Self {
            dat: NativeDatState {
                standard: read_json_or_default(&root.join(STANDARD_DAT_FILE))?,
                xdat: read_json_or_default(&root.join(XDAT_FILE))?,
                tbl: read_json_or_default(&root.join(TBL_FILE))?,
                requirements: read_json_or_default(&root.join(REQUIREMENTS_FILE))?,
                buttons: read_json_or_default(&root.join(BUTTONS_FILE))?,
            },
            root,
            manifest_path,
            manifest,
        };
        project.validate_project_state()?;
        Ok(project)
    }

    /// 명시적으로 선택된 스키마 v1 `.eap`를 검증한 뒤 같은 파일에 v2로 원자 변환한다.
    /// 일반 [`Self::open`]과 [`Self::open_manifest`]는 이 함수를 호출하지 않는다.
    pub(crate) fn migrate_v1_manifest(path: &Path) -> Result<Self, String> {
        ensure_regular_manifest_file(path, "eap")?;
        let manifest = read_project_manifest_v1(path)?;
        let manifest_path = fs::canonicalize(path).map_err(stringify_io)?;
        let root = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| crate::tr!("project.manifest_no_parent"))?;
        let project = Self::from_parts(root, manifest_path, manifest)?;
        project.save_manifest()?;
        Ok(project)
    }

    /// 이전 `project.json`을 검증한 뒤 v2 `project.eap`로 명시적으로 변환한다.
    pub(crate) fn migrate_legacy(root: &Path) -> Result<Self, String> {
        ensure_no_symlink_components(root)?;
        let root = fs::canonicalize(root).map_err(stringify_io)?;
        let legacy_path = root.join(LEGACY_PROJECT_MANIFEST_FILE);
        ensure_regular_manifest_file(&legacy_path, "json")?;
        if !discover_manifest_files(&root)?.is_empty() {
            return Err(crate::tr!("project.manifest_both_present"));
        }
        let manifest = read_project_manifest_v1(&legacy_path)?;
        let manifest_path = root.join(PROJECT_MANIFEST_FILE);
        let project = Self::from_parts(root, manifest_path.clone(), manifest)?;
        project.save_manifest()?;
        if let Err(error) = fs::remove_file(&legacy_path) {
            let cleanup = fs::remove_file(&manifest_path);
            return Err(match cleanup {
                Ok(()) => crate::tr!("project.legacy_convert_failed", error = error),
                Err(cleanup) => crate::tr!(
                    "project.legacy_convert_cleanup_failed",
                    error = error,
                    cleanup = cleanup
                ),
            });
        }
        Ok(project)
    }

    fn from_parts(
        root: PathBuf,
        manifest_path: PathBuf,
        manifest: ProjectManifest,
    ) -> Result<Self, String> {
        validate_manifest(&manifest)?;
        let project = Self {
            dat: NativeDatState {
                standard: read_json_or_default(&root.join(STANDARD_DAT_FILE))?,
                xdat: read_json_or_default(&root.join(XDAT_FILE))?,
                tbl: read_json_or_default(&root.join(TBL_FILE))?,
                requirements: read_json_or_default(&root.join(REQUIREMENTS_FILE))?,
                buttons: read_json_or_default(&root.join(BUTTONS_FILE))?,
            },
            root,
            manifest_path,
            manifest,
        };
        project.validate_project_state()?;
        Ok(project)
    }

    fn validate_project_state(&self) -> Result<(), String> {
        self.validate_dat_state()?;
        self.require_path(&self.manifest.source_map, true)?;
        self.require_path(&self.manifest.main_file, true)?;
        self.validate_resources()?;
        validate_manifest_source_paths(self)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest(&self) -> &ProjectManifest {
        &self.manifest
    }

    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    pub fn manifest_bytes(&self) -> Result<Vec<u8>, String> {
        fs::read(&self.manifest_path).map_err(stringify_io)
    }

    pub fn manifest_sha256(&self) -> Result<String, String> {
        self.manifest_bytes().map(|bytes| sha256_hex(&bytes))
    }

    pub fn has_direct_python(&self) -> Result<bool, String> {
        Ok(!self.manifest.python_entrypoints.is_empty()
            || !self.manifest.python_dependencies.is_empty()
            || self.manifest.python_lock.is_some()
            || self
                .list_source_files()?
                .iter()
                .any(|path| is_python_source_path(path)))
    }

    pub fn dat(&self) -> &NativeDatState {
        &self.dat
    }

    pub fn status(&self) -> Result<NativeProjectStatus, String> {
        Ok(NativeProjectStatus {
            name: self.manifest.name.clone(),
            root: self.root.to_string_lossy().into_owned(),
            source_map: self.manifest.source_map.clone(),
            output_map: self.manifest.output_map.clone(),
            main_file: self.manifest.main_file.clone(),
            revision: self.revision()?,
        })
    }

    pub fn source_map_path(&self) -> Result<PathBuf, String> {
        self.require_path(&self.manifest.source_map, true)
    }

    pub fn output_map_path(&self) -> Result<PathBuf, String> {
        let output = &self.manifest.output_map;
        if normalize_output_map_relative(output).is_err()
            && normalize_relative_with(output, true, false).is_ok()
        {
            return Err(crate::tr!(
                "project.output_map_unportable",
                output = output,
                suggested = portable_path(output)
            ));
        }
        self.require_path_with(output, false, true)
    }

    pub fn list_source_files(&self) -> Result<Vec<String>, String> {
        let mut files = Vec::new();
        collect_text_files(&self.root.join("src"), &self.root, &mut files)?;
        files.sort_by_key(|value| value.to_lowercase());
        Ok(files)
    }

    pub fn replace_dat_state(&mut self, state: NativeDatState) -> Result<(), String> {
        self.dat = state;
        self.validate_dat_state()?;
        self.save_dat_state()
    }

    pub fn source_snapshot(&self) -> Result<NativeSourceSnapshot, String> {
        let mut files = Vec::new();
        for path in self.list_source_files()? {
            if !is_editable_source_path(&path) {
                continue;
            }
            let absolute = self.require_path(&path, true)?;
            let content = read_bounded_text(&absolute)?;
            files.push(NativeSourceFile {
                path,
                sha256: sha256_hex(content.as_bytes()),
                content,
            });
        }
        Ok(NativeSourceSnapshot {
            project: self.manifest.name.clone(),
            identity: self.root.to_string_lossy().into_owned(),
            main_file: self.manifest.main_file.clone(),
            revision: self.revision()?,
            files,
        })
    }

    pub fn resource_snapshot(&self) -> Result<ProjectResourceSnapshot, String> {
        let mut resources = Vec::new();
        for resource in sorted_resources(self.manifest.e2_import.as_ref()) {
            let path = self.resource_path(resource)?;
            let metadata = fs::metadata(&path).map_err(stringify_io)?;
            resources.push(ProjectResourceSnapshotEntry {
                id: resource.id.clone(),
                path: resource.path.clone(),
                kind: resource.kind,
                size: metadata.len(),
                sha256: sha256_file(&path)?,
            });
        }
        Ok(ProjectResourceSnapshot { resources })
    }

    pub fn validate_resources(&self) -> Result<(), String> {
        for resource in sorted_resources(self.manifest.e2_import.as_ref()) {
            let path = self.resource_path(resource)?;
            let metadata = fs::metadata(&path).map_err(stringify_io)?;
            if metadata.len() != resource.size {
                return Err(format!(
                    "E2 resource size mismatch for '{}': expected {}, found {}",
                    resource.path,
                    resource.size,
                    metadata.len()
                ));
            }
            let actual = sha256_file(&path)?;
            if actual != resource.sha256 {
                return Err(format!(
                    "E2 resource sha256 mismatch for '{}': expected {}, found {actual}",
                    resource.path, resource.sha256
                ));
            }
        }
        Ok(())
    }

    fn resource_path(&self, resource: &ProjectResource) -> Result<PathBuf, String> {
        let relative = normalize_relative(&resource.path)?;
        let path = self
            .root
            .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("E2 resource does not exist '{}': {error}", resource.path))?;
        if crate::memory::is_untrusted_link(&metadata) {
            return Err(format!(
                "E2 resource must not be a symlink or reparse point: {}",
                resource.path
            ));
        }
        if !metadata.is_file() {
            return Err(format!(
                "E2 resource must be a regular file: {}",
                resource.path
            ));
        }
        ensure_no_symlink_components(&path).map_err(|error| {
            format!(
                "E2 resource path contains a symlink or reparse point '{}': {error}",
                resource.path
            )
        })?;
        let canonical = fs::canonicalize(&path).map_err(stringify_io)?;
        if !canonical.starts_with(&self.root) {
            return Err(format!(
                "E2 resource escapes the project root: {}",
                resource.path
            ));
        }
        Ok(canonical)
    }

    pub fn read_source(&self, path: &str) -> Result<String, String> {
        require_editable_source_path(path)?;
        read_bounded_text(&self.require_path(path, true)?)
    }

    pub fn write_source(&self, path: &str, content: &str) -> Result<(), String> {
        require_editable_source_path(path)?;
        if content.len() > MAX_TEXT_BYTES {
            return Err(format!("source content exceeds {MAX_TEXT_BYTES} bytes"));
        }
        let target = self.require_path(path, false)?;
        write_atomic_bytes(&target, content.as_bytes()).map_err(|error| error.to_string())
    }

    pub fn create_source(&self, path: &str, content: &str) -> Result<(), String> {
        require_editable_source_path(path)?;
        let normalized = normalize_relative(path)?;
        self.reject_source_case_collision(&normalized, None)?;
        let target = self.require_path(&normalized, false)?;
        if target.exists() {
            return Err(crate::tr!("project.source_exists", normalized = normalized));
        }
        self.write_source(&normalized, content)
    }

    pub fn create_source_dir(&self, path: &str) -> Result<(), String> {
        let normalized = normalize_relative(path)?;
        if normalized != "src" && !normalized.starts_with("src/") {
            return Err("source directory must stay under src/".to_string());
        }
        let target = self.require_path(&normalized, false)?;
        fs::create_dir_all(target).map_err(stringify_io)
    }

    pub fn move_source(&mut self, from: &str, to: &str) -> Result<(), String> {
        require_editable_source_path(from)?;
        require_editable_source_path(to)?;
        let from = normalize_relative(from)?;
        let to = normalize_relative(to)?;
        let moves_main = self.manifest.main_file.eq_ignore_ascii_case(&from);
        if moves_main {
            require_eps_source_path(&to)?;
        }
        let entrypoint_index = self
            .manifest
            .python_entrypoints
            .iter()
            .position(|path| path.eq_ignore_ascii_case(&from));
        if entrypoint_index.is_some() {
            require_python_source_path(&to)?;
        }
        self.reject_source_case_collision(&to, Some(&from))?;
        let source = self.require_path(&from, true)?;
        let target = self.require_path(&to, false)?;
        if target.exists() && !from.eq_ignore_ascii_case(&to) {
            return Err(crate::tr!("project.move_target_exists", to = to));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(stringify_io)?;
        }
        fs::rename(&source, &target).map_err(stringify_io)?;

        if !moves_main && entrypoint_index.is_none() {
            return Ok(());
        }
        let previous = self.manifest.clone();
        if moves_main {
            self.manifest.main_file = to.clone();
        }
        if let Some(index) = entrypoint_index {
            self.manifest.python_entrypoints[index] = to.clone();
        }
        if let Err(error) = validate_manifest(&self.manifest).and_then(|_| self.save_manifest()) {
            self.manifest = previous;
            return match fs::rename(&target, &source) {
                Ok(()) => Err(error),
                Err(rollback) => Err(crate::tr!(
                    "project.move_rollback_failed",
                    error = error,
                    rollback = rollback
                )),
            };
        }
        Ok(())
    }

    pub fn set_project_setting(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "OpenMapName" => self.manifest.source_map = normalize_relative(value)?,
            "SaveMapName" => self.manifest.output_map = normalize_output_map_relative(value)?,
            "UseCustomtbl" => {
                self.manifest.settings.use_custom_tbl = value
                    .parse::<bool>()
                    .map_err(|_| "UseCustomtbl must be true or false".to_string())?
            }
            "sectorSize" => {
                self.manifest.settings.sector_size = value
                    .parse::<u32>()
                    .map_err(|_| "sectorSize must be an integer".to_string())?
            }
            // An empty value clears the title.
            "OutputTitle" => {
                self.manifest.settings.output_title = (!value.is_empty()).then(|| value.into())
            }
            "ReleaseTitle" => {
                self.manifest.settings.release_title = (!value.is_empty()).then(|| value.into())
            }
            other => return Err(format!("unsupported native project setting: {other}")),
        }
        validate_manifest(&self.manifest)?;
        self.save_manifest()
    }

    /// Point the build at one release in a single validated manifest write:
    /// the output map, the in-game title, and (when the user named one) the
    /// release title later releases reuse.
    pub fn set_release_output(
        &mut self,
        output_map: &str,
        output_title: &str,
        release_title: Option<&str>,
    ) -> Result<(), String> {
        let previous = self.manifest.clone();
        self.manifest.output_map = normalize_output_map_relative(output_map)?;
        self.manifest.settings.output_title = Some(output_title.to_string());
        if let Some(title) = release_title {
            self.manifest.settings.release_title = Some(title.to_string());
        }
        if let Err(error) = validate_manifest(&self.manifest).and_then(|_| self.save_manifest()) {
            self.manifest = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn plugin_add(&mut self, index: i64, raw_text: &str) -> Result<usize, String> {
        let plugin = parse_raw_plugin(raw_text)?;
        let position = if index < 0 {
            self.manifest.plugins.len()
        } else {
            usize::try_from(index)
                .map_err(|_| "plugin index must be -1 or non-negative".to_string())?
        };
        if position > self.manifest.plugins.len() {
            return Err(format!("plugin index {position} is out of range"));
        }
        self.manifest.plugins.insert(position, plugin);
        validate_manifest(&self.manifest)?;
        self.save_manifest()?;
        Ok(position)
    }

    pub fn plugin_edit(&mut self, index: usize, raw_text: &str) -> Result<(), String> {
        let plugin = parse_raw_plugin(raw_text)?;
        let target = self
            .manifest
            .plugins
            .get_mut(index)
            .ok_or_else(|| format!("plugin index {index} is out of range"))?;
        *target = plugin;
        validate_manifest(&self.manifest)?;
        self.save_manifest()
    }

    pub fn plugin_remove(&mut self, index: usize) -> Result<EdsPlugin, String> {
        if index >= self.manifest.plugins.len() {
            return Err(format!("plugin index {index} is out of range"));
        }
        let removed = self.manifest.plugins.remove(index);
        self.save_manifest()?;
        Ok(removed)
    }

    pub fn plugin_move(&mut self, from: usize, to: usize) -> Result<(), String> {
        if from >= self.manifest.plugins.len() || to >= self.manifest.plugins.len() {
            return Err("plugin move index is out of range".to_string());
        }
        let plugin = self.manifest.plugins.remove(from);
        self.manifest.plugins.insert(to, plugin);
        self.save_manifest()
    }

    pub fn set_editor_compatibility(
        &mut self,
        compatibility: Option<EditorCompatibility>,
    ) -> Result<(), String> {
        self.manifest.editor_compatibility = compatibility;
        self.save_manifest()
    }
    pub fn delete_source(&mut self, path: &str) -> Result<(), String> {
        require_editable_source_path(path)?;
        if self.manifest.main_file.eq_ignore_ascii_case(path) {
            return Err(crate::tr!("project.main_file_delete"));
        }
        if self
            .manifest
            .python_entrypoints
            .iter()
            .any(|entrypoint| entrypoint.eq_ignore_ascii_case(path))
        {
            return Err(crate::tr!("project.entrypoint_delete"));
        }
        fs::remove_file(self.require_path(path, true)?).map_err(stringify_io)
    }

    pub fn set_main_file(&mut self, path: &str) -> Result<(), String> {
        require_eps_source_path(path)?;
        let normalized = normalize_relative(path)?;
        if !self
            .list_source_files()?
            .iter()
            .any(|existing| existing == &normalized)
        {
            return Err(crate::tr!("project.main_file_case"));
        }
        self.require_path(&normalized, true)?;
        let previous = self.manifest.main_file.clone();
        self.manifest.main_file = normalized;
        if let Err(error) = self.save_manifest() {
            self.manifest.main_file = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn replace_python_dependencies(
        &mut self,
        dependencies: Vec<String>,
        python_lock: Option<PythonLock>,
    ) -> Result<(String, Vec<u8>), String> {
        let dependencies = validate_python_dependencies(&dependencies)?;
        validate_python_lock(&dependencies, python_lock.as_ref())?;
        let before_bytes = fs::read(&self.manifest_path).map_err(stringify_io)?;
        let previous = self.manifest.clone();
        self.manifest.python_dependencies = dependencies;
        self.manifest.python_lock = python_lock;
        let after_bytes =
            serde_json::to_vec_pretty(&self.manifest).map_err(|error| error.to_string())?;
        if let Err(error) = validate_manifest(&self.manifest).and_then(|_| {
            write_atomic_bytes(&self.manifest_path, &after_bytes).map_err(|error| error.to_string())
        }) {
            self.manifest = previous;
            return Err(error);
        }
        match self.revision() {
            Ok(revision) => Ok((revision, after_bytes)),
            Err(error) => {
                self.manifest = previous;
                write_atomic_bytes(&self.manifest_path, &before_bytes).map_err(
                    |restore_error| {
                        crate::tr!(
                            "project.python_revision_restore_failed",
                            error = error,
                            restore_error = restore_error
                        )
                    },
                )?;
                Err(crate::tr!(
                    "project.python_revision_restored",
                    error = error
                ))
            }
        }
    }

    pub fn restore_manifest_bytes(
        &mut self,
        expected_manifest_sha256: &str,
        bytes: &[u8],
    ) -> Result<String, String> {
        let current_manifest = fs::read(&self.manifest_path).map_err(stringify_io)?;
        if sha256_hex(&current_manifest) != expected_manifest_sha256 {
            return Err(crate::tr!("project.manifest_changed_restore"));
        }
        let manifest: ProjectManifest = serde_json::from_slice(bytes)
            .map_err(|error| crate::tr!("project.restore_json_invalid", error = error))?;
        validate_manifest(&manifest)?;
        let previous = self.manifest.clone();
        self.manifest = manifest;
        if let Err(error) = validate_manifest_source_paths(self).and_then(|_| {
            write_atomic_bytes(&self.manifest_path, bytes).map_err(|error| error.to_string())
        }) {
            self.manifest = previous;
            return Err(error);
        }
        Ok(sha256_hex(bytes))
    }

    fn reject_source_case_collision(
        &self,
        candidate: &str,
        ignored: Option<&str>,
    ) -> Result<(), String> {
        let folded = windows_case_fold(candidate);
        if self.list_source_files()?.into_iter().any(|path| {
            ignored.map_or(true, |ignored| !path.eq_ignore_ascii_case(ignored))
                && windows_case_fold(&path) == folded
        }) {
            return Err(crate::tr!(
                "project.source_case_exists",
                candidate = candidate
            ));
        }
        Ok(())
    }

    pub fn original_dat_value(&self, target: &DatTarget) -> Option<DatScalar> {
        match target {
            DatTarget::Dat {
                dat,
                object_id,
                field,
            } => self
                .dat
                .standard
                .tables
                .get(dat)?
                .get(object_id)?
                .get(field)
                .map(|value| DatScalar::Number(value.before)),
            DatTarget::Xdat {
                dat,
                object_id,
                field,
            } => self
                .dat
                .xdat
                .tables
                .get(dat)?
                .get(object_id)?
                .get(field)
                .map(|value| DatScalar::Number(value.before)),
            DatTarget::Tbl(index) => self
                .dat
                .tbl
                .values
                .get(index)
                .map(|value| DatScalar::Text(value.before.clone())),
            DatTarget::Requirement { dat, object_id } => self
                .dat
                .requirements
                .tables
                .get(dat)?
                .get(object_id)
                .map(|value| DatScalar::Text(value.before.clone())),
            DatTarget::Button(set_id) => self
                .dat
                .buttons
                .values
                .get(set_id)
                .map(|value| DatScalar::Text(value.before.clone())),
        }
    }

    /// Every sparse override this project stores, with the `before` value it
    /// claims is the stock catalog value.
    ///
    /// `dat_patch` checks that claim when it writes. An edit made straight to
    /// `dat/*.json` does not pass through the patch, and a wrong `before` is
    /// not a cosmetic error: the generator emits `SetMemory(offset, Add,
    /// after - before)`, so the map silently runs on the wrong numbers. The
    /// build checks the same rule again against this list.
    pub fn dat_overrides(&self) -> Vec<DatOverride> {
        let mut overrides = Vec::new();
        for (file, document, numeric) in [
            (STANDARD_DAT_FILE, &self.dat.standard, true),
            (XDAT_FILE, &self.dat.xdat, false),
        ] {
            for (dat, objects) in &document.tables {
                for (object_id, fields) in objects {
                    for (field, change) in fields {
                        let target = if numeric {
                            DatTarget::Dat {
                                dat: dat.clone(),
                                object_id: *object_id,
                                field: field.clone(),
                            }
                        } else {
                            DatTarget::Xdat {
                                dat: dat.clone(),
                                object_id: *object_id,
                                field: field.clone(),
                            }
                        };
                        overrides.push(DatOverride {
                            file,
                            label: format!("{dat}[{object_id}].{field}"),
                            target,
                            before: DatScalar::Number(change.before),
                        });
                    }
                }
            }
        }
        for (index, change) in &self.dat.tbl.values {
            overrides.push(DatOverride {
                file: TBL_FILE,
                label: format!("tbl[{index}]"),
                target: DatTarget::Tbl(*index),
                before: DatScalar::Text(change.before.clone()),
            });
        }
        for (dat, objects) in &self.dat.requirements.tables {
            for (object_id, change) in objects {
                overrides.push(DatOverride {
                    file: REQUIREMENTS_FILE,
                    label: format!("{dat}[{object_id}]"),
                    target: DatTarget::Requirement {
                        dat: dat.clone(),
                        object_id: *object_id,
                    },
                    before: DatScalar::Text(change.before.clone()),
                });
            }
        }
        for (set_id, change) in &self.dat.buttons.values {
            overrides.push(DatOverride {
                file: BUTTONS_FILE,
                label: format!("buttons[{set_id}]"),
                target: DatTarget::Button(*set_id),
                before: DatScalar::Text(change.before.clone()),
            });
        }
        overrides
    }

    pub fn current_dat_value(&self, target: &DatTarget) -> Option<DatScalar> {
        match target {
            DatTarget::Dat {
                dat,
                object_id,
                field,
            } => self
                .dat
                .standard
                .tables
                .get(dat)?
                .get(object_id)?
                .get(field)
                .map(|value| DatScalar::Number(value.after)),
            DatTarget::Xdat {
                dat,
                object_id,
                field,
            } => self
                .dat
                .xdat
                .tables
                .get(dat)?
                .get(object_id)?
                .get(field)
                .map(|value| DatScalar::Number(value.after)),
            DatTarget::Tbl(index) => self
                .dat
                .tbl
                .values
                .get(index)
                .map(|value| DatScalar::Text(value.after.clone())),
            DatTarget::Requirement { dat, object_id } => self
                .dat
                .requirements
                .tables
                .get(dat)?
                .get(object_id)
                .map(|value| DatScalar::Text(value.after.clone())),
            DatTarget::Button(set_id) => self
                .dat
                .buttons
                .values
                .get(set_id)
                .map(|value| DatScalar::Text(value.after.clone())),
        }
    }

    /// Apply one complete, pre-read patch. `baseline` contains the authoritative effective value
    /// for targets that do not yet have a sparse override. No file is written until every target,
    /// duplicate, no-op, and stale-before check succeeds.
    pub fn apply_dat_patch(
        &mut self,
        patch: &NativeDatPatch,
        baseline: &BTreeMap<DatTarget, DatScalar>,
    ) -> Result<AppliedDatPatch, String> {
        if patch.changes.is_empty() {
            return Err("dat_patch changes must not be empty".to_string());
        }
        if patch.changes.len() > MAX_DAT_PATCH_CHANGES {
            return Err(format!(
                "dat_patch exceeds the {MAX_DAT_PATCH_CHANGES}-change limit"
            ));
        }

        let mut next = self.dat.clone();
        let mut seen = BTreeSet::new();
        for (index, change) in patch.changes.iter().enumerate() {
            validate_change(change).map_err(|error| format!("changes[{index}]: {error}"))?;
            let target = change.target();
            if !seen.insert(target.clone()) {
                return Err(format!("changes[{index}] duplicates target {target:?}"));
            }
            let current = self
                .current_dat_value(&target)
                .or_else(|| baseline.get(&target).cloned())
                .ok_or_else(|| format!("changes[{index}] has no authoritative baseline"))?;
            if current != change.before() {
                return Err(format!(
                    "changes[{index}] stale before value for {target:?}"
                ));
            }
            apply_change(&mut next, change);
        }

        compact_defaults(&mut next);
        let previous = std::mem::replace(&mut self.dat, next);
        if let Err(error) = self.save_dat_state() {
            self.dat = previous;
            return Err(error);
        }
        Ok(AppliedDatPatch {
            change_count: patch.changes.len(),
            revision: self.revision()?,
        })
    }

    pub fn revision(&self) -> Result<String, String> {
        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_vec(&self.manifest).map_err(|error| error.to_string())?);
        hasher.update(sha256_file(&self.source_map_path()?)?.as_bytes());
        hasher.update(serde_json::to_vec(&self.dat.standard).map_err(|error| error.to_string())?);
        hasher.update(serde_json::to_vec(&self.dat.xdat).map_err(|error| error.to_string())?);
        hasher.update(serde_json::to_vec(&self.dat.tbl).map_err(|error| error.to_string())?);
        hasher
            .update(serde_json::to_vec(&self.dat.requirements).map_err(|error| error.to_string())?);
        hasher.update(serde_json::to_vec(&self.dat.buttons).map_err(|error| error.to_string())?);
        for file in self.source_snapshot_without_revision()? {
            hasher.update(file.path.as_bytes());
            hasher.update(file.sha256.as_bytes());
        }
        for resource in sorted_resources(self.manifest.e2_import.as_ref()) {
            hasher.update(serde_json::to_vec(resource).map_err(|error| error.to_string())?);
            let path = self.resource_path(resource)?;
            hash_file_into(&path, &mut hasher)?;
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    fn source_snapshot_without_revision(&self) -> Result<Vec<NativeSourceFile>, String> {
        let mut files = Vec::new();
        for path in self.list_source_files()? {
            if is_editable_source_path(&path) {
                let content = read_bounded_text(&self.require_path(&path, true)?)?;
                files.push(NativeSourceFile {
                    path,
                    sha256: sha256_hex(content.as_bytes()),
                    content,
                });
            }
        }
        Ok(files)
    }

    fn save_manifest(&self) -> Result<(), String> {
        write_json(&self.manifest_path, &self.manifest)
    }

    fn save_dat_state(&self) -> Result<(), String> {
        let documents = [
            (
                self.root.join(STANDARD_DAT_FILE),
                serde_json::to_vec_pretty(&self.dat.standard).map_err(|error| error.to_string())?,
            ),
            (
                self.root.join(XDAT_FILE),
                serde_json::to_vec_pretty(&self.dat.xdat).map_err(|error| error.to_string())?,
            ),
            (
                self.root.join(TBL_FILE),
                serde_json::to_vec_pretty(&self.dat.tbl).map_err(|error| error.to_string())?,
            ),
            (
                self.root.join(REQUIREMENTS_FILE),
                serde_json::to_vec_pretty(&self.dat.requirements)
                    .map_err(|error| error.to_string())?,
            ),
            (
                self.root.join(BUTTONS_FILE),
                serde_json::to_vec_pretty(&self.dat.buttons).map_err(|error| error.to_string())?,
            ),
        ];

        let originals: Vec<_> = documents
            .iter()
            .map(|(path, _)| fs::read(path).ok())
            .collect();
        for (index, (path, bytes)) in documents.iter().enumerate() {
            if let Err(error) = write_atomic_bytes(path, bytes) {
                for restore_index in 0..index {
                    let restore_path = &documents[restore_index].0;
                    match &originals[restore_index] {
                        Some(original) => {
                            let _ = write_atomic_bytes(restore_path, original);
                        }
                        None => {
                            let _ = fs::remove_file(restore_path);
                        }
                    }
                }
                return Err(format!("failed to commit native DAT state: {error}"));
            }
        }
        Ok(())
    }

    fn validate_dat_state(&self) -> Result<(), String> {
        for (name, version) in [
            (STANDARD_DAT_FILE, self.dat.standard.schema_version),
            (XDAT_FILE, self.dat.xdat.schema_version),
            (TBL_FILE, self.dat.tbl.schema_version),
            (REQUIREMENTS_FILE, self.dat.requirements.schema_version),
            (BUTTONS_FILE, self.dat.buttons.schema_version),
        ] {
            if version != DAT_SCHEMA_VERSION {
                return Err(format!(
                    "{name} schemaVersion {version} is unsupported (expected {DAT_SCHEMA_VERSION})"
                ));
            }
        }
        Ok(())
    }

    fn require_path(&self, relative: &str, must_exist: bool) -> Result<PathBuf, String> {
        self.require_path_with(relative, must_exist, false)
    }

    fn require_path_with(
        &self,
        relative: &str,
        must_exist: bool,
        allow_brackets: bool,
    ) -> Result<PathBuf, String> {
        let relative = normalize_relative_with(relative, allow_brackets, true)?;
        let path = self
            .root
            .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
        if must_exist && !path.exists() {
            return Err(format!("native project path does not exist: {relative}"));
        }
        if path.exists() {
            let canonical = fs::canonicalize(&path).map_err(stringify_io)?;
            if !canonical.starts_with(&self.root) {
                return Err(format!("native project path escapes root: {relative}"));
            }
            return Ok(canonical);
        }
        let parent = path
            .parent()
            .ok_or_else(|| format!("native project path has no parent: {relative}"))?;
        let existing_parent = nearest_existing_parent(parent)?;
        let canonical_parent = fs::canonicalize(existing_parent).map_err(stringify_io)?;
        if !canonical_parent.starts_with(&self.root) {
            return Err(format!(
                "native project path parent escapes root: {relative}"
            ));
        }
        Ok(path)
    }
}

fn parse_raw_plugin(raw_text: &str) -> Result<EdsPlugin, String> {
    if raw_text.len() > MAX_TEXT_BYTES {
        return Err(format!("plugin text exceeds {MAX_TEXT_BYTES} bytes"));
    }
    if raw_text.contains('\0') {
        return Err("plugin text contains NUL".to_string());
    }
    let normalized = raw_text.replace("\r\n", "\n");
    let header = normalized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| "plugin text is empty".to_string())?;
    let section = header
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .ok_or_else(|| "plugin text must begin with [section]".to_string())?
        .trim()
        .to_string();
    validate_component(&section, "plugin section")?;
    if section.eq_ignore_ascii_case("main") {
        return Err("plugins must not define the reserved [main] section".to_string());
    }
    Ok(EdsPlugin {
        section,
        entries: Vec::new(),
        raw_text: Some(normalized),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectSchemaEnvelope {
    schema_version: u32,
}

fn ensure_regular_manifest_file(path: &Path, extension: &str) -> Result<(), String> {
    ensure_no_symlink_components(path)?;
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        crate::tr!(
            "project.manifest_unreadable",
            path = path.display(),
            error = error
        )
    })?;
    if metadata.file_type().is_symlink()
        || crate::memory::is_reparse_point(&metadata)
        || !metadata.file_type().is_file()
    {
        return Err(crate::tr!("project.manifest_not_file"));
    }
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
    {
        return Err(crate::tr!(
            "project.manifest_extension",
            extension = extension
        ));
    }
    Ok(())
}

pub(crate) fn project_manifest_schema_version(path: &Path) -> Result<u32, String> {
    let text = read_bounded_text(path)?;
    serde_json::from_str::<ProjectSchemaEnvelope>(&text)
        .map(|envelope| envelope.schema_version)
        .map_err(|error| crate::tr!("project.manifest_json_invalid", error = error))
}

fn read_project_manifest_v2(path: &Path) -> Result<ProjectManifest, String> {
    let text = read_bounded_text(path)?;
    let envelope: ProjectSchemaEnvelope = serde_json::from_str(&text)
        .map_err(|error| crate::tr!("project.eap_json_invalid", error = error))?;
    match envelope.schema_version {
        PROJECT_SCHEMA_VERSION => serde_json::from_str(&text)
            .map_err(|error| crate::tr!("project.eap_schema_invalid", error = error)),
        LEGACY_PROJECT_SCHEMA_VERSION => Err(crate::tr!("project.eap_schema_v1")),
        version => Err(crate::tr!(
            "project.eap_schema_unsupported",
            version = version,
            PROJECT_SCHEMA_VERSION = PROJECT_SCHEMA_VERSION
        )),
    }
}

fn read_project_manifest_v1(path: &Path) -> Result<ProjectManifest, String> {
    let text = read_bounded_text(path)?;
    let envelope: ProjectSchemaEnvelope = serde_json::from_str(&text)
        .map_err(|error| crate::tr!("project.legacy_json_invalid", error = error))?;
    if envelope.schema_version != LEGACY_PROJECT_SCHEMA_VERSION {
        return Err(crate::tr!(
            "project.legacy_schema_unconvertible",
            version = envelope.schema_version
        ));
    }
    let legacy: ProjectManifestV1 = serde_json::from_str(&text)
        .map_err(|error| crate::tr!("project.legacy_schema_invalid", error = error))?;
    Ok(legacy.into())
}

pub fn validate_python_dependencies(dependencies: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = Vec::with_capacity(dependencies.len());
    let mut names = BTreeSet::new();
    for (index, dependency) in dependencies.iter().enumerate() {
        let (name, version) = normalize_exact_python_dependency(dependency)
            .map_err(|error| format!("pythonDependencies[{index}]: {error}"))?;
        if !names.insert(name.clone()) {
            return Err(crate::tr!("project.python_dep_duplicate", name = name));
        }
        normalized.push(format!("{name}=={version}"));
    }
    normalized.sort_by(|left, right| {
        let left_name = left.split_once("==").map_or(left.as_str(), |value| value.0);
        let right_name = right
            .split_once("==")
            .map_or(right.as_str(), |value| value.0);
        left_name.cmp(right_name)
    });
    Ok(normalized)
}

pub fn normalize_exact_python_dependency(value: &str) -> Result<(String, String), String> {
    if value.trim() != value || value.matches("==").count() != 1 {
        return Err(crate::tr!("project.python_dep_whitespace"));
    }
    let (name, version) = value
        .split_once("==")
        .ok_or_else(|| crate::tr!("project.python_dep_format"))?;
    Ok((
        normalize_python_name(name)?,
        normalize_python_version(version)?,
    ))
}

fn normalize_python_name(value: &str) -> Result<String, String> {
    if value.is_empty()
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
    {
        return Err(crate::tr!("project.python_name_pep503"));
    }
    let mut normalized = String::with_capacity(value.len());
    let mut separator = false;
    for byte in value.bytes() {
        if matches!(byte, b'-' | b'_' | b'.') {
            separator = true;
        } else {
            if separator && !normalized.is_empty() {
                normalized.push('-');
            }
            separator = false;
            normalized.push(char::from(byte.to_ascii_lowercase()));
        }
    }
    Ok(normalized)
}

fn normalize_python_version(value: &str) -> Result<String, String> {
    if value.is_empty() || !value.is_ascii() || value.trim() != value {
        return Err(crate::tr!("project.python_version_empty"));
    }
    let lower = value.to_ascii_lowercase();
    let mut public_and_local = lower.split('+');
    let public = public_and_local.next().unwrap_or_default();
    let local = public_and_local.next();
    if public_and_local.next().is_some() {
        return Err(crate::tr!("project.python_version_plus"));
    }
    let (epoch, public) = match public.split_once('!') {
        Some((epoch, rest))
            if !epoch.is_empty() && epoch.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (Some(normalize_decimal(epoch)?), rest)
        }
        Some(_) => return Err(crate::tr!("project.python_version_epoch")),
        None => (None, public),
    };
    let release_end = public
        .bytes()
        .position(|byte| !byte.is_ascii_digit() && byte != b'.')
        .unwrap_or(public.len());
    let release = &public[..release_end];
    if release.is_empty() || release.split('.').any(|part| part.is_empty()) {
        return Err(crate::tr!("project.python_version_release"));
    }
    let release = release
        .split('.')
        .map(normalize_decimal)
        .collect::<Result<Vec<_>, _>>()?
        .join(".");
    let mut rest = &public[release_end..];
    let mut suffix = String::new();
    for label in ["rc", "a", "b"] {
        if let Some(after) = rest.strip_prefix(label) {
            let (number, remaining) = take_decimal(after)?;
            suffix.push_str(label);
            suffix.push_str(&normalize_decimal(number)?);
            rest = remaining;
            break;
        }
    }
    if let Some(after) = rest.strip_prefix(".post") {
        let (number, remaining) = take_decimal(after)?;
        suffix.push_str(".post");
        suffix.push_str(&normalize_decimal(number)?);
        rest = remaining;
    }
    if let Some(after) = rest.strip_prefix(".dev") {
        let (number, remaining) = take_decimal(after)?;
        suffix.push_str(".dev");
        suffix.push_str(&normalize_decimal(number)?);
        rest = remaining;
    }
    if !rest.is_empty() {
        return Err(crate::tr!("project.python_version_pep440"));
    }
    let mut normalized = String::new();
    if let Some(epoch) = epoch {
        normalized.push_str(&epoch);
        normalized.push('!');
    }
    normalized.push_str(&release);
    normalized.push_str(&suffix);
    if let Some(local) = local {
        let mut local_parts = Vec::new();
        for part in local.split(['-', '_', '.']) {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                return Err(crate::tr!("project.python_version_local"));
            }
            local_parts.push(if part.bytes().all(|byte| byte.is_ascii_digit()) {
                normalize_decimal(part)?
            } else {
                part.to_string()
            });
        }
        normalized.push('+');
        normalized.push_str(&local_parts.join("."));
    }
    Ok(normalized)
}

fn take_decimal(value: &str) -> Result<(&str, &str), String> {
    let length = value
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if length == 0 {
        return Err(crate::tr!("project.python_version_suffix"));
    }
    Ok(value.split_at(length))
}

fn normalize_decimal(value: &str) -> Result<String, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(crate::tr!("project.python_version_number"));
    }
    Ok(value
        .trim_start_matches('0')
        .to_string()
        .chars()
        .next()
        .map_or_else(
            || "0".to_string(),
            |_| value.trim_start_matches('0').to_string(),
        ))
}

pub fn validate_python_lock(
    dependencies: &[String],
    python_lock: Option<&PythonLock>,
) -> Result<(), String> {
    let normalized_dependencies = validate_python_dependencies(dependencies)?;
    if normalized_dependencies != dependencies {
        return Err(crate::tr!("project.python_deps_order"));
    }
    let Some(python_lock) = python_lock else {
        return if dependencies.is_empty() {
            Ok(())
        } else {
            Err(crate::tr!("project.python_lock_required"))
        };
    };
    if dependencies.is_empty() {
        return Err(crate::tr!("project.python_lock_null"));
    }
    validate_lock_target(&python_lock.target)?;
    if python_lock.packages.is_empty() {
        return Err(crate::tr!("project.python_lock_empty"));
    }
    let mut previous: Option<(&str, &str, &str)> = None;
    let mut package_versions = BTreeMap::new();
    for (index, package) in python_lock.packages.iter().enumerate() {
        let canonical_name = normalize_python_name(&package.name)?;
        let canonical_version = normalize_python_version(&package.version)?;
        if canonical_name != package.name || canonical_version != package.version {
            return Err(crate::tr!(
                "project.python_lock_package_form",
                index = index
            ));
        }
        let key = (
            package.name.as_str(),
            package.version.as_str(),
            package.wheel_filename.as_str(),
        );
        if previous.is_some_and(|previous| previous >= key) {
            return Err(crate::tr!("project.python_lock_order"));
        }
        previous = Some(key);
        if package_versions
            .insert(package.name.clone(), package.version.clone())
            .is_some()
        {
            return Err(crate::tr!(
                "project.python_lock_duplicate",
                name = package.name
            ));
        }
        validate_locked_wheel(package)
            .map_err(|error| format!("pythonLock.packages[{index}]: {error}"))?;
    }
    for dependency in dependencies {
        let (name, version) = dependency.split_once("==").expect("validated dependency");
        if package_versions.get(name).map(String::as_str) != Some(version) {
            return Err(crate::tr!(
                "project.python_lock_missing_wheel",
                dependency = dependency
            ));
        }
    }
    let expected =
        compute_python_lock_digest(dependencies, &python_lock.target, &python_lock.packages)?;
    if python_lock.digest != expected {
        return Err(crate::tr!("project.python_lock_digest"));
    }
    Ok(())
}

fn validate_lock_target(target: &PythonLockTarget) -> Result<(), String> {
    if target.os != PYTHON_LOCK_OS
        || target.arch != PYTHON_LOCK_ARCH
        || target.uv_version != MANAGED_UV_VERSION
    {
        return Err(crate::tr!(
            "project.python_lock_target",
            PYTHON_LOCK_OS = PYTHON_LOCK_OS,
            PYTHON_LOCK_ARCH = PYTHON_LOCK_ARCH,
            MANAGED_UV_VERSION = MANAGED_UV_VERSION
        ));
    }
    if !target.python_abi.starts_with("cp")
        || !(4..=6).contains(&target.python_abi.len())
        || !target.python_abi[2..]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        return Err(crate::tr!("project.python_lock_abi"));
    }
    validate_lower_sha256(&target.euddraft_fingerprint, "euddraftFingerprint")
}

fn validate_locked_wheel(package: &PythonLockedPackage) -> Result<(), String> {
    validate_lower_sha256(&package.sha256, "sha256")?;
    if package.wheel_filename.contains(['/', '\\']) || !package.wheel_filename.ends_with(".whl") {
        return Err(crate::tr!("project.wheel_filename"));
    }
    let stem = package.wheel_filename.trim_end_matches(".whl");
    let parts: Vec<_> = stem.split('-').collect();
    if parts.len() < 5
        || normalize_python_name(parts[0]).as_deref() != Ok(package.name.as_str())
        || normalize_python_version(parts[1]).as_deref() != Ok(package.version.as_str())
    {
        return Err(crate::tr!("project.wheel_filename_mismatch"));
    }
    let python_tags = parts[parts.len() - 3].split('.').collect::<Vec<_>>();
    let abi_tags = parts[parts.len() - 2].split('.').collect::<Vec<_>>();
    let platform_tags = parts[parts.len() - 1].split('.').collect::<Vec<_>>();
    if python_tags
        .iter()
        .chain(&abi_tags)
        .chain(&platform_tags)
        .any(|tag| {
            tag.is_empty()
                || !tag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return Err(crate::tr!("project.wheel_tags_malformed"));
    }
    let mut parsed_tags = Vec::new();
    for python in python_tags {
        for abi in &abi_tags {
            for platform in &platform_tags {
                parsed_tags.push(format!("{python}-{abi}-{platform}"));
            }
        }
    }
    parsed_tags.sort();
    parsed_tags.dedup();
    if parsed_tags != package.wheel_tags {
        return Err(crate::tr!("project.wheel_tags_mismatch"));
    }
    let Some(path) = package
        .artifact_url
        .strip_prefix("https://files.pythonhosted.org/packages/")
    else {
        return Err(crate::tr!("project.artifact_url_host"));
    };
    if path.is_empty()
        || path.contains(['?', '#', '\\'])
        || !path.ends_with(&format!("/{}", package.wheel_filename))
    {
        return Err(crate::tr!("project.artifact_url_file"));
    }
    Ok(())
}

fn validate_lower_sha256(value: &str, label: &str) -> Result<(), String> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(crate::tr!("project.lower_sha256", label = label));
    }
    Ok(())
}

pub fn compute_python_lock_digest(
    dependencies: &[String],
    target: &PythonLockTarget,
    packages: &[PythonLockedPackage],
) -> Result<String, String> {
    let mut declarations = BTreeMap::new();
    declarations.insert(
        "pythonDependencies",
        serde_json::to_value(dependencies).map_err(|error| error.to_string())?,
    );
    let mut target_value = BTreeMap::new();
    target_value.insert("arch", serde_json::Value::String(target.arch.clone()));
    target_value.insert(
        "euddraftFingerprint",
        serde_json::Value::String(target.euddraft_fingerprint.clone()),
    );
    target_value.insert("os", serde_json::Value::String(target.os.clone()));
    target_value.insert(
        "pythonAbi",
        serde_json::Value::String(target.python_abi.clone()),
    );
    target_value.insert(
        "uvVersion",
        serde_json::Value::String(target.uv_version.clone()),
    );
    let package_values = packages
        .iter()
        .map(|package| {
            let mut value = BTreeMap::new();
            value.insert(
                "artifactUrl",
                serde_json::Value::String(package.artifact_url.clone()),
            );
            value.insert("name", serde_json::Value::String(package.name.clone()));
            value.insert("sha256", serde_json::Value::String(package.sha256.clone()));
            value.insert(
                "version",
                serde_json::Value::String(package.version.clone()),
            );
            value.insert(
                "wheelFilename",
                serde_json::Value::String(package.wheel_filename.clone()),
            );
            value.insert(
                "wheelTags",
                serde_json::to_value(&package.wheel_tags).map_err(|error| error.to_string())?,
            );
            Ok(value)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut value = BTreeMap::new();
    value.insert(
        "declarations",
        serde_json::to_value(declarations).map_err(|error| error.to_string())?,
    );
    value.insert(
        "packages",
        serde_json::to_value(package_values).map_err(|error| error.to_string())?,
    );
    value.insert(
        "target",
        serde_json::to_value(target_value).map_err(|error| error.to_string())?,
    );
    let canonical = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(PYTHON_LOCK_DOMAIN);
    hasher.update(canonical);
    Ok(format!("{:x}", hasher.finalize()))
}

fn validate_manifest_source_paths(project: &NativeProject) -> Result<(), String> {
    let files = project.list_source_files()?;
    let mut exact = BTreeSet::new();
    let mut folded = BTreeSet::new();
    for path in files.iter().filter(|path| is_editable_source_path(path)) {
        if !folded.insert(windows_case_fold(path)) {
            return Err(crate::tr!("project.source_case_duplicate", path = path));
        }
        exact.insert(path.as_str());
        project.require_path(path, true)?;
    }
    if !exact.contains(project.manifest.main_file.as_str()) {
        return Err(crate::tr!(
            "project.main_file_missing",
            path = project.manifest.main_file
        ));
    }
    for entrypoint in &project.manifest.python_entrypoints {
        if !exact.contains(entrypoint.as_str()) {
            return Err(crate::tr!(
                "project.entrypoint_missing",
                entrypoint = entrypoint
            ));
        }
    }
    Ok(())
}

/// Canonical build output name for a project: `build/[EUD]<name>.<ext>`.
/// `[`/`]` are safe here because the output map only ever appears as the
/// `[main]` `output:` value in the generated EDS, never as a section header.
///
/// The name is a project title as the user typed it ("Zerg: Rush"), so it
/// is kept the way [`crate::release::file_title`] keeps a title in a file
/// name: characters Windows does not keep in a file name are dropped.
pub fn default_output_map(name: &str, extension: &str) -> String {
    let title = crate::release::file_title(name);
    format!("build/[EUD]{title}.{extension}")
}

pub fn validate_manifest(manifest: &ProjectManifest) -> Result<(), String> {
    if manifest.schema_version != PROJECT_SCHEMA_VERSION {
        return Err(format!(
            "project schemaVersion {} is unsupported (expected {PROJECT_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if manifest.name.trim().is_empty() || manifest.name.len() > 128 {
        return Err("project name must contain 1..128 characters".to_string());
    }
    let source = normalize_relative(&manifest.source_map)?;
    // A stored output map is accepted as long as it stays inside the root:
    // one written before the portability rules (an E2 title "Zerg: Rush")
    // must not make the project unopenable. The build refuses it with the
    // rename to make ([`NativeProject::output_map_path`]).
    let output = normalize_relative_with(&manifest.output_map, true, false)?;
    let main = normalize_relative(&manifest.main_file)?;
    if !matches_extension(&source, &["scx", "scm"]) {
        return Err("sourceMap must end in .scx or .scm".to_string());
    }
    if !matches_extension(&output, &["scx", "scm"]) {
        return Err("outputMap must end in .scx or .scm".to_string());
    }
    if source.eq_ignore_ascii_case(&output) {
        return Err("sourceMap and outputMap must differ".to_string());
    }
    require_eps_source_path(&main)?;
    let mut entrypoints = BTreeSet::new();
    for entrypoint in &manifest.python_entrypoints {
        require_python_source_path(entrypoint)?;
        if normalize_relative(entrypoint)? != *entrypoint {
            return Err(crate::tr!(
                "project.entrypoint_not_normal",
                entrypoint = entrypoint
            ));
        }
        if !entrypoints.insert(windows_case_fold(entrypoint)) {
            return Err(crate::tr!(
                "project.entrypoint_duplicate",
                entrypoint = entrypoint
            ));
        }
    }
    validate_python_lock(&manifest.python_dependencies, manifest.python_lock.as_ref())?;
    if let Some(value) = manifest.settings.decode_unit_name.as_deref() {
        if value.is_empty()
            || value.len() > 128
            || value
                .chars()
                .any(|character| matches!(character, '\r' | '\n' | '\0'))
        {
            return Err(crate::tr!("project.decode_unit_name"));
        }
    }
    for (key, title) in [
        ("outputTitle", &manifest.settings.output_title),
        ("releaseTitle", &manifest.settings.release_title),
    ] {
        if let Some(title) = title.as_deref() {
            if title.trim().is_empty()
                || title.len() > MAX_SCENARIO_TITLE_BYTES
                || title
                    .chars()
                    .any(|character| matches!(character, '\r' | '\n' | '\0'))
            {
                return Err(crate::tr!(
                    "project.setting_title_length",
                    key = key,
                    MAX_SCENARIO_TITLE_BYTES = MAX_SCENARIO_TITLE_BYTES
                ));
            }
        }
    }
    if manifest.settings.sector_size == 0 || manifest.settings.sector_size > 255 {
        return Err("settings.sectorSize must be in 1..255".to_string());
    }
    validate_e2_import_manifest(manifest.e2_import.as_ref())?;
    let mut sections = BTreeSet::new();
    for plugin in &manifest.plugins {
        validate_component(&plugin.section, "plugin section")?;
        if plugin.section.eq_ignore_ascii_case("main") {
            return Err("plugins must not define the reserved [main] section".to_string());
        }
        if !sections.insert(plugin.section.to_lowercase()) {
            return Err(format!("duplicate plugin section: {}", plugin.section));
        }
        if let Some(raw_text) = &plugin.raw_text {
            if !plugin.entries.is_empty() {
                return Err(format!(
                    "plugin [{}] cannot contain both rawText and entries",
                    plugin.section
                ));
            }
            let parsed = parse_raw_plugin(raw_text)?;
            if !parsed.section.eq_ignore_ascii_case(&plugin.section) {
                return Err(format!(
                    "plugin [{}] rawText begins with [{}]",
                    plugin.section, parsed.section
                ));
            }
        }
        let mut keys = BTreeSet::new();
        for entry in &plugin.entries {
            validate_component(&entry.key, "plugin key")?;
            if !keys.insert(entry.key.to_lowercase()) {
                return Err(format!(
                    "duplicate key '{}' in plugin [{}]",
                    entry.key, plugin.section
                ));
            }
            if entry
                .value
                .as_ref()
                .is_some_and(|value| value.contains(['\r', '\n']))
            {
                return Err(format!(
                    "plugin value '{}' in [{}] contains a newline",
                    entry.key, plugin.section
                ));
            }
        }
    }
    Ok(())
}

fn validate_change(change: &NativeDatChange) -> Result<(), String> {
    if change.before() == change.after() {
        return Err("change is a no-op".to_string());
    }
    match change {
        NativeDatChange::Dat { dat, field, .. } | NativeDatChange::Xdat { dat, field, .. } => {
            validate_component(dat, "dat")?;
            validate_component(field, "field")?;
        }
        NativeDatChange::Requirement { dat, after, .. } => {
            validate_component(dat, "requirements dat")?;
            validate_requirement_payload(after)?;
        }
        NativeDatChange::Button { after, .. } => validate_button_csv(after)?,
        NativeDatChange::Tbl { .. } => {}
    }
    Ok(())
}

fn apply_change(state: &mut NativeDatState, change: &NativeDatChange) {
    match change {
        NativeDatChange::Dat {
            dat,
            object_id,
            field,
            before,
            after,
        } => {
            state
                .standard
                .tables
                .entry(dat.clone())
                .or_default()
                .entry(*object_id)
                .or_default()
                .insert(
                    field.clone(),
                    NumericOverride {
                        before: *before,
                        after: *after,
                    },
                );
        }
        NativeDatChange::Xdat {
            dat,
            object_id,
            field,
            before,
            after,
        } => {
            state
                .xdat
                .tables
                .entry(dat.clone())
                .or_default()
                .entry(*object_id)
                .or_default()
                .insert(
                    field.clone(),
                    NumericOverride {
                        before: *before,
                        after: *after,
                    },
                );
        }
        NativeDatChange::Tbl {
            index,
            before,
            after,
        } => {
            state.tbl.values.insert(
                *index,
                TextOverride {
                    before: before.clone(),
                    after: after.clone(),
                },
            );
        }
        NativeDatChange::Requirement {
            dat,
            object_id,
            before,
            after,
        } => {
            state
                .requirements
                .tables
                .entry(dat.clone())
                .or_default()
                .insert(
                    *object_id,
                    TextOverride {
                        before: before.clone(),
                        after: after.clone(),
                    },
                );
        }
        NativeDatChange::Button {
            set_id,
            before,
            after,
        } => {
            state.buttons.values.insert(
                *set_id,
                TextOverride {
                    before: before.clone(),
                    after: after.clone(),
                },
            );
        }
    }
}

fn compact_defaults(state: &mut NativeDatState) {
    for tables in [&mut state.standard.tables, &mut state.xdat.tables] {
        for objects in tables.values_mut() {
            for fields in objects.values_mut() {
                fields.retain(|_, value| value.before != value.after);
            }
            objects.retain(|_, fields| !fields.is_empty());
        }
        tables.retain(|_, objects| !objects.is_empty());
    }
    state
        .tbl
        .values
        .retain(|_, value| value.before != value.after);
    for objects in state.requirements.tables.values_mut() {
        objects.retain(|_, value| value.before != value.after);
    }
    state
        .requirements
        .tables
        .retain(|_, objects| !objects.is_empty());
    state
        .buttons
        .values
        .retain(|_, value| value.before != value.after);
}

fn validate_requirement_payload(payload: &str) -> Result<(), String> {
    let mode = payload
        .split('.')
        .next()
        .unwrap_or_default()
        .parse::<u8>()
        .map_err(|_| "requirements payload first segment must be numeric (0-4)".to_string())?;
    if mode > 4 {
        return Err("requirements payload first segment must be numeric (0-4)".to_string());
    }
    Ok(())
}

fn validate_button_csv(csv: &str) -> Result<(), String> {
    if csv.is_empty() {
        return Err("button CSV must not be empty".to_string());
    }
    for (group_index, group) in csv.split('.').enumerate() {
        let fields: Vec<_> = group.split(',').collect();
        if fields.len() < 8 {
            return Err(format!(
                "button {} needs at least 8 numeric fields",
                group_index + 1
            ));
        }
        for (field_index, field) in fields.iter().take(8).enumerate() {
            field.parse::<i64>().map_err(|_| {
                format!(
                    "button {} field {} is not an integer",
                    group_index + 1,
                    field_index + 1
                )
            })?;
        }
    }
    Ok(())
}

fn validate_component(value: &str, label: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if value.contains(['\0', '\r', '\n', '[', ']']) {
        return Err(format!("{label} contains a reserved character"));
    }
    Ok(())
}

pub fn require_eps_source_path(path: &str) -> Result<(), String> {
    require_source_extension(path, "eps", "EPS")
}

pub fn require_python_source_path(path: &str) -> Result<(), String> {
    require_source_extension(path, "py", "Python")
}

pub fn require_editable_source_path(path: &str) -> Result<(), String> {
    let normalized = normalize_relative(path)?;
    if !normalized.starts_with("src/") || !matches_extension(&normalized, &["eps", "py"]) {
        return Err(crate::tr!("project.source_location"));
    }
    Ok(())
}

fn require_source_extension(path: &str, extension: &str, label: &str) -> Result<(), String> {
    let normalized = normalize_relative(path)?;
    if !normalized.starts_with("src/") || !matches_extension(&normalized, &[extension]) {
        return Err(crate::tr!(
            "project.source_location_kind",
            label = label,
            extension = extension
        ));
    }
    Ok(())
}

fn is_python_source_path(path: &str) -> bool {
    require_python_source_path(path).is_ok()
}

fn is_editable_source_path(path: &str) -> bool {
    require_editable_source_path(path).is_ok()
}

fn windows_case_fold(value: &str) -> String {
    value.to_lowercase()
}

/// Normalize a project-relative path that may appear as an EDS section header
/// (`[src/plugin.eps]`), so `[` and `]` are rejected outright.
pub fn normalize_relative(value: &str) -> Result<String, String> {
    normalize_relative_with(value, false, true)
}

/// Normalize the output map path. It is only ever emitted as the `[main]`
/// `output:` value, never as a section header, so `[EUD]name.scx` is allowed.
pub fn normalize_output_map_relative(value: &str) -> Result<String, String> {
    normalize_relative_with(value, true, true)
}

/// Normalize an arbitrary path under the project root for the `fs_*` tools.
/// They address the whole root, where `build/[EUD]name.scx` is a real file
/// name, so brackets are allowed; everything `rules.md` rejects still is.
pub(crate) fn normalize_relative_path(value: &str) -> Result<String, String> {
    normalize_relative_with(value, true, true)
}

/// `value` with every component Windows would not keep under its name made
/// keepable the way [`crate::release::file_title`] keeps a title (a device
/// stem gets a leading `_`): the rename a non-portable path needs.
fn portable_path(value: &str) -> String {
    value
        .split('/')
        .map(|part| {
            let kept = crate::release::file_title(part);
            let kept = if kept.is_empty() {
                "_".to_string()
            } else {
                kept
            };
            if windows_component_refusal(&kept).is_some() {
                format!("_{kept}")
            } else {
                kept
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Normalize `value`; with `portable`, a component Windows would rewrite or
/// redirect ([`windows_component_refusal`]) is refused with the rename.
fn normalize_relative_with(
    value: &str,
    allow_brackets: bool,
    portable: bool,
) -> Result<String, String> {
    if value.is_empty()
        || value.contains(['\0', '\\', '\r', '\n'])
        || (!allow_brackets && value.contains(['[', ']']))
    {
        return Err("path must be non-empty and use '/' separators".to_string());
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("path must be project-relative".to_string());
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part
                    .to_str()
                    .ok_or_else(|| "path must be UTF-8".to_string())?;
                if part.is_empty() || part == "." || part == ".." {
                    return Err("path contains an invalid component".to_string());
                }
                if let Some(reason) = windows_component_refusal(part).filter(|_| portable) {
                    return Err(crate::tr!(
                        "project.windows_name_refused",
                        value = value,
                        part = part,
                        reason = reason,
                        suggested = portable_path(value)
                    ));
                }
                parts.push(part);
            }
            _ => return Err("path contains traversal or a prefix".to_string()),
        }
    }
    if parts.is_empty() {
        return Err("path must contain at least one component".to_string());
    }
    Ok(parts.join("/"))
}

/// Why Windows would not store `part` under that exact name, if it would
/// not. A trailing dot or space is stripped (`.claude.` opens `.claude`), `:`
/// names an alternate data stream, `<>"|?*` are wildcards or invalid, and a
/// device stem (`COM1.png`, `nul.tar.gz`) opens the device. A path the
/// policy checked must be the path that is written, so all are refused.
fn windows_component_refusal(part: &str) -> Option<String> {
    if part.ends_with(['.', ' ']) {
        return Some(crate::tr!("project.windows_reason_trailing"));
    }
    if part.contains([':', '<', '>', '"', '|', '?', '*']) || part.chars().any(char::is_control) {
        return Some(crate::tr!("project.windows_reason_chars"));
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    let device = matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
            )
        })
    });
    device.then_some(crate::tr!("project.windows_reason_device"))
}

fn matches_extension(path: &str, extensions: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| extensions.iter().any(|ext| value.eq_ignore_ascii_case(ext)))
}

/// Build-time generated shadows of the canonical source tree. They are
/// outputs, never canonical state, so every source list/snapshot/revision/
/// search/export surface skips them (plan D8).
pub(crate) fn is_generated_artifact_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case("__epspy__") || name.eq_ignore_ascii_case("__pycache__")
}

fn collect_text_files(
    root: &Path,
    project_root: &Path,
    files: &mut Vec<String>,
) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(root)
        .map_err(stringify_io)?
        .collect::<Result<_, _>>()
        .map_err(stringify_io)?;
    entries.sort_by_key(|entry| entry.file_name().to_string_lossy().to_lowercase());
    for entry in entries {
        let file_type = entry.file_type().map_err(stringify_io)?;
        if file_type.is_dir()
            && is_generated_artifact_dir(entry.file_name().to_string_lossy().as_ref())
        {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path()).map_err(stringify_io)?;
        if file_type.is_symlink() || crate::memory::is_reparse_point(&metadata) {
            return Err(crate::tr!(
                "project.source_tree_link",
                path = entry.path().display()
            ));
        }
        if file_type.is_dir() {
            collect_text_files(&entry.path(), project_root, files)?;
        } else if file_type.is_file() {
            let relative = entry
                .path()
                .strip_prefix(project_root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            files.push(relative);
        }
    }
    Ok(())
}

fn nearest_existing_parent(mut path: &Path) -> Result<&Path, String> {
    while !path.exists() {
        path = path
            .parent()
            .ok_or_else(|| "path has no existing parent".to_string())?;
    }
    Ok(path)
}

fn canonical_or_absolute(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return fs::canonicalize(path).map_err(stringify_io);
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map_err(stringify_io)
        .map(|cwd| cwd.join(path))
}

fn read_bounded_text(path: &Path) -> Result<String, String> {
    let metadata = fs::metadata(path).map_err(stringify_io)?;
    if metadata.len() > MAX_TEXT_BYTES as u64 {
        return Err(format!(
            "text file exceeds {MAX_TEXT_BYTES} bytes: {}",
            path.display()
        ));
    }
    let bytes = fs::read(path).map_err(stringify_io)?;
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8(bytes[3..].to_vec()).map_err(|error| error.to_string());
    }
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

fn root_exists_as_symlink(root: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(root) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(stringify_io(error)),
    }
}

pub(crate) fn discover_manifest_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut manifests = Vec::new();
    for entry in fs::read_dir(root).map_err(stringify_io)? {
        let entry = entry.map_err(stringify_io)?;
        let file_name = entry.file_name();
        let is_eap = file_name
            .to_str()
            .and_then(|name| Path::new(name).extension())
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("eap"));
        if !is_eap {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path()).map_err(stringify_io)?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "canonical .eap manifest must be a regular, non-symlink file: {}",
                entry.path().display()
            ));
        }
        if !metadata.file_type().is_file() {
            return Err(format!(
                "canonical .eap manifest must be a regular file: {}",
                entry.path().display()
            ));
        }
        manifests.push(fs::canonicalize(entry.path()).map_err(stringify_io)?);
    }
    Ok(manifests)
}

fn discover_manifest_path(root: &Path) -> Result<PathBuf, String> {
    let mut manifests = discover_manifest_files(root)?;
    match manifests.len() {
        0 => Err(format!(
            "native project has no canonical .eap manifest in {}",
            root.display()
        )),
        1 => Ok(manifests.remove(0)),
        count => Err(format!(
            "native project has ambiguous canonical manifests ({count} .eap files)"
        )),
    }
}

fn reject_legacy_authority(root: &Path) -> Result<(), String> {
    for entry in fs::read_dir(root).map_err(stringify_io)? {
        let entry = entry.map_err(stringify_io)?;
        let is_descriptor = entry
            .path()
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("eudproj"));
        let is_legacy_manifest = entry
            .file_name()
            .to_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(LEGACY_PROJECT_MANIFEST_FILE));
        if is_descriptor || is_legacy_manifest {
            return Err("project has both canonical and legacy manifest authorities".to_string());
        }
    }
    Ok(())
}

fn ensure_no_symlink_components(path: &Path) -> Result<(), String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(stringify_io)?.join(path)
    };
    for ancestor in absolute.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if crate::memory::is_untrusted_link(&metadata) => {
                return Err(crate::tr!("project.path_link", path = ancestor.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(stringify_io(error)),
        }
    }
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let text = read_bounded_text(path)?;
    serde_json::from_str(&text)
        .map_err(|error| format!("invalid JSON '{}': {error}", path.display()))
}

fn read_json_or_default<T>(path: &Path) -> Result<T, String>
where
    T: for<'de> Deserialize<'de> + Default,
{
    match read_json(path) {
        Ok(value) => Ok(value),
        Err(error) if !path.exists() => Ok(T::default()),
        Err(error) => Err(error),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    write_atomic_bytes(path, &bytes).map_err(|error| error.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sorted_resources(e2_import: Option<&E2ImportManifest>) -> Vec<&ProjectResource> {
    let mut resources: Vec<_> = e2_import
        .map(|manifest| manifest.resources.iter().collect())
        .unwrap_or_default();
    resources.sort_by(|left, right| {
        windows_case_fold(&left.path)
            .cmp(&windows_case_fold(&right.path))
            .then_with(|| left.id.cmp(&right.id))
    });
    resources
}

fn validate_e2_import_manifest(e2_import: Option<&E2ImportManifest>) -> Result<(), String> {
    let Some(e2_import) = e2_import else {
        return Ok(());
    };
    if e2_import.fingerprint.trim().is_empty() || e2_import.fingerprint.contains('\0') {
        return Err("E2 import fingerprint must be non-empty".to_string());
    }
    if e2_import.provenance.source_name.trim().is_empty()
        || e2_import.provenance.source_name.contains('\0')
    {
        return Err("E2 import provenance sourceName must be non-empty".to_string());
    }
    let mut ids = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for resource in &e2_import.resources {
        if resource.id.trim().is_empty() || resource.id.contains(['\0', '\r', '\n']) {
            return Err("E2 resource id must be non-empty and single-line".to_string());
        }
        if !ids.insert(resource.id.to_lowercase()) {
            return Err(format!("duplicate E2 resource id: {}", resource.id));
        }
        let normalized = normalize_relative(&resource.path)
            .map_err(|error| format!("invalid E2 resource path '{}': {error}", resource.path))?;
        if normalized != resource.path {
            return Err(format!(
                "E2 resource path is not normalized: {}",
                resource.path
            ));
        }
        if !paths.insert(windows_case_fold(&resource.path)) {
            return Err(format!(
                "E2 resource path has a Windows case collision: {}",
                resource.path
            ));
        }
        let destination = normalize_relative(&resource.build_destination).map_err(|error| {
            format!(
                "invalid E2 resource buildDestination '{}': {error}",
                resource.build_destination
            )
        })?;
        if destination != resource.build_destination {
            return Err(format!(
                "E2 resource buildDestination is not normalized: {}",
                resource.build_destination
            ));
        }
        validate_lower_sha256(&resource.sha256, "E2 resource sha256")?;
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hash_file_into(path, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn hash_file_into(path: &Path, hasher: &mut Sha256) -> Result<(), String> {
    let mut file = fs::File::open(path).map_err(stringify_io)?;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(stringify_io)?;
        if count == 0 {
            return Ok(());
        }
        hasher.update(&buffer[..count]);
    }
}

fn stringify_io(error: std::io::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "eud-agent-native-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("maps")).unwrap();
        fs::write(root.join("maps/source.scx"), b"map").unwrap();
        root
    }

    fn manifest() -> ProjectManifest {
        ProjectManifest {
            schema_version: PROJECT_SCHEMA_VERSION,
            name: "Native Demo".to_string(),
            source_map: "maps/source.scx".to_string(),
            output_map: "build/output.scx".to_string(),
            main_file: "src/main.eps".to_string(),
            settings: ProjectSettings::default(),
            plugins: vec![EdsPlugin {
                section: "eudTurbo".to_string(),
                entries: Vec::new(),
                raw_text: None,
            }],
            python_entrypoints: Vec::new(),
            python_dependencies: Vec::new(),
            python_lock: None,
            editor_compatibility: None,
            e2_import: None,
        }
    }

    fn project(tag: &str) -> (PathBuf, NativeProject) {
        let root = unique_root(tag);
        let project = NativeProject::create(&root, manifest()).unwrap();
        project
            .write_source("src/main.eps", "function onPluginStart() {}\n")
            .unwrap();
        let reopened = NativeProject::open(&root).unwrap();
        (root, reopened)
    }

    #[test]
    fn creates_opens_and_snapshots_native_project() {
        let (root, project) = project("open");
        let status = project.status().unwrap();
        assert_eq!(status.name, "Native Demo");
        assert_eq!(project.list_source_files().unwrap(), vec!["src/main.eps"]);
        let snapshot = project.source_snapshot().unwrap();
        assert_eq!(snapshot.files.len(), 1);
        assert_eq!(snapshot.main_file, "src/main.eps");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn generated_artifact_dirs_stay_out_of_the_canonical_source_tree() {
        let (root, project) = project("artifacts");
        fs::create_dir_all(root.join("src/__epspy__")).unwrap();
        fs::write(root.join("src/__epspy__/main.py"), b"# generated shadow\n").unwrap();
        fs::create_dir_all(root.join("src/sub/__pycache__")).unwrap();
        fs::write(root.join("src/sub/__pycache__/x.pyc"), b"\x00\x01").unwrap();

        let reopened = NativeProject::open(&root).unwrap();
        assert_eq!(
            reopened.list_source_files().unwrap(),
            vec!["src/main.eps".to_string()]
        );
        assert!(!reopened.has_direct_python().unwrap());
        // Build artifacts must not perturb the project revision.
        assert_eq!(reopened.revision().unwrap(), project.revision().unwrap());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn source_mutations_stay_confined_and_track_main() {
        let (root, mut project) = project("source");
        assert!(project.write_source("../escape.eps", "x").is_err());
        project
            .move_source("src/main.eps", "src/core/main.eps")
            .unwrap();
        assert_eq!(project.manifest().main_file, "src/core/main.eps");
        assert!(project.delete_source("src/core/main.eps").is_err());
        fs::remove_dir_all(root).ok();
    }
    #[cfg(windows)]
    #[test]
    fn dependency_replace_restores_manifest_when_revision_fails_after_write() {
        use std::os::windows::fs::OpenOptionsExt;

        let (root, mut project) = project("dependency-revision-rollback");
        let before = fs::read(root.join(PROJECT_MANIFEST_FILE)).unwrap();
        let dependencies = vec!["demo==1.0".to_string()];
        let target = PythonLockTarget {
            os: PYTHON_LOCK_OS.to_string(),
            arch: PYTHON_LOCK_ARCH.to_string(),
            python_abi: "cp313".to_string(),
            euddraft_fingerprint: "a".repeat(64),
            uv_version: MANAGED_UV_VERSION.to_string(),
        };
        let packages = vec![PythonLockedPackage {
            name: "demo".to_string(),
            version: "1.0".to_string(),
            wheel_filename: "demo-1.0-py3-none-any.whl".to_string(),
            wheel_tags: vec!["py3-none-any".to_string()],
            artifact_url: "https://files.pythonhosted.org/packages/aa/demo-1.0-py3-none-any.whl"
                .to_string(),
            sha256: "b".repeat(64),
        }];
        let lock = PythonLock {
            digest: compute_python_lock_digest(&dependencies, &target, &packages).unwrap(),
            target,
            packages,
        };
        let _source_lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(root.join("src/main.eps"))
            .unwrap();
        assert!(project
            .replace_python_dependencies(dependencies, Some(lock))
            .is_err());
        assert_eq!(fs::read(root.join(PROJECT_MANIFEST_FILE)).unwrap(), before);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn main_file_requires_exact_existing_source_case() {
        let (root, mut project) = project("main-case");
        assert!(project.set_main_file("src/MAIN.eps").is_err());
        assert_eq!(project.manifest().main_file, "src/main.eps");
        assert_eq!(
            NativeProject::open(&root).unwrap().manifest().main_file,
            "src/main.eps"
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn renamed_manifest_remains_the_persistence_target() {
        let (root, project) = project("renamed-manifest");
        let original = root.join(PROJECT_MANIFEST_FILE);
        let renamed = root.join("custom-name.eap");
        fs::rename(&original, &renamed).unwrap();
        let mut reopened = NativeProject::open(&root).unwrap();
        reopened
            .create_source("src/alternate.eps", "function alternate() {}\n")
            .unwrap();
        reopened.set_main_file("src/alternate.eps").unwrap();
        assert!(!original.exists());
        let persisted: ProjectManifest =
            serde_json::from_slice(&fs::read(&renamed).unwrap()).unwrap();
        assert_eq!(persisted.main_file, "src/alternate.eps");
        drop(project);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn components_windows_would_rewrite_or_redirect_are_refused() {
        // Windows strips a trailing dot or space, `:` opens an alternate data
        // stream, and a device stem names a device whatever its extension:
        // each would make the written file differ from the checked path.
        for refused in [
            ".claude./settings.json",
            "dat./standard.json",
            "src ./x.json",
            "src/x.eps.",
            "src/x.eps ",
            "assets/x:y.png",
            "assets/x<y.png",
            "assets/x>y.png",
            "assets/x\"y.png",
            "assets/x|y.png",
            "assets/x?y.png",
            "assets/x*y.png",
            "COM1.png",
            "assets/com1",
            "assets/LPT9.txt",
            "nul.tar.gz",
            "CON",
            "aux.md",
            "prn/x.md",
            "conin$.txt",
            "COM\u{b9}.txt",
        ] {
            assert!(
                normalize_relative_path(refused).is_err(),
                "{refused} must be refused"
            );
            assert!(normalize_relative(refused).is_err(), "{refused}");
        }
        for allowed in [
            ".eud-agent/workspace/specs/a.md",
            ".gitignore",
            ".git/config",
            "src/main.eps",
            "notes/con-notes.md",
            "assets/COM10.png",
            "assets/console.png",
            "build/[EUD]Arena.scx",
            "docs/a b.md",
            "docs/.hidden",
        ] {
            assert!(
                normalize_relative_path(allowed).is_ok(),
                "{allowed} must stay addressable"
            );
        }
    }

    #[test]
    fn a_title_windows_cannot_keep_in_a_file_name_still_gives_a_default_output() {
        assert_eq!(
            default_output_map("Zerg: Rush", "scx"),
            "build/[EUD]Zerg Rush.scx"
        );
        assert_eq!(
            default_output_map("a?b*<c>|\"d\".", "scm"),
            "build/[EUD]abcd.scm"
        );
        for title in ["Zerg: Rush", "What?", "con", "a/b\\c", "  ", "..."] {
            let output = default_output_map(title, "scx");
            assert!(
                normalize_output_map_relative(&output).is_ok(),
                "{title} -> {output}"
            );
        }
    }

    #[test]
    fn a_stored_output_map_windows_would_rewrite_opens_and_names_the_rename() {
        // Given: a manifest written before the portability rules, whose
        // output map Windows would not store under that name.
        let (root, project) = project("legacy-output");
        drop(project);
        let path = root.join(PROJECT_MANIFEST_FILE);
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["outputMap"] = serde_json::json!("build/[EUD]Zerg: Rush.scx");
        fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        // Then: the project still opens, and the build names the rename.
        let reopened = NativeProject::open(&root).unwrap();
        let error = reopened.output_map_path().unwrap_err();
        assert!(error.contains("바꾸세요"), "{error}");
        assert!(error.contains("build/[EUD]Zerg Rush.scx"), "{error}");
        // A stored output map that leaves the root is still refused.
        manifest["outputMap"] = serde_json::json!("../outside.scx");
        fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        assert!(NativeProject::open(&root).is_err());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_non_portable_source_name_is_refused_with_its_recovery() {
        let error = normalize_relative("src/aux.eps").unwrap_err();
        assert!(error.contains("src/aux.eps"), "{error}");
        assert!(error.contains("이름을 바꾸세요"), "{error}");
        let error = normalize_relative("src/a:b.eps").unwrap_err();
        assert!(error.contains("이름을 바꾸세요"), "{error}");
    }

    #[test]
    fn brackets_are_allowed_only_in_the_output_map() {
        assert_eq!(default_output_map("Arena", "scx"), "build/[EUD]Arena.scx");
        assert_eq!(
            normalize_output_map_relative("build/[EUD]Arena.scx").unwrap(),
            "build/[EUD]Arena.scx"
        );
        assert!(normalize_relative("build/[EUD]Arena.scx").is_err());

        let mut bracketed = manifest();
        bracketed.output_map = "build/[EUD]Arena.scx".to_string();
        validate_manifest(&bracketed).unwrap();

        let mut source = manifest();
        source.source_map = "maps/[EUD]source.scx".to_string();
        assert!(validate_manifest(&source).is_err());
        let mut main = manifest();
        main.main_file = "src/[main].eps".to_string();
        assert!(validate_manifest(&main).is_err());

        let (root, mut project) = project("bracketed-output");
        project
            .set_project_setting("SaveMapName", "build/[EUD]Arena.scx")
            .unwrap();
        assert!(project
            .set_project_setting("OpenMapName", "maps/[EUD]source.scx")
            .is_err());
        let output = project.output_map_path().unwrap();
        assert!(output.starts_with(project.root()));
        assert!(output.ends_with(Path::new("build").join("[EUD]Arena.scx")));
        // The EDS `[main]` value keeps the brackets verbatim and stays a value line.
        let eds = format!(
            "[main]\ninput: maps/source.scx\noutput: {}\n",
            project.manifest().output_map
        );
        assert!(eds
            .lines()
            .all(|line| !(line.starts_with('[') && line.ends_with(']')) || line == "[main]"));
        drop(project);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn release_titles_round_trip_and_leave_untitled_manifests_unchanged() {
        // A manifest without titles serializes without the new keys, so an
        // existing .eap is rewritten byte-for-byte as it was.
        let untitled = serde_json::to_string(&manifest()).unwrap();
        assert!(!untitled.contains("outputTitle"));
        assert!(!untitled.contains("releaseTitle"));
        let parsed: ProjectManifest = serde_json::from_str(&untitled).unwrap();
        assert_eq!(parsed, manifest());

        let (root, mut project) = project("release-output");
        project
            .set_release_output(
                "build/[EUD]운빨디펜스v1.3.scx",
                "\u{3}운빨디펜스 v1.3",
                Some("\u{3}운빨디펜스"),
            )
            .unwrap();
        let reopened = NativeProject::open(&root).unwrap();
        assert_eq!(
            reopened.manifest().output_map,
            "build/[EUD]운빨디펜스v1.3.scx"
        );
        assert_eq!(
            reopened.manifest().settings.output_title.as_deref(),
            Some("\u{3}운빨디펜스 v1.3")
        );
        assert_eq!(
            reopened.manifest().settings.release_title.as_deref(),
            Some("\u{3}운빨디펜스")
        );

        // Without a named title the stored one stays; a bad title changes nothing.
        project
            .set_release_output("build/[EUD]운빨디펜스v1.4.scx", "운빨디펜스 v1.4", None)
            .unwrap();
        assert_eq!(
            project.manifest().settings.release_title.as_deref(),
            Some("\u{3}운빨디펜스")
        );
        assert!(project
            .set_release_output("build/x.scx", "two\nlines", None)
            .is_err());
        assert_eq!(
            project.manifest().output_map,
            "build/[EUD]운빨디펜스v1.4.scx"
        );
        assert_eq!(
            NativeProject::open(&root)
                .unwrap()
                .manifest()
                .settings
                .output_title
                .as_deref(),
            Some("운빨디펜스 v1.4")
        );

        // The settings keys clear a title with an empty value.
        project.set_project_setting("OutputTitle", "").unwrap();
        assert_eq!(project.manifest().settings.output_title, None);
        drop(project);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn manifest_rejects_eds_scalar_injection_and_invalid_entrypoint_matrix() {
        let mut injected = manifest();
        injected.settings.decode_unit_name = Some("True\n[src/hidden.py]".to_string());
        assert!(validate_manifest(&injected).is_err());

        let mut path_injected = manifest();
        path_injected.output_map = "build/output.scx\n[src/hidden.py]\n#keep.scx".to_string();
        assert!(validate_manifest(&path_injected).is_err());

        let (root, project) = project("invalid-python-entrypoints");
        project.create_source("src/bootstrap.py", "pass\n").unwrap();
        let manifest_path = root.join(PROJECT_MANIFEST_FILE);
        let base: ProjectManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        for entrypoints in [
            vec![
                "src/bootstrap.py".to_string(),
                "src/BOOTSTRAP.py".to_string(),
            ],
            vec!["../outside.py".to_string()],
            vec!["src/missing.py".to_string()],
            vec!["src/BOOTSTRAP.py".to_string()],
            vec!["src/main.eps".to_string()],
        ] {
            let mut invalid = base.clone();
            invalid.python_entrypoints = entrypoints;
            write_json(&manifest_path, &invalid).unwrap();
            assert!(NativeProject::open(&root).is_err());
        }
        write_json(&manifest_path, &base).unwrap();
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn revision_tracks_source_map_bytes_but_not_build_output() {
        let (root, project) = project("source-map-revision");
        let source = project.source_map_path().unwrap();
        let original = fs::read(&source).unwrap();
        let before = project.revision().unwrap();
        fs::write(project.output_map_path().unwrap(), b"built map").unwrap();
        assert_eq!(project.revision().unwrap(), before);

        let mut edited = original.clone();
        edited[0] ^= 1;
        fs::write(&source, edited).unwrap();
        let after = project.revision().unwrap();
        assert_ne!(after, before);
        let reopened = NativeProject::open(&root).unwrap();
        assert_eq!(reopened.revision().unwrap(), after);

        fs::write(&source, original).unwrap();
        assert_eq!(project.revision().unwrap(), before);
        fs::remove_file(&source).unwrap();
        assert!(project.revision().is_err());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn helper_only_python_change_updates_project_revision() {
        let (root, project) = project("python-helper-revision");
        project
            .create_source("src/helper.py", "VALUE = 1\n")
            .unwrap();
        let before = project.revision().unwrap();
        project
            .write_source("src/helper.py", "VALUE = 2\n")
            .unwrap();
        let after = project.revision().unwrap();
        assert_ne!(before, after);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn python_lock_identity_rejects_every_tampered_field() {
        let dependencies = vec!["demo==1.0".to_string()];
        let target = PythonLockTarget {
            os: PYTHON_LOCK_OS.to_string(),
            arch: PYTHON_LOCK_ARCH.to_string(),
            python_abi: "cp313".to_string(),
            euddraft_fingerprint: "a".repeat(64),
            uv_version: MANAGED_UV_VERSION.to_string(),
        };
        let packages = vec![PythonLockedPackage {
            name: "demo".to_string(),
            version: "1.0".to_string(),
            wheel_filename: "demo-1.0-py3-none-any.whl".to_string(),
            wheel_tags: vec!["py3-none-any".to_string()],
            artifact_url: "https://files.pythonhosted.org/packages/aa/demo-1.0-py3-none-any.whl"
                .to_string(),
            sha256: "b".repeat(64),
        }];
        let lock = PythonLock {
            digest: compute_python_lock_digest(&dependencies, &target, &packages).unwrap(),
            target,
            packages,
        };
        validate_python_lock(&dependencies, Some(&lock)).unwrap();
        let mut variants = Vec::new();
        let mut value = lock.clone();
        value.packages[0].wheel_filename = "demo-1.0-cp313-cp313-win_amd64.whl".to_string();
        variants.push(value);
        let mut value = lock.clone();
        value.packages[0].sha256 = "c".repeat(64);
        variants.push(value);
        let mut value = lock.clone();
        value.packages[0].artifact_url = "https://example.invalid/demo.whl".to_string();
        variants.push(value);
        let mut value = lock.clone();
        value.target.euddraft_fingerprint = "d".repeat(64);
        variants.push(value);
        let mut value = lock.clone();
        value.target.python_abi = "cp312".to_string();
        variants.push(value);
        let mut value = lock;
        value.digest = "e".repeat(64);
        variants.push(value);
        for tampered in variants {
            assert!(validate_python_lock(&dependencies, Some(&tampered)).is_err());
        }
    }

    #[test]
    fn python_sources_are_first_class_and_selected_entrypoints_are_guarded() {
        let (root, mut project) = project("python-source");
        project
            .create_source("src/bootstrap.py", "from eudplib import *\n")
            .unwrap();
        assert!(project.create_source("src/bad.txt", "x").is_err());
        assert!(project.set_main_file("src/bootstrap.py").is_err());

        let mut manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(root.join(PROJECT_MANIFEST_FILE)).unwrap()).unwrap();
        manifest.python_entrypoints = vec!["src/bootstrap.py".to_string()];
        write_json(&root.join(PROJECT_MANIFEST_FILE), &manifest).unwrap();

        let mut reopened = NativeProject::open(&root).unwrap();
        assert!(reopened.has_direct_python().unwrap());
        assert!(reopened
            .source_snapshot()
            .unwrap()
            .files
            .iter()
            .any(|file| file.path == "src/bootstrap.py"));
        reopened
            .move_source("src/bootstrap.py", "src/runtime/bootstrap.py")
            .unwrap();
        assert_eq!(
            reopened.manifest().python_entrypoints,
            vec!["src/runtime/bootstrap.py"]
        );
        assert!(reopened.delete_source("src/runtime/bootstrap.py").is_err());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn exact_python_dependencies_normalize_and_reject_unsupported_forms() {
        assert_eq!(
            validate_python_dependencies(&[
                "Requests==2.032.0".to_string(),
                "typing_extensions==4.12.2".to_string(),
            ])
            .unwrap(),
            vec!["requests==2.32.0", "typing-extensions==4.12.2"]
        );
        for invalid in [
            "requests>=2",
            "requests",
            "requests[security]==2.32.0",
            "git+https://example.test/x",
        ] {
            assert!(
                validate_python_dependencies(&[invalid.to_string()]).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn dat_patch_is_atomic_deduplicated_and_persistent() {
        let (root, mut project) = project("patch");
        let target = DatTarget::Dat {
            dat: "units".to_string(),
            object_id: 0,
            field: "Hit Points".to_string(),
        };
        let baseline = BTreeMap::from([(target.clone(), DatScalar::Number(10240))]);
        let patch = NativeDatPatch {
            changes: vec![NativeDatChange::Dat {
                dat: "units".to_string(),
                object_id: 0,
                field: "Hit Points".to_string(),
                before: 10240,
                after: 20480,
            }],
        };
        assert_eq!(
            project
                .apply_dat_patch(&patch, &baseline)
                .unwrap()
                .change_count,
            1
        );
        assert_eq!(
            project.current_dat_value(&target),
            Some(DatScalar::Number(20480))
        );
        let reopened = NativeProject::open(&root).unwrap();
        assert_eq!(
            reopened.current_dat_value(&target),
            Some(DatScalar::Number(20480))
        );

        let duplicate_change = NativeDatChange::Dat {
            dat: "units".to_string(),
            object_id: 0,
            field: "Hit Points".to_string(),
            before: 20480,
            after: 30000,
        };
        let duplicate = NativeDatPatch {
            changes: vec![duplicate_change.clone(), duplicate_change],
        };
        assert!(project
            .apply_dat_patch(&duplicate, &baseline)
            .unwrap_err()
            .contains("duplicates"));
        assert_eq!(
            project.current_dat_value(&target),
            Some(DatScalar::Number(20480))
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn stale_or_invalid_complex_patch_changes_nothing() {
        let (root, mut project) = project("stale");
        let baseline = BTreeMap::from([(
            DatTarget::Requirement {
                dat: "units".to_string(),
                object_id: 0,
            },
            DatScalar::Text("0".to_string()),
        )]);
        let patch = NativeDatPatch {
            changes: vec![NativeDatChange::Requirement {
                dat: "units".to_string(),
                object_id: 0,
                before: "0".to_string(),
                after: "Default".to_string(),
            }],
        };
        assert!(project
            .apply_dat_patch(&patch, &baseline)
            .unwrap_err()
            .contains("numeric"));
        assert!(project.dat().requirements.tables.is_empty());
        fs::remove_dir_all(root).ok();
    }
    #[test]
    fn batch_patch_persists_exact_state_for_1_50_and_200_changes() {
        for count in [1_u32, 50, 200] {
            let (root, mut project) = project(&format!("batch-{count}"));
            let mut baselines = BTreeMap::new();
            let mut changes = Vec::with_capacity(count as usize);
            for object_id in 0..count {
                let target = DatTarget::Dat {
                    dat: "units".to_string(),
                    object_id,
                    field: "Hit Points".to_string(),
                };
                baselines.insert(target, DatScalar::Number(0));
                changes.push(NativeDatChange::Dat {
                    dat: "units".to_string(),
                    object_id,
                    field: "Hit Points".to_string(),
                    before: 0,
                    after: i64::from(object_id) + 1,
                });
            }

            let applied = project
                .apply_dat_patch(&NativeDatPatch { changes }, &baselines)
                .unwrap();
            let reopened = NativeProject::open(&root).unwrap();

            assert_eq!(applied.change_count, count as usize);
            assert_eq!(
                reopened.dat().standard.tables.get("units").unwrap().len(),
                count as usize
            );
            for object_id in 0..count {
                let value = &reopened.dat().standard.tables["units"][&object_id]["Hit Points"];
                assert_eq!(value.before, 0);
                assert_eq!(value.after, i64::from(object_id) + 1);
            }
            fs::remove_dir_all(root).ok();
        }
    }
}

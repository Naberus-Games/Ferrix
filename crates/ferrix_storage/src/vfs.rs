//! Runtime virtual filesystem (`AssetVfs`) mounting seekable Zstd `.pak` archives
//! with deterministic episodic override priority (`core.pak` -> `ep01.pak`..`ep06.pak` ->
//! other `.pak`s) and optional loose-directory fallback.

use crate::{lock::StorageError, pak::PakReader};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static VFS_STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Backing source mounted into an [`AssetVfs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsSource {
    /// A seekable Zstd `.pak` archive mounted for O(1) entry lookup.
    Pak(PathBuf),
    /// An optional loose filesystem directory used as fallback after mounted `.pak` archives.
    LooseDir(PathBuf),
}

/// Private RAII staging directory materialized from an [`AssetVfs`] for loaders that
/// require filesystem path handles (cleaned up automatically on [`Drop`]).
#[derive(Debug)]
pub struct VfsStagingDir {
    root: PathBuf,
}

impl VfsStagingDir {
    fn create_unique() -> Result<Self, StorageError> {
        let seq = VFS_STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ferrix_vfs_stage_{}_{seq}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Root filesystem path of the materialized staging directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root
    }
}

impl AsRef<Path> for VfsStagingDir {
    fn as_ref(&self) -> &Path {
        &self.root
    }
}

impl Drop for VfsStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Debug)]
struct MountedPak {
    reader: PakReader,
}

/// Runtime virtual filesystem that reads directly from mounted seekable `.pak` archives
/// (with higher episode packs overriding `core.pak`) and optionally falls back to a
/// loose project directory.
#[derive(Debug, Default)]
pub struct AssetVfs {
    paks: Vec<MountedPak>,
    mounted_pak_paths: Vec<PathBuf>,
    entry_index: BTreeMap<String, usize>,
    loose_root: Option<PathBuf>,
}

impl AssetVfs {
    /// Construct an empty `.pak`-only [`AssetVfs`] with no loose filesystem fallback.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct an [`AssetVfs`] configured with a loose filesystem fallback directory.
    ///
    /// Mounted `.pak` archives always take priority over `loose_root`.
    #[must_use]
    pub fn with_loose_root(loose_root: PathBuf) -> Self {
        Self {
            paks: Vec::new(),
            mounted_pak_paths: Vec::new(),
            entry_index: BTreeMap::new(),
            loose_root: Some(loose_root),
        }
    }

    /// Replace or clear the optional loose fallback directory.
    pub fn set_loose_root(&mut self, loose_root: Option<PathBuf>) {
        self.loose_root = loose_root;
    }

    /// Borrow the configured loose fallback directory, if any.
    #[must_use]
    pub fn loose_root(&self) -> Option<&Path> {
        self.loose_root.as_deref()
    }

    /// Mount a single `.pak` archive, overriding any previously mounted entries with the
    /// same logical path. Returns the number of entries indexed from the archive.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `pak_path` cannot be opened or fails archive validation.
    pub fn mount_pak(&mut self, pak_path: &Path) -> Result<usize, StorageError> {
        let reader = PakReader::open(pak_path)?;
        let pak_idx = self.paks.len();
        let entry_count = reader.index().entries.len();

        for raw_key in reader.index().entries.keys() {
            let normalized = normalize_vfs_path(raw_key)?;
            self.entry_index.insert(normalized, pak_idx);
        }

        self.paks.push(MountedPak { reader });
        self.mounted_pak_paths.push(pak_path.to_path_buf());
        Ok(entry_count)
    }

    /// Deterministically mount every `.pak` file inside `dir` in canonical priority order:
    /// `core.pak` first, then `ep01.pak`..`ep06.pak` (and higher numbered episode packs) in
    /// ascending order, then any remaining `.pak` files sorted lexicographically.
    ///
    /// Later packs override earlier ones when logical paths collide (so `ep01.pak` overrides
    /// `core.pak`, `ep02.pak` overrides `ep01.pak`, etc.). Returns the total number of entries
    /// indexed across all mounted `.pak` archives.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `dir` does not exist, cannot be read, or any `.pak` is invalid.
    pub fn mount_pak_dir(&mut self, dir: &Path) -> Result<usize, StorageError> {
        if !dir.is_dir() {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("pak directory not found: {}", dir.display()),
            )));
        }

        let mut pak_files = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && has_pak_extension(&path) {
                pak_files.push(path);
            }
        }
        pak_files.sort_by_key(|p| pak_mount_sort_key(p));

        let mut total_entries = 0usize;
        for pak_path in pak_files {
            total_entries += self.mount_pak(&pak_path)?;
        }
        Ok(total_entries)
    }

    /// Read raw bytes for `rel_path` (normalizing leading `./` and `/`).
    ///
    /// Mounted `.pak` archives are checked first via O(1) [`PakReader::read_entry`] random
    /// access; the loose fallback directory is consulted only if configured and absent from
    /// all mounted `.pak` archives.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidPath`] for empty or `..`-traversal paths,
    /// [`StorageError::MissingAsset`] when absent, or I/O/integrity errors on read failure.
    pub fn read_bytes(&mut self, rel_path: &str) -> Result<Vec<u8>, StorageError> {
        let normalized = normalize_vfs_path(rel_path)?;
        if let Some(&pak_idx) = self.entry_index.get(&normalized) {
            return self.paks[pak_idx].reader.read_entry(&normalized);
        }
        if let Some(root) = &self.loose_root {
            let disk_path = root.join(&normalized);
            if disk_path.is_file() {
                return Ok(fs::read(&disk_path)?);
            }
        }
        Err(StorageError::MissingAsset(normalized))
    }

    /// Read UTF-8 text for `rel_path`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the entry is missing, unreadable, or not valid UTF-8.
    pub fn read_to_string(&mut self, rel_path: &str) -> Result<String, StorageError> {
        let bytes = self.read_bytes(rel_path)?;
        String::from_utf8(bytes).map_err(|err| {
            StorageError::InvalidStream(format!("asset {rel_path:?} is not valid UTF-8: {err}"))
        })
    }

    /// Returns `true` if `rel_path` exists in any mounted `.pak` archive or the configured
    /// loose fallback root.
    #[must_use]
    pub fn exists(&self, rel_path: &str) -> bool {
        let Ok(normalized) = normalize_vfs_path(rel_path) else {
            return false;
        };
        if self.entry_index.contains_key(&normalized) {
            return true;
        }
        if let Some(root) = &self.loose_root {
            return root.join(&normalized).is_file();
        }
        false
    }

    /// Slice of mounted `.pak` archive paths in mount order (lowest to highest priority).
    #[must_use]
    pub fn mounted_paks(&self) -> &[PathBuf] {
        &self.mounted_pak_paths
    }

    /// All mounted sources in resolution order (`.pak` archives followed by optional loose dir).
    #[must_use]
    pub fn sources(&self) -> Vec<VfsSource> {
        let mut out: Vec<VfsSource> = self
            .mounted_pak_paths
            .iter()
            .cloned()
            .map(VfsSource::Pak)
            .collect();
        if let Some(root) = &self.loose_root {
            out.push(VfsSource::LooseDir(root.clone()));
        }
        out
    }

    /// Deterministically sorted list of logical asset paths visible through this VFS.
    #[must_use]
    pub fn list_paths(&self) -> Vec<String> {
        let mut paths: BTreeSet<String> = self.entry_index.keys().cloned().collect();
        if let Some(root) = &self.loose_root {
            collect_loose_paths(root, root, &mut paths);
        }
        paths.into_iter().collect()
    }

    /// Extract every asset visible in this VFS into `dest_dir`, preserving directory layout
    /// and override priority. Returns the number of materialized files.
    ///
    /// # Errors
    /// Returns [`StorageError`] if reading from a `.pak` or writing to `dest_dir` fails.
    pub fn materialize_to_dir(&mut self, dest_dir: &Path) -> Result<usize, StorageError> {
        fs::create_dir_all(dest_dir)?;
        let paths = self.list_paths();
        let mut written = 0usize;
        for rel_path in paths {
            let bytes = self.read_bytes(&rel_path)?;
            let target = dest_dir.join(&rel_path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, &bytes)?;
            written += 1;
        }
        Ok(written)
    }

    /// Materialize all mounted assets into a private RAII temporary directory cleaned up
    /// automatically when the returned [`VfsStagingDir`] is dropped.
    ///
    /// # Errors
    /// Returns [`StorageError`] if creating the staging directory or hydrating any entry fails.
    pub fn materialize_to_temp_dir(&mut self) -> Result<VfsStagingDir, StorageError> {
        let staging = VfsStagingDir::create_unique()?;
        let _ = self.materialize_to_dir(staging.path())?;
        Ok(staging)
    }
}

/// Normalize a VFS lookup path by collapsing `./`, leading `/`, repeated `//`, and `\\`
/// while rejecting empty paths and `..` parent traversal segments.
///
/// # Errors
/// Returns [`StorageError::InvalidPath`] if the path is empty or contains `..`.
pub fn normalize_vfs_path(raw: &str) -> Result<String, StorageError> {
    let slash_norm = raw.trim().replace('\\', "/");
    let mut segments = Vec::new();
    for seg in slash_norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(StorageError::InvalidPath(raw.to_owned()));
        }
        segments.push(seg);
    }
    if segments.is_empty() {
        return Err(StorageError::InvalidPath(raw.to_owned()));
    }
    Ok(segments.join("/"))
}

fn has_pak_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
}

fn pak_mount_sort_key(path: &Path) -> (u8, u32, String) {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if lower == "core.pak" {
        return (0, 0, lower);
    }
    if let Some(stem) = lower.strip_suffix(".pak") {
        if let Some(rest) = stem.strip_prefix("ep") {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(ep_num) = rest.parse::<u32>() {
                    return (1, ep_num, lower);
                }
            }
        }
    }
    (2, u32::MAX, lower)
}

fn collect_loose_paths(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let skip = rel.components().any(|comp| {
            matches!(
                comp.as_os_str().to_str(),
                Some(".git" | "target" | ".ferrix_cache")
            )
        });
        if skip {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_loose_paths(root, &path, out);
        } else if ft.is_file() {
            let raw = rel.to_string_lossy().replace('\\', "/");
            if let Ok(norm) = normalize_vfs_path(&raw) {
                out.insert(norm);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pak::PakBuilder;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("ferrix_vfs_{tag}_{}_{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn vfs_pak_only_zero_loose_files_readback_and_normalization() {
        let tmp = TestDir::new("pak_only");
        let pak_path = tmp.path().join("core.pak");

        let mut builder = PakBuilder::new("core").with_demo_guard(true);
        builder
            .add_bytes(
                "scenes/main.ron",
                "core",
                "all",
                b"(version: 1, kind: Scene, entities: [])\n",
            )
            .unwrap()
            .add_bytes("assets/meshes/crate.glb", "core", "all", b"glTF-crate")
            .unwrap()
            .add_bytes("scripts/pulse.fx", "core", "all", b"fn _process(n, dt) {}")
            .unwrap();
        builder.write_to(&pak_path).unwrap();

        let mut vfs = AssetVfs::new();
        assert_eq!(vfs.mount_pak(&pak_path).unwrap(), 3);
        assert_eq!(vfs.mounted_paks(), std::slice::from_ref(&pak_path));
        assert_eq!(vfs.sources(), vec![VfsSource::Pak(pak_path)]);
        assert_eq!(
            vfs.list_paths(),
            vec![
                "assets/meshes/crate.glb".to_owned(),
                "scenes/main.ron".to_owned(),
                "scripts/pulse.fx".to_owned(),
            ]
        );

        // Leading `./`, `/`, repeated `//`, and backslashes normalize cleanly.
        assert!(vfs.exists("scenes/main.ron"));
        assert!(vfs.exists("./scenes/main.ron"));
        assert!(vfs.exists("/scenes/main.ron"));
        assert!(vfs.exists("assets//meshes/crate.glb"));
        assert!(!vfs.exists("scenes/missing.ron"));
        assert!(!vfs.exists("../etc/passwd"));

        assert_eq!(
            vfs.read_to_string("./scenes/main.ron").unwrap(),
            "(version: 1, kind: Scene, entities: [])\n"
        );
        assert_eq!(
            vfs.read_bytes("/assets/meshes/crate.glb").unwrap(),
            b"glTF-crate"
        );
        assert!(matches!(
            vfs.read_bytes("assets/missing.bin"),
            Err(StorageError::MissingAsset(_))
        ));
        assert!(matches!(
            vfs.read_bytes("../escape.ron"),
            Err(StorageError::InvalidPath(_))
        ));
    }

    #[test]
    fn vfs_mount_pak_dir_enforces_core_then_episodes_override_priority() {
        let tmp = TestDir::new("override_priority");
        let pak_dir = tmp.path().join("paks");
        fs::create_dir_all(&pak_dir).unwrap();
        fs::write(pak_dir.join("notes.txt"), b"ignored non-pak").unwrap();

        let mut core = PakBuilder::new("core");
        core.add_bytes("scenes/shared.ron", "core", "all", b"from-core")
            .unwrap()
            .add_bytes("assets/core_only.bin", "core", "all", b"core-payload")
            .unwrap()
            .add_bytes("assets/tiered.bin", "core", "all", b"tier-core")
            .unwrap();
        core.write_to(&pak_dir.join("core.pak")).unwrap();

        let mut ep01 = PakBuilder::new("ep01");
        ep01.add_bytes("scenes/shared.ron", "ep01", "all", b"from-ep01")
            .unwrap()
            .add_bytes("assets/tiered.bin", "ep01", "all", b"tier-ep01")
            .unwrap();
        ep01.write_to(&pak_dir.join("ep01.pak")).unwrap();

        let mut ep03 = PakBuilder::new("ep03").with_demo_guard(false);
        ep03.add_bytes("assets/tiered.bin", "ep03", "all", b"tier-ep03")
            .unwrap()
            .add_bytes("scenes/ep03_ending.ron", "ep03", "all", b"ep03-scene")
            .unwrap();
        ep03.write_to(&pak_dir.join("ep03.pak")).unwrap();

        let mut patch = PakBuilder::new("zzz_hotfix").with_demo_guard(false);
        patch
            .add_bytes("assets/hotfix.bin", "core", "all", b"patched")
            .unwrap();
        patch.write_to(&pak_dir.join("zzz_hotfix.pak")).unwrap();

        let mut vfs = AssetVfs::new();
        let indexed = vfs.mount_pak_dir(&pak_dir).unwrap();
        assert_eq!(indexed, 8);

        let names: Vec<String> = vfs
            .mounted_paks()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["core.pak", "ep01.pak", "ep03.pak", "zzz_hotfix.pak"]
        );

        // Higher episodes override lower packs on colliding paths.
        assert_eq!(vfs.read_bytes("scenes/shared.ron").unwrap(), b"from-ep01");
        assert_eq!(vfs.read_bytes("assets/tiered.bin").unwrap(), b"tier-ep03");
        assert_eq!(
            vfs.read_bytes("assets/core_only.bin").unwrap(),
            b"core-payload"
        );
        assert_eq!(
            vfs.read_bytes("scenes/ep03_ending.ron").unwrap(),
            b"ep03-scene"
        );
        assert_eq!(vfs.read_bytes("assets/hotfix.bin").unwrap(), b"patched");
    }

    #[test]
    fn vfs_loose_fallback_and_staging_materialization_cleanup() {
        let tmp = TestDir::new("loose_and_stage");
        let loose = tmp.path().join("loose");
        fs::create_dir_all(loose.join("assets")).unwrap();
        fs::write(loose.join("assets/override.txt"), b"loose-version").unwrap();
        fs::write(loose.join("assets/loose_only.txt"), b"from-loose-disk").unwrap();

        let pak_path = tmp.path().join("core.pak");
        let mut core = PakBuilder::new("core");
        core.add_bytes("assets/override.txt", "core", "all", b"pak-version")
            .unwrap();
        core.write_to(&pak_path).unwrap();

        let mut vfs = AssetVfs::with_loose_root(loose.clone());
        vfs.mount_pak(&pak_path).unwrap();

        // Mounted .pak takes priority over loose root; missing-in-pak falls back to loose root.
        assert_eq!(
            vfs.read_to_string("assets/override.txt").unwrap(),
            "pak-version"
        );
        assert_eq!(
            vfs.read_to_string("assets/loose_only.txt").unwrap(),
            "from-loose-disk"
        );
        assert_eq!(
            vfs.sources(),
            vec![VfsSource::Pak(pak_path), VfsSource::LooseDir(loose)]
        );

        let staged = vfs.materialize_to_temp_dir().unwrap();
        let staged_root = staged.path().to_path_buf();
        assert_eq!(
            fs::read_to_string(staged_root.join("assets/override.txt")).unwrap(),
            "pak-version"
        );
        assert_eq!(
            fs::read_to_string(staged_root.join("assets/loose_only.txt")).unwrap(),
            "from-loose-disk"
        );
        drop(staged);
        assert!(
            !staged_root.exists(),
            "staging directory must be removed on drop"
        );
    }
}

//! Runtime `.pak` project mounting backed by [`ferrix_storage::AssetVfs`].
//!
//! Hydrates mounted `.pak` archives (`core.pak`, `ep01.pak`..`ep06.pak`, or explicit `.pak`
//! paths) into a private RAII runtime staging directory cleaned up automatically on [`Drop`],
//! while also exposing direct zero-loose-file [`AssetVfs`] byte/string/codec reads.

use ferrix_storage::{
    AssetVfs, DecodedAudio, DecodedTexture, VfsStagingDir, decode_cooked_ktx2, decode_cooked_opus,
    normalize_vfs_path,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A Ferrix project mounted directly from one or more seekable Zstd `.pak` archives
/// with zero loose project files required on disk.
#[derive(Debug)]
pub struct PakMountedProject {
    vfs: AssetVfs,
    staging: VfsStagingDir,
}

impl PakMountedProject {
    /// Mount explicit `.pak` files in the provided order (later archives override earlier ones
    /// when logical paths collide).
    ///
    /// # Errors
    /// Returns an error if `pak_paths` is empty, any `.pak` fails verification, or staging fails.
    pub fn mount_paks(pak_paths: &[PathBuf]) -> Result<Self, String> {
        Self::mount_sources(pak_paths, None)
    }

    /// Deterministically mount all `.pak` archives inside `pak_dir` (`core.pak`, then
    /// `ep01.pak`..`ep06.pak`, then any remaining `.pak` files sorted lexicographically).
    ///
    /// # Errors
    /// Returns an error if `pak_dir` does not exist, contains no `.pak` archives, or any
    /// archive fails validation.
    pub fn mount_pak_dir(pak_dir: &Path) -> Result<Self, String> {
        Self::mount_sources(&[], Some(pak_dir))
    }

    /// Mount `.pak` archives from an optional directory (`pak_dir`, loaded first in canonical
    /// `core.pak` -> `ep01.pak`..`ep06.pak` order) plus any explicit override `pak_paths`.
    ///
    /// # Errors
    /// Returns an error if no `.pak` archives are mounted, an archive fails verification, or
    /// staging fails.
    pub fn mount_sources(pak_paths: &[PathBuf], pak_dir: Option<&Path>) -> Result<Self, String> {
        let mut vfs = AssetVfs::new();
        if let Some(dir) = pak_dir {
            vfs.mount_pak_dir(dir)
                .map_err(|err| format!("failed to mount pak directory {}: {err}", dir.display()))?;
        }
        for path in pak_paths {
            vfs.mount_pak(path)
                .map_err(|err| format!("failed to mount pak {}: {err}", path.display()))?;
        }
        if vfs.mounted_paks().is_empty() {
            return Err("no .pak archives were mounted".to_owned());
        }
        Self::from_vfs(vfs)
    }

    fn from_vfs(mut vfs: AssetVfs) -> Result<Self, String> {
        let staging = vfs
            .materialize_to_temp_dir()
            .map_err(|err| format!("failed to hydrate mounted .pak assets: {err}"))?;
        // Ensure `<staging>/.ferrix` exists so project-root resolution anchors inside staging.
        fs::create_dir_all(staging.path().join(".ferrix")).map_err(|err| {
            format!(
                "failed to prepare staged .ferrix directory in {}: {err}",
                staging.path().display()
            )
        })?;
        Ok(Self { vfs, staging })
    }

    /// Private runtime staging root containing the hydrated project tree (deleted on drop).
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        self.staging.path()
    }

    /// Borrow the underlying [`AssetVfs`].
    #[must_use]
    pub const fn vfs(&self) -> &AssetVfs {
        &self.vfs
    }

    /// Mutably borrow the underlying [`AssetVfs`] for direct O(1) `.pak` reads.
    pub fn vfs_mut(&mut self) -> &mut AssetVfs {
        &mut self.vfs
    }

    /// Mounted `.pak` archive paths in mount order (lowest to highest priority).
    #[must_use]
    pub fn mounted_paks(&self) -> &[PathBuf] {
        self.vfs.mounted_paks()
    }

    /// Sorted list of all logical asset paths available inside the mounted `.pak` archives.
    #[must_use]
    pub fn list_paths(&self) -> Vec<String> {
        self.vfs.list_paths()
    }

    /// Returns `true` when `rel_path` exists in the mounted `.pak` archives.
    #[must_use]
    pub fn exists(&self, rel_path: &str) -> bool {
        self.vfs.exists(rel_path)
    }

    /// Read raw asset bytes directly from the mounted `.pak` archives via [`AssetVfs`].
    ///
    /// # Errors
    /// Returns an error if `rel_path` is invalid, missing, or fails SHA-256 verification.
    pub fn read_bytes(&mut self, rel_path: &str) -> Result<Vec<u8>, String> {
        self.vfs
            .read_bytes(rel_path)
            .map_err(|err| format!("failed to read {rel_path:?} from .pak: {err}"))
    }

    /// Read UTF-8 text directly from the mounted `.pak` archives via [`AssetVfs`].
    ///
    /// # Errors
    /// Returns an error if `rel_path` is invalid, missing, or not valid UTF-8.
    pub fn read_to_string(&mut self, rel_path: &str) -> Result<String, String> {
        self.vfs
            .read_to_string(rel_path)
            .map_err(|err| format!("failed to read text {rel_path:?} from .pak: {err}"))
    }

    /// Read and decode a cooked KTX2 texture asset directly from the mounted `.pak` archives.
    ///
    /// # Errors
    /// Returns an error if the asset is missing or fails KTX2/Zstd decoding.
    pub fn decode_texture(&mut self, rel_path: &str) -> Result<DecodedTexture, String> {
        let bytes = self.read_bytes(rel_path)?;
        decode_cooked_ktx2(&bytes)
            .map_err(|err| format!("failed to decode KTX2 texture {rel_path:?}: {err}"))
    }

    /// Read and decode a cooked Ogg/Opus audio asset directly from the mounted `.pak` archives.
    ///
    /// # Errors
    /// Returns an error if the asset is missing or fails Opus/Zstd decoding.
    pub fn decode_audio(&mut self, rel_path: &str) -> Result<DecodedAudio, String> {
        let bytes = self.read_bytes(rel_path)?;
        decode_cooked_opus(&bytes)
            .map_err(|err| format!("failed to decode Opus audio {rel_path:?}: {err}"))
    }

    /// Resolve the default entry scene relative path from the mounted `.pak` archives.
    ///
    /// Search order: `scenes/main.ron`, `.ferrix/sandbox.ron`, then the first non-override
    /// `scenes/*.ron` entry in sorted path order.
    ///
    /// # Errors
    /// Returns an error if no `.ron` scene is present in any mounted `.pak`.
    pub fn resolve_default_scene_rel(&self) -> Result<String, String> {
        for candidate in ["scenes/main.ron", ".ferrix/sandbox.ron"] {
            if self.vfs.exists(candidate) {
                return Ok(candidate.to_owned());
            }
        }
        for path in self.vfs.list_paths() {
            if path.starts_with("scenes/") && is_scene_ron_entry(&path) {
                return Ok(path);
            }
        }
        Err("no scene .ron entry found in mounted .pak archives".to_owned())
    }

    /// Validate that `scene_rel` exists in the mounted `.pak` archives and return its
    /// hydrated path inside the private staging directory.
    ///
    /// # Errors
    /// Returns an error if `scene_rel` is invalid or absent from the mounted `.pak` archives.
    pub fn resolve_scene_path(&self, scene_rel: &str) -> Result<PathBuf, String> {
        let normalized = normalize_vfs_path(scene_rel)
            .map_err(|err| format!("invalid scene path {scene_rel:?}: {err}"))?;
        if !self.vfs.exists(&normalized) {
            let available: Vec<String> = self
                .vfs
                .list_paths()
                .into_iter()
                .filter(|p| is_scene_ron_entry(p))
                .collect();
            return Err(format!(
                "scene {normalized:?} not found in mounted .pak archives (available scenes: {available:?})"
            ));
        }
        Ok(self.staging.path().join(normalized))
    }

    /// Read the `.ron` scene text for `scene_rel` directly from [`AssetVfs`].
    ///
    /// # Errors
    /// Returns an error if the scene is absent or unreadable.
    pub fn load_scene_ron(&mut self, scene_rel: &str) -> Result<String, String> {
        self.read_to_string(scene_rel)
    }

    /// Read the sibling `.overrides.ron` sidecar text for `scene_rel` directly from [`AssetVfs`],
    /// returning `Ok(None)` when no sidecar is packed.
    ///
    /// # Errors
    /// Returns an error if the path is invalid or an existing sidecar is not valid UTF-8.
    pub fn load_overrides_ron(&mut self, scene_rel: &str) -> Result<Option<String>, String> {
        let normalized = normalize_vfs_path(scene_rel)
            .map_err(|err| format!("invalid scene path {scene_rel:?}: {err}"))?;
        let sidecar = ferrix_scene::overrides::overrides_path_for_scene(Path::new(&normalized));
        let sidecar_rel = sidecar.to_string_lossy().replace('\\', "/");
        if !self.vfs.exists(&sidecar_rel) {
            return Ok(None);
        }
        self.read_to_string(&sidecar_rel).map(Some)
    }

    /// Hydrated path to `.ferrix/hud.ron` when packed inside the mounted `.pak` archives.
    #[must_use]
    pub fn hud_path(&self) -> Option<PathBuf> {
        self.vfs
            .exists(".ferrix/hud.ron")
            .then(|| self.staging.path().join(".ferrix/hud.ron"))
    }

    /// Read `.ferrix/hud.ron` directly from [`AssetVfs`], returning `Ok(None)` if absent.
    ///
    /// # Errors
    /// Returns an error if `.ferrix/hud.ron` exists in a `.pak` but cannot be read as UTF-8.
    pub fn load_hud_ron(&mut self) -> Result<Option<String>, String> {
        if !self.vfs.exists(".ferrix/hud.ron") {
            return Ok(None);
        }
        self.read_to_string(".ferrix/hud.ron").map(Some)
    }
}

fn is_scene_ron_entry(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    Path::new(&lower)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ron"))
        && !lower.ends_with(".overrides.ron")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_storage::{CookTarget, PakBuilder, cook_audio_opus, cook_texture_ktx2};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ferrix_pak_mount_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pak_mounted_project_reads_scenes_overrides_hud_and_decodes_cooked_media() {
        let dir = temp_dir("media");
        let pak_path = dir.join("core.pak");

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&32u32.to_be_bytes());
        png.extend_from_slice(&16u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let ktx2 = cook_texture_ktx2(&png, CookTarget::MacOs).unwrap();
        let opus = cook_audio_opus(b"raw-audio-stem", 96).unwrap();

        let mut builder = PakBuilder::new("core");
        builder
            .add_bytes(
                "scenes/intro.ron",
                "core",
                "all",
                b"(version: 1, kind: Scene, entities: [])\n",
            )
            .unwrap()
            .add_bytes(
                "scenes/intro.overrides.ron",
                "core",
                "all",
                b"(version: 1)\n",
            )
            .unwrap()
            .add_bytes(".ferrix/hud.ron", "core", "all", b"(root: (id: \"h\"))")
            .unwrap()
            .add_bytes("assets/textures/wall.ktx2", "core", "all", &ktx2)
            .unwrap()
            .add_bytes("assets/audio/wind.opus", "core", "all", &opus)
            .unwrap();
        builder.write_to(&pak_path).unwrap();

        let mut mounted = PakMountedProject::mount_pak_dir(&dir).unwrap();
        assert_eq!(
            mounted.resolve_default_scene_rel().unwrap(),
            "scenes/intro.ron"
        );
        assert!(
            mounted
                .load_scene_ron("./scenes/intro.ron")
                .unwrap()
                .contains("Scene")
        );
        assert!(
            mounted
                .load_overrides_ron("scenes/intro.ron")
                .unwrap()
                .is_some()
        );
        assert!(mounted.hud_path().is_some_and(|p| p.is_file()));
        assert!(mounted.load_hud_ron().unwrap().is_some());

        let tex = mounted.decode_texture("assets/textures/wall.ktx2").unwrap();
        assert_eq!(tex.width, 32);
        assert_eq!(tex.height, 16);
        assert_eq!(tex.format, "BC7");
        assert_eq!(tex.payload, png);

        let aud = mounted.decode_audio("assets/audio/wind.opus").unwrap();
        assert_eq!(aud.bitrate_kbps, 96);
        assert_eq!(aud.payload, b"raw-audio-stem");

        let staged_root = mounted.root_dir().to_path_buf();
        drop(mounted);
        assert!(!staged_root.exists());
        let _ = fs::remove_dir_all(dir);
    }
}

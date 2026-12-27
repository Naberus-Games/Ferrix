//! Seekable, Zstd-compressed `.pak` episodic asset archive builder and reader
//! (`core.pak`, `ep01.pak`–`ep06.pak`).
//!
//! Layout (`PAK_VERSION = 1`):
//! - `[0..4]`   magic `b"FRXP"`
//! - `[4..8]`   version `u32` LE (`1`)
//! - `[8..16]`  `index_offset` `u64` LE
//! - `[16..24]` `index_compressed_len` `u64` LE
//! - `[24..32]` `index_uncompressed_len` `u64` LE
//! - `[32..index_offset]` concatenated per-entry Zstd frames in sorted path order
//! - `[index_offset..]` Zstd-compressed canonical RON [`PakIndex`]

use crate::lock::{StorageError, sha256_hex, validate_portable_rel_path};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// 4-byte `.pak` container magic identifier.
pub const PAK_MAGIC: &[u8; 4] = b"FRXP";
/// Current `.pak` container format version.
pub const PAK_VERSION: u32 = 1;

const HEADER_BYTES: u64 = 32;
const ZSTD_LEVEL: i32 = 3;
const MAX_INDEX_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRY_UNCOMPRESSED_BYTES: usize = 512 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Metadata for a single compressed entry inside a `.pak` archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PakEntry {
    pub path: String,
    pub pack: String,
    pub quality_tier: String,
    pub offset: u64,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub sha256: String,
}

/// Seekable footer index stored at the end of every `.pak` archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PakIndex {
    pub version: u32,
    pub pack_id: String,
    pub target: Option<String>,
    pub demo_mode: bool,
    pub entries: BTreeMap<String, PakEntry>,
}

/// Deterministic summary returned by [`PakBuilder::write_to`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PakWriteReport {
    pub pack_id: String,
    pub output_path: String,
    pub entry_count: usize,
    pub total_uncompressed_bytes: u64,
    pub total_compressed_bytes: u64,
    pub archive_bytes: u64,
    pub archive_sha256: String,
}

/// Returns `true` if `pack` identifies a post-demo episodic pack (`ep02`..=`ep06`).
#[must_use]
pub fn is_post_demo_episode(pack: &str) -> bool {
    matches!(
        pack.trim().to_ascii_lowercase().as_str(),
        "ep02" | "ep03" | "ep04" | "ep05" | "ep06"
    )
}

/// Inspect a relative asset path for post-demo episode path tokens (`ep02`..=`ep06`)
/// bounded by path separators or `_` / `-` / `.` delimiters.
#[must_use]
pub fn path_contains_spoiler_episode(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    for segment in lower.split(['/', '\\', '_', '-', '.']) {
        match segment {
            "ep02" => return Some("ep02"),
            "ep03" => return Some("ep03"),
            "ep04" => return Some("ep04"),
            "ep05" => return Some("ep05"),
            "ep06" => return Some("ep06"),
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone)]
struct StagedEntry {
    pack: String,
    quality_tier: String,
    bytes: Vec<u8>,
}

/// Deterministic builder for seekable, Zstd-compressed `.pak` archives with
/// portability, raw-`.blend`, and Demo spoiler-leak guards.
#[derive(Debug, Clone)]
pub struct PakBuilder {
    pack_id: String,
    target: Option<String>,
    demo_mode: bool,
    entries: BTreeMap<String, StagedEntry>,
}

impl PakBuilder {
    /// Start building a `.pak` archive for `pack_id` (e.g. `"core"`, `"ep01"`, `"ep02"`).
    #[must_use]
    pub fn new(pack_id: impl Into<String>) -> Self {
        Self {
            pack_id: pack_id.into().trim().to_ascii_lowercase(),
            target: None,
            demo_mode: false,
            entries: BTreeMap::new(),
        }
    }

    /// Enable or disable Demo spoiler-leak guarding (rejects `ep02`..=`ep06` entries).
    #[must_use]
    pub const fn with_demo_guard(mut self, demo_mode: bool) -> Self {
        self.demo_mode = demo_mode;
        self
    }

    /// Attach an optional cook target slug (e.g. `Some("windows-rt".into())`).
    #[must_use]
    pub fn with_target(mut self, target: Option<String>) -> Self {
        self.target = target;
        self
    }

    /// Number of staged entries currently queued for writing.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries have been staged yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Stage raw asset `bytes` under logical relative `path` after enforcing portability,
    /// raw-`.blend` exclusion, and Demo/`core`/`ep01` spoiler-leak guards.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidPath`], [`StorageError::ForbiddenAsset`], or
    /// [`StorageError::SpoilerLeak`] if any guard fails.
    pub fn add_bytes(
        &mut self,
        path: impl Into<String>,
        pack: impl Into<String>,
        quality_tier: impl Into<String>,
        bytes: &[u8],
    ) -> Result<&mut Self, StorageError> {
        let path = path.into();
        validate_portable_rel_path(&path)?;
        reject_raw_blend(&path)?;

        let normalized_pack = pack.into().trim().to_ascii_lowercase();
        let normalized_tier = quality_tier.into().trim().to_ascii_lowercase();

        let enforce_spoiler_guard =
            self.demo_mode || matches!(self.pack_id.as_str(), "core" | "ep01");
        if enforce_spoiler_guard {
            if is_post_demo_episode(&normalized_pack) {
                return Err(StorageError::SpoilerLeak {
                    pack_id: self.pack_id.clone(),
                    asset_path: path,
                    asset_pack: normalized_pack,
                });
            }
            if let Some(leaked_ep) = path_contains_spoiler_episode(&path) {
                return Err(StorageError::SpoilerLeak {
                    pack_id: self.pack_id.clone(),
                    asset_path: path,
                    asset_pack: leaked_ep.to_owned(),
                });
            }
        }

        self.entries.insert(
            path,
            StagedEntry {
                pack: normalized_pack,
                quality_tier: normalized_tier,
                bytes: bytes.to_vec(),
            },
        );
        Ok(self)
    }

    /// Read a file from `disk_path` and stage it under `rel_path`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if reading the file or any archive guard fails.
    pub fn add_file(
        &mut self,
        rel_path: impl Into<String>,
        disk_path: &Path,
        pack: impl Into<String>,
        quality_tier: impl Into<String>,
    ) -> Result<&mut Self, StorageError> {
        let bytes = fs::read(disk_path)?;
        self.add_bytes(rel_path, pack, quality_tier, &bytes)
    }

    /// Atomically write the seekable `.pak` archive to `output_path`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if validation, compression, serialization, or file I/O fails.
    pub fn write_to(&self, output_path: &Path) -> Result<PakWriteReport, StorageError> {
        if self.pack_id.is_empty() {
            return Err(StorageError::InvalidStream(
                "pak pack_id must not be empty".to_owned(),
            ));
        }
        if self.demo_mode && is_post_demo_episode(&self.pack_id) {
            return Err(StorageError::SpoilerLeak {
                pack_id: self.pack_id.clone(),
                asset_path: output_path.display().to_string(),
                asset_pack: self.pack_id.clone(),
            });
        }

        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let mut buffer = vec![
            0u8;
            usize::try_from(HEADER_BYTES).map_err(|_| {
                StorageError::InvalidStream("header size overflow".into())
            })?
        ];

        let mut index_entries = BTreeMap::new();
        let mut total_uncompressed_bytes = 0u64;
        let mut total_compressed_bytes = 0u64;

        for (path, staged) in &self.entries {
            let offset = buffer.len() as u64;
            let uncompressed_size = staged.bytes.len() as u64;
            let sha256 = sha256_hex(&staged.bytes);
            let compressed = zstd::bulk::compress(&staged.bytes, ZSTD_LEVEL)?;
            let compressed_size = compressed.len() as u64;
            buffer.extend_from_slice(&compressed);

            total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(uncompressed_size);
            total_compressed_bytes = total_compressed_bytes.saturating_add(compressed_size);

            index_entries.insert(
                path.clone(),
                PakEntry {
                    path: path.clone(),
                    pack: staged.pack.clone(),
                    quality_tier: staged.quality_tier.clone(),
                    offset,
                    compressed_size,
                    uncompressed_size,
                    sha256,
                },
            );
        }

        let index = PakIndex {
            version: PAK_VERSION,
            pack_id: self.pack_id.clone(),
            target: self.target.clone(),
            demo_mode: self.demo_mode,
            entries: index_entries,
        };

        let ron_config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut index_ron = ron::ser::to_string_pretty(&index, ron_config)?;
        index_ron.push('\n');
        let index_uncompressed_len = index_ron.len() as u64;
        let index_compressed = zstd::bulk::compress(index_ron.as_bytes(), ZSTD_LEVEL)?;
        let index_compressed_len = index_compressed.len() as u64;
        let index_offset = buffer.len() as u64;
        buffer.extend_from_slice(&index_compressed);

        // Patch 32-byte header at offset 0.
        buffer[0..4].copy_from_slice(PAK_MAGIC);
        buffer[4..8].copy_from_slice(&PAK_VERSION.to_le_bytes());
        buffer[8..16].copy_from_slice(&index_offset.to_le_bytes());
        buffer[16..24].copy_from_slice(&index_compressed_len.to_le_bytes());
        buffer[24..32].copy_from_slice(&index_uncompressed_len.to_le_bytes());

        let archive_sha256 = sha256_hex(&buffer);
        let archive_bytes = buffer.len() as u64;

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            "{}.{}.{seq}.tmp",
            output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archive.pak"),
            std::process::id()
        );
        let tmp_path = output_path.with_file_name(tmp_name);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&buffer)?;
            file.flush()?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, output_path)?;

        Ok(PakWriteReport {
            pack_id: self.pack_id.clone(),
            output_path: output_path.display().to_string(),
            entry_count: index.entries.len(),
            total_uncompressed_bytes,
            total_compressed_bytes,
            archive_bytes,
            archive_sha256,
        })
    }
}

/// Seekable reader for `.pak` archives supporting O(1) entry random access and full verification.
#[derive(Debug)]
pub struct PakReader {
    file: File,
    index: PakIndex,
}

impl PakReader {
    /// Open `path`, validate the `.pak` header, and load its [`PakIndex`] footer.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the file cannot be read or the container is corrupt.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len < HEADER_BYTES {
            return Err(StorageError::InvalidStream(
                "pak archive truncated before header".to_owned(),
            ));
        }

        let mut header = [0u8; 32];
        file.read_exact(&mut header)?;
        if &header[0..4] != PAK_MAGIC {
            return Err(StorageError::InvalidStream(
                "invalid pak magic header".to_owned(),
            ));
        }
        let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if version != PAK_VERSION {
            return Err(StorageError::InvalidStream(format!(
                "unsupported pak version {version}"
            )));
        }

        let index_offset = u64::from_le_bytes([
            header[8], header[9], header[10], header[11], header[12], header[13], header[14],
            header[15],
        ]);
        let index_compressed_len = u64::from_le_bytes([
            header[16], header[17], header[18], header[19], header[20], header[21], header[22],
            header[23],
        ]);
        let index_uncompressed_len = u64::from_le_bytes([
            header[24], header[25], header[26], header[27], header[28], header[29], header[30],
            header[31],
        ]);

        let index_end = index_offset
            .checked_add(index_compressed_len)
            .ok_or_else(|| StorageError::InvalidStream("pak index offset overflow".into()))?;
        if index_offset < HEADER_BYTES || index_end > file_len {
            return Err(StorageError::InvalidStream(
                "pak index bounds exceed archive size".to_owned(),
            ));
        }
        let expected_index_len = usize::try_from(index_uncompressed_len)
            .map_err(|_| StorageError::InvalidStream("pak index length overflow".into()))?;
        if expected_index_len > MAX_INDEX_UNCOMPRESSED_BYTES {
            return Err(StorageError::InvalidStream(
                "pak index exceeds maximum allowed size".to_owned(),
            ));
        }

        let compressed_len_usize = usize::try_from(index_compressed_len)
            .map_err(|_| StorageError::InvalidStream("pak compressed index overflow".into()))?;
        file.seek(SeekFrom::Start(index_offset))?;
        let mut index_compressed = vec![0u8; compressed_len_usize];
        file.read_exact(&mut index_compressed)?;

        let index_raw = zstd::bulk::decompress(&index_compressed, expected_index_len)?;
        let index_str = std::str::from_utf8(&index_raw)
            .map_err(|e| StorageError::InvalidStream(format!("pak index is not UTF-8: {e}")))?;
        let index: PakIndex = ron::from_str(index_str)?;
        if index.version != PAK_VERSION {
            return Err(StorageError::InvalidStream(format!(
                "pak index version {} does not match header {}",
                index.version, PAK_VERSION
            )));
        }

        for (key, entry) in &index.entries {
            if key != &entry.path {
                return Err(StorageError::InvalidStream(format!(
                    "pak index key {key:?} mismatches entry path {:?}",
                    entry.path
                )));
            }
            let entry_end = entry
                .offset
                .checked_add(entry.compressed_size)
                .ok_or_else(|| StorageError::InvalidStream("pak entry range overflow".into()))?;
            if entry.offset < HEADER_BYTES || entry_end > index_offset {
                return Err(StorageError::InvalidStream(format!(
                    "pak entry {:?} falls outside data section",
                    entry.path
                )));
            }
        }

        Ok(Self { file, index })
    }

    /// Borrow the loaded [`PakIndex`].
    #[must_use]
    pub const fn index(&self) -> &PakIndex {
        &self.index
    }

    /// Seek directly to `path` in O(1), decompress its payload, and verify its SHA-256 digest.
    ///
    /// # Errors
    /// Returns [`StorageError::MissingAsset`] if absent, [`StorageError::ChecksumMismatch`] if
    /// corrupted, or [`StorageError::Io`] / [`StorageError::InvalidStream`] on decode failure.
    pub fn read_entry(&mut self, path: &str) -> Result<Vec<u8>, StorageError> {
        let Some(entry) = self.index.entries.get(path) else {
            return Err(StorageError::MissingAsset(path.to_owned()));
        };
        let compressed_len = usize::try_from(entry.compressed_size)
            .map_err(|_| StorageError::InvalidStream("entry compressed size overflow".into()))?;
        let uncompressed_len = usize::try_from(entry.uncompressed_size)
            .map_err(|_| StorageError::InvalidStream("entry uncompressed size overflow".into()))?;
        if uncompressed_len > MAX_ENTRY_UNCOMPRESSED_BYTES {
            return Err(StorageError::InvalidStream(format!(
                "entry {path:?} exceeds maximum uncompressed limit"
            )));
        }

        self.file.seek(SeekFrom::Start(entry.offset))?;
        let mut compressed = vec![0u8; compressed_len];
        self.file.read_exact(&mut compressed)?;

        let decompressed = zstd::bulk::decompress(&compressed, uncompressed_len)?;
        if decompressed.len() != uncompressed_len {
            return Err(StorageError::InvalidStream(format!(
                "entry {path:?} decompressed length {} != expected {uncompressed_len}",
                decompressed.len()
            )));
        }

        let actual = sha256_hex(&decompressed);
        if actual != entry.sha256 {
            return Err(StorageError::ChecksumMismatch {
                path: path.to_owned(),
                expected: entry.sha256.clone(),
                actual,
            });
        }
        Ok(decompressed)
    }

    /// Verify every entry in the archive by decompressing and checking its SHA-256 digest.
    /// Returns the number of verified entries.
    ///
    /// # Errors
    /// Returns [`StorageError`] on the first corrupt or unreadable entry.
    pub fn verify_all(&mut self) -> Result<usize, StorageError> {
        let paths: Vec<String> = self.index.entries.keys().cloned().collect();
        for path in &paths {
            let _ = self.read_entry(path)?;
        }
        Ok(paths.len())
    }
}

fn reject_raw_blend(path: &str) -> Result<(), StorageError> {
    if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if lower == "blend" || lower.starts_with("blend") {
            return Err(StorageError::ForbiddenAsset(path.to_owned()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("ferrix_pak_{tag}_{}_{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pak_roundtrip_o1_seek_verify_and_determinism() {
        let tmp = TempDir::new("roundtrip");
        let pak_a = tmp.path().join("ep01_a.pak");
        let pak_b = tmp.path().join("ep01_b.pak");

        let mut builder = PakBuilder::new("ep01")
            .with_demo_guard(true)
            .with_target(Some("windows-rt".into()));
        let scene_bytes = b"(version: 1, kind: Scene, entities: [])\n";
        let mesh_bytes = vec![0xABu8; 4096];
        let audio_bytes = b"OggS\x00OpusHead-mock-stream-bytes";

        builder
            .add_bytes("scenes/wilson_barn.ron", "ep01", "all", scene_bytes)
            .unwrap()
            .add_bytes("assets/meshes/barn.glb", "ep01", "all", &mesh_bytes)
            .unwrap()
            .add_bytes("assets/audio/wind.opus", "core", "all", audio_bytes)
            .unwrap();
        assert_eq!(builder.len(), 3);

        let report_a = builder.write_to(&pak_a).unwrap();
        let report_b = builder.write_to(&pak_b).unwrap();
        assert_eq!(report_a.entry_count, 3);
        assert_eq!(report_a.archive_sha256, report_b.archive_sha256);
        assert_eq!(fs::read(&pak_a).unwrap(), fs::read(&pak_b).unwrap());

        let mut reader = PakReader::open(&pak_a).unwrap();
        assert_eq!(reader.index().version, PAK_VERSION);
        assert_eq!(reader.index().pack_id, "ep01");
        assert_eq!(reader.index().target.as_deref(), Some("windows-rt"));
        assert!(reader.index().demo_mode);

        // Random O(1) out-of-order seek reads.
        assert_eq!(
            reader.read_entry("scenes/wilson_barn.ron").unwrap(),
            scene_bytes
        );
        assert_eq!(
            reader.read_entry("assets/audio/wind.opus").unwrap(),
            audio_bytes
        );
        assert_eq!(
            reader.read_entry("assets/meshes/barn.glb").unwrap(),
            mesh_bytes
        );
        assert!(matches!(
            reader.read_entry("assets/missing.glb"),
            Err(StorageError::MissingAsset(_))
        ));
        assert_eq!(reader.verify_all().unwrap(), 3);
    }

    #[test]
    fn pak_guards_reject_blend_uppercase_and_demo_spoilers() {
        let mut core = PakBuilder::new("core").with_demo_guard(true);

        // Raw .blend files are always forbidden.
        assert!(matches!(
            core.add_bytes("assets/barn.blend", "core", "all", b"BLENDER"),
            Err(StorageError::ForbiddenAsset(_))
        ));
        assert!(matches!(
            core.add_bytes("assets/barn.blend1", "core", "all", b"BLENDER"),
            Err(StorageError::ForbiddenAsset(_))
        ));

        // Uppercase or spaced paths are rejected by portability guard.
        assert!(matches!(
            core.add_bytes("Assets/Barn.glb", "core", "all", b"glb"),
            Err(StorageError::InvalidPath(_))
        ));
        assert!(matches!(
            core.add_bytes("assets/barn wall.glb", "core", "all", b"glb"),
            Err(StorageError::InvalidPath(_))
        ));

        // Spoiler-leak guard refuses ep02..ep06 tags or path tokens in demo / core / ep01 packs.
        for ep in ["ep02", "ep03", "ep04", "ep05", "ep06"] {
            assert!(matches!(
                core.add_bytes("assets/shared.glb", ep, "all", b"x"),
                Err(StorageError::SpoilerLeak { .. })
            ));
            let ep_path = format!("scenes/{ep}_reveal.ron");
            assert!(matches!(
                core.add_bytes(&ep_path, "core", "all", b"x"),
                Err(StorageError::SpoilerLeak { .. })
            ));
        }

        // Even with demo_mode=false, core and ep01 packs never allow ep02..ep06 leaks.
        let mut ep01 = PakBuilder::new("ep01").with_demo_guard(false);
        assert!(matches!(
            ep01.add_bytes("assets/ep03/entity.glb", "ep01", "all", b"x"),
            Err(StorageError::SpoilerLeak { .. })
        ));

        // Full-game ep02 pack cleanly accepts ep02 assets when demo_mode=false.
        let mut ep02 = PakBuilder::new("ep02").with_demo_guard(false);
        ep02.add_bytes("scenes/ep02_bridge.ron", "ep02", "all", b"scene")
            .unwrap();
        assert_eq!(ep02.len(), 1);
    }

    #[test]
    fn pak_reader_detects_corrupted_entry_payload() {
        let tmp = TempDir::new("corrupt");
        let pak_path = tmp.path().join("core.pak");

        let mut builder = PakBuilder::new("core");
        builder
            .add_bytes(
                "assets/data.bin",
                "core",
                "all",
                b"deterministic payload bytes",
            )
            .unwrap();
        builder.write_to(&pak_path).unwrap();

        // Flip a byte inside the compressed payload region (offset 32..).
        let mut raw = fs::read(&pak_path).unwrap();
        let entry_offset = usize::try_from(
            PakReader::open(&pak_path).unwrap().index().entries["assets/data.bin"].offset,
        )
        .unwrap();
        raw[entry_offset] ^= 0xFF;
        fs::write(&pak_path, &raw).unwrap();

        let mut reader = PakReader::open(&pak_path).unwrap();
        assert!(reader.read_entry("assets/data.bin").is_err());
    }
}

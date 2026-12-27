//! Sub-10 GB asset compression, deterministic `assets.lock`, SHA-256 hardlink
//! deduplication cache, target-aware incremental cooking (KTX2/Opus), and
//! seekable Zstd `.pak` episodic depots for Ferrix.
//!
//! All codecs and storage routines are headless, platform-portable, Rust 1.87+
//! compatible, and forbid `unsafe` code.

pub mod animation;
pub mod cache;
pub mod cook_cache;
pub mod geometry;
pub mod lock;
pub mod pak;
pub mod vfs;

pub use animation::{
    PackedAnimClip, QuatKeyframe, Vec3Keyframe, decode_smallest_three, encode_smallest_three,
    pack_clip, reduce_quat_track, reduce_vec3_track, unpack_clip,
};
pub use cache::{AssetCache, MaterializeMode, PullReport};
pub use cook_cache::{
    COOK_CACHE_DIR, COOK_MANIFEST_REL, COOK_OBJECTS_SUBDIR, CookDecision, CookEntry, CookGraph,
    CookInputKind, CookInvalidationReason, CookItemReport, CookManifest, CookNode, CookOptions,
    CookPlan, CookPlanItem, CookPlanner, CookReport, CookTarget, CookedKtx2Info, CookedOpusInfo,
    DEFAULT_COOK_RECIPE_VERSION, DEFAULT_OPUS_BITRATE_KBPS, DecodedAudio, DecodedTexture,
    KTX2_MAGIC, OGG_MAGIC, OPUS_HEAD_MAGIC, OPUS_TAGS_MAGIC, cook_audio_opus, cook_texture_ktx2,
    cook_texture_ktx2_rgba8, decode_cooked_ktx2, decode_cooked_opus, inspect_cooked_ktx2,
    inspect_cooked_opus, is_rt_only_path, run_incremental_cook,
};
pub use geometry::{
    PackedCluster, decode_octahedral_normal, encode_octahedral_normal, pack_cluster, unpack_cluster,
};
pub use lock::{
    AssetEntry, AssetFormat, AssetLock, StorageError, sha256_hex, validate_portable_rel_path,
};
pub use pak::{
    PAK_MAGIC, PAK_VERSION, PakBuilder, PakEntry, PakIndex, PakReader, PakWriteReport,
    is_post_demo_episode, path_contains_spoiler_episode,
};
pub use vfs::{AssetVfs, VfsSource, VfsStagingDir, normalize_vfs_path};

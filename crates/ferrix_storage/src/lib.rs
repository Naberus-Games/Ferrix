//! Sub-10 GB asset compression, deterministic `assets.lock`, and SHA-256 hardlink
//! deduplication cache for Ferrix.
//!
//! All codecs and storage routines are headless, platform-portable, Rust 1.87+
//! compatible, and forbid `unsafe` code.

pub mod animation;
pub mod cache;
pub mod geometry;
pub mod lock;

pub use animation::{
    PackedAnimClip, QuatKeyframe, Vec3Keyframe, decode_smallest_three, encode_smallest_three,
    pack_clip, reduce_quat_track, reduce_vec3_track, unpack_clip,
};
pub use cache::{AssetCache, MaterializeMode, PullReport};
pub use geometry::{
    PackedCluster, decode_octahedral_normal, encode_octahedral_normal, pack_cluster, unpack_cluster,
};
pub use lock::{AssetEntry, AssetFormat, AssetLock, StorageError, sha256_hex};

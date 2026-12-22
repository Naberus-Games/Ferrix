//! Deterministic chunked world streaming and LOD cell management.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Integer world cell coordinate in chunk space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChunkCoord {
    pub cx: i32,
    pub cz: i32,
}

/// Streaming update produced by [`WorldStreamer::update`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamDelta {
    pub load: Vec<(ChunkCoord, u8)>,
    pub update_lod: Vec<(ChunkCoord, u8)>,
    pub unload: Vec<ChunkCoord>,
}

/// Configuration for distance-based chunk streaming and LOD rings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamConfig {
    /// Side length of one square chunk in meters.
    pub chunk_size: f32,
    /// Load radius in chunks (Chebyshev ring).
    pub load_radius: i32,
    /// Distance (in chunks) for highest detail (`lod = 0`).
    pub lod0_radius: i32,
    /// Distance (in chunks) for medium detail (`lod = 1`); farther chunks use `lod = 2`.
    pub lod1_radius: i32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            chunk_size: 32.0,
            load_radius: 3,
            lod0_radius: 1,
            lod1_radius: 2,
        }
    }
}

/// Tracks active streamed world chunks and their current LOD levels.
#[derive(Clone, Debug)]
pub struct WorldStreamer {
    config: StreamConfig,
    loaded: BTreeMap<ChunkCoord, u8>,
}

impl WorldStreamer {
    /// Create a new streamer with `config`.
    #[must_use]
    pub fn new(config: StreamConfig) -> Self {
        Self {
            config,
            loaded: BTreeMap::new(),
        }
    }

    /// Return the chunk coordinate containing world position `(x, z)`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn world_to_chunk(&self, x: f32, z: f32) -> ChunkCoord {
        let size = self.config.chunk_size.max(1.0);
        ChunkCoord {
            cx: (x / size).floor() as i32,
            cz: (z / size).floor() as i32,
        }
    }

    /// Currently loaded chunks and their LOD levels (`0` = full detail).
    #[must_use]
    pub fn loaded(&self) -> &BTreeMap<ChunkCoord, u8> {
        &self.loaded
    }

    /// Recompute active chunks and LODs around viewer `(x, z)`, returning the exact delta.
    pub fn update(&mut self, viewer_x: f32, viewer_z: f32) -> StreamDelta {
        let center = self.world_to_chunk(viewer_x, viewer_z);
        let r = self.config.load_radius.clamp(0, 16);
        let mut desired = BTreeMap::new();
        for dz in -r..=r {
            for dx in -r..=r {
                let coord = ChunkCoord {
                    cx: center.cx + dx,
                    cz: center.cz + dz,
                };
                let cheb = dx.abs().max(dz.abs());
                let lod = if cheb <= self.config.lod0_radius {
                    0
                } else if cheb <= self.config.lod1_radius {
                    1
                } else {
                    2
                };
                desired.insert(coord, lod);
            }
        }

        let mut delta = StreamDelta::default();
        for (&coord, &lod) in &desired {
            match self.loaded.get(&coord).copied() {
                None => delta.load.push((coord, lod)),
                Some(old) if old != lod => delta.update_lod.push((coord, lod)),
                Some(_) => {}
            }
        }
        for &coord in self.loaded.keys() {
            if !desired.contains_key(&coord) {
                delta.unload.push(coord);
            }
        }
        self.loaded = desired;
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamer_loads_updates_lod_and_unloads_deterministically() {
        let mut s = WorldStreamer::new(StreamConfig {
            chunk_size: 16.0,
            load_radius: 1,
            lod0_radius: 0,
            lod1_radius: 1,
        });
        let d1 = s.update(0.0, 0.0);
        assert_eq!(d1.load.len(), 9);
        assert_eq!(s.loaded()[&ChunkCoord { cx: 0, cz: 0 }], 0);
        assert_eq!(s.loaded()[&ChunkCoord { cx: 1, cz: 0 }], 1);

        let d2 = s.update(18.0, 0.0);
        assert_eq!(d2.load.len(), 3);
        assert_eq!(d2.unload.len(), 3);
        assert_ne!(d2.update_lod.len(), 0);
        assert_eq!(s.loaded()[&ChunkCoord { cx: 1, cz: 0 }], 0);
    }
}

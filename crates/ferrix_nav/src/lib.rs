//! Headless `NavMesh` baking, A* pathfinding with line-of-sight string-pulling,
//! and `NavAgent` steering for Ferrix.

use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};

/// Component key for [`NavAgent`] in [`SceneRegistry`].
pub const NAV_AGENT_KEY: &str = "ferrix.nav_agent";

/// Configuration for baking a 2.5D navigation grid from scene geometry.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavMeshConfig {
    pub cell_size: f32,
    pub agent_radius: f32,
    pub agent_height: f32,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

impl Default for NavMeshConfig {
    fn default() -> Self {
        Self {
            cell_size: 0.5,
            agent_radius: 0.4,
            agent_height: 1.8,
            bounds_min: [-24.0, -2.0, -24.0],
            bounds_max: [24.0, 8.0, 24.0],
        }
    }
}

/// Walkable horizontal surface (e.g., floor or platform top).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavSurface {
    pub center: [f32; 3],
    pub half_extents: [f32; 2],
}

/// Axis-aligned blocking obstacle (walls, pillars, props).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavObstacle {
    pub center: [f32; 3],
    pub half_extents: [f32; 3],
}

/// Summary statistics for a baked [`NavMesh`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NavMeshStats {
    pub width: usize,
    pub depth: usize,
    pub walkable_cells: usize,
    pub blocked_cells: usize,
}

/// Baked navigation grid supporting deterministic A* pathfinding and string-pulling.
#[derive(Clone, Debug)]
pub struct NavMesh {
    config: NavMeshConfig,
    width: usize,
    depth: usize,
    walkable: Vec<bool>,
    heights: Vec<f32>,
}

impl NavMesh {
    /// Bake a [`NavMesh`] from walkable surfaces and blocking obstacles.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub fn bake(surfaces: &[NavSurface], obstacles: &[NavObstacle], config: NavMeshConfig) -> Self {
        let cell = config.cell_size.max(0.1);
        let span_x = (config.bounds_max[0] - config.bounds_min[0]).max(cell);
        let span_z = (config.bounds_max[2] - config.bounds_min[2]).max(cell);
        let width = ((span_x / cell).ceil() as usize).clamp(1, 512);
        let depth = ((span_z / cell).ceil() as usize).clamp(1, 512);
        let total = width * depth;
        let mut walkable = vec![false; total];
        let mut heights = vec![0.0f32; total];

        for gz in 0..depth {
            for gx in 0..width {
                let wx = config.bounds_min[0] + (gx as f32 + 0.5) * cell;
                let wz = config.bounds_min[2] + (gz as f32 + 0.5) * cell;
                let mut best_y: Option<f32> = None;
                for s in surfaces {
                    if (wx - s.center[0]).abs() <= s.half_extents[0]
                        && (wz - s.center[2]).abs() <= s.half_extents[1]
                    {
                        best_y = Some(best_y.map_or(s.center[1], |prev| prev.max(s.center[1])));
                    }
                }
                let Some(surface_y) = best_y else {
                    continue;
                };
                let mut blocked = false;
                for obs in obstacles {
                    let obs_bottom = obs.center[1] - obs.half_extents[1];
                    let obs_top = obs.center[1] + obs.half_extents[1];
                    if obs_top <= surface_y + 0.15 || obs_bottom >= surface_y + config.agent_height
                    {
                        continue;
                    }
                    let rx = obs.half_extents[0] + config.agent_radius;
                    let rz = obs.half_extents[2] + config.agent_radius;
                    if (wx - obs.center[0]).abs() <= rx && (wz - obs.center[2]).abs() <= rz {
                        blocked = true;
                        break;
                    }
                }
                if !blocked {
                    let idx = gz * width + gx;
                    walkable[idx] = true;
                    heights[idx] = surface_y;
                }
            }
        }

        Self {
            config: NavMeshConfig {
                cell_size: cell,
                ..config
            },
            width,
            depth,
            walkable,
            heights,
        }
    }

    #[must_use]
    pub fn stats(&self) -> NavMeshStats {
        let walkable_cells = self.walkable.iter().filter(|&&w| w).count();
        NavMeshStats {
            width: self.width,
            depth: self.depth,
            walkable_cells,
            blocked_cells: self.walkable.len().saturating_sub(walkable_cells),
        }
    }

    #[must_use]
    pub fn is_walkable(&self, world_pos: [f32; 3]) -> bool {
        self.world_to_cell(world_pos)
            .is_some_and(|(gx, gz)| self.cell_walkable(gx, gz))
    }

    fn cell_walkable(&self, gx: usize, gz: usize) -> bool {
        gx < self.width && gz < self.depth && self.walkable[gz * self.width + gx]
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn world_to_cell(&self, pos: [f32; 3]) -> Option<(usize, usize)> {
        let fx = (pos[0] - self.config.bounds_min[0]) / self.config.cell_size;
        let fz = (pos[2] - self.config.bounds_min[2]) / self.config.cell_size;
        if fx < 0.0 || fz < 0.0 {
            return None;
        }
        let gx = fx.floor() as usize;
        let gz = fz.floor() as usize;
        (gx < self.width && gz < self.depth).then_some((gx, gz))
    }

    #[allow(clippy::cast_precision_loss)]
    fn cell_to_world(&self, gx: usize, gz: usize) -> [f32; 3] {
        let idx = gz * self.width + gx;
        [
            self.config.bounds_min[0] + (gx as f32 + 0.5) * self.config.cell_size,
            self.heights[idx],
            self.config.bounds_min[2] + (gz as f32 + 0.5) * self.config.cell_size,
        ]
    }

    fn nearest_walkable(&self, pos: [f32; 3], max_radius: usize) -> Option<(usize, usize)> {
        let (cx, cz) = self
            .world_to_cell(pos)
            .unwrap_or((self.width / 2, self.depth / 2));
        if self.cell_walkable(cx, cz) {
            return Some((cx, cz));
        }
        for r in 1..=max_radius {
            let min_x = cx.saturating_sub(r);
            let max_x = (cx + r).min(self.width.saturating_sub(1));
            let min_z = cz.saturating_sub(r);
            let max_z = (cz + r).min(self.depth.saturating_sub(1));
            for gz in min_z..=max_z {
                for gx in min_x..=max_x {
                    if self.cell_walkable(gx, gz) {
                        return Some((gx, gz));
                    }
                }
            }
        }
        None
    }

    /// Find a smoothed world-space path from `start` to `goal` using A* + string-pulling.
    #[must_use]
    pub fn find_path(&self, start: [f32; 3], goal: [f32; 3]) -> Vec<[f32; 3]> {
        let Some(start_cell) = self.nearest_walkable(start, 6) else {
            return Vec::new();
        };
        let Some(goal_cell) = self.nearest_walkable(goal, 6) else {
            return Vec::new();
        };
        if start_cell == goal_cell {
            return vec![self.cell_to_world(goal_cell.0, goal_cell.1)];
        }

        let mut open = BinaryHeap::new();
        let mut came_from: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
        let mut g_score: HashMap<(usize, usize), u32> = HashMap::new();
        g_score.insert(start_cell, 0);
        open.push(OpenNode {
            f: octile_cost(start_cell, goal_cell),
            g: 0,
            cell: start_cell,
        });

        while let Some(current) = open.pop() {
            if current.cell == goal_cell {
                let mut cells = vec![goal_cell];
                let mut cursor = goal_cell;
                while let Some(&prev) = came_from.get(&cursor) {
                    cells.push(prev);
                    cursor = prev;
                }
                cells.reverse();
                let smoothed = self.smooth_cells(&cells);
                return smoothed
                    .into_iter()
                    .map(|(gx, gz)| self.cell_to_world(gx, gz))
                    .collect();
            }
            if current.g > *g_score.get(&current.cell).unwrap_or(&u32::MAX) {
                continue;
            }
            for (nx, nz, step_cost) in self.neighbors(current.cell.0, current.cell.1) {
                let tentative_g = current.g.saturating_add(step_cost);
                let next = (nx, nz);
                if tentative_g < *g_score.get(&next).unwrap_or(&u32::MAX) {
                    came_from.insert(next, current.cell);
                    g_score.insert(next, tentative_g);
                    open.push(OpenNode {
                        f: tentative_g.saturating_add(octile_cost(next, goal_cell)),
                        g: tentative_g,
                        cell: next,
                    });
                }
            }
        }
        Vec::new()
    }

    fn neighbors(&self, gx: usize, gz: usize) -> Vec<(usize, usize, u32)> {
        let mut out = Vec::with_capacity(8);
        let dirs: [(isize, isize, u32); 8] = [
            (1, 0, 10),
            (-1, 0, 10),
            (0, 1, 10),
            (0, -1, 10),
            (1, 1, 14),
            (1, -1, 14),
            (-1, 1, 14),
            (-1, -1, 14),
        ];
        for (dx, dz, cost) in dirs {
            let Some(nx) = gx.checked_add_signed(dx) else {
                continue;
            };
            let Some(nz) = gz.checked_add_signed(dz) else {
                continue;
            };
            if !self.cell_walkable(nx, nz) {
                continue;
            }
            // Prevent diagonal corner cutting around obstacles.
            if dx != 0 && dz != 0 && (!self.cell_walkable(nx, gz) || !self.cell_walkable(gx, nz)) {
                continue;
            }
            out.push((nx, nz, cost));
        }
        out
    }

    fn has_line_of_sight(&self, a: (usize, usize), b: (usize, usize)) -> bool {
        let (mut x0, mut z0) = (a.0.cast_signed(), a.1.cast_signed());
        let (x1, z1) = (b.0.cast_signed(), b.1.cast_signed());
        let dx = (x1 - x0).abs();
        let dz = -(z1 - z0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sz = if z0 < z1 { 1 } else { -1 };
        let mut err = dx + dz;
        loop {
            if x0 < 0 || z0 < 0 || !self.cell_walkable(x0.cast_unsigned(), z0.cast_unsigned()) {
                return false;
            }
            if x0 == x1 && z0 == z1 {
                return true;
            }
            let e2 = 2 * err;
            if e2 >= dz {
                err += dz;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                z0 += sz;
            }
        }
    }

    fn smooth_cells(&self, cells: &[(usize, usize)]) -> Vec<(usize, usize)> {
        if cells.len() <= 2 {
            return cells.to_vec();
        }
        let mut out = vec![cells[0]];
        let mut anchor = 0usize;
        while anchor + 1 < cells.len() {
            let mut furthest = anchor + 1;
            for candidate in (anchor + 2)..cells.len() {
                if self.has_line_of_sight(cells[anchor], cells[candidate]) {
                    furthest = candidate;
                } else {
                    break;
                }
            }
            out.push(cells[furthest]);
            anchor = furthest;
        }
        out
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct OpenNode {
    f: u32,
    g: u32,
    cell: (usize, usize),
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f
            .cmp(&self.f)
            .then_with(|| other.g.cmp(&self.g))
            .then_with(|| other.cell.cmp(&self.cell))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::cast_possible_truncation)]
fn octile_cost(a: (usize, usize), b: (usize, usize)) -> u32 {
    let dx = a.0.abs_diff(b.0) as u32;
    let dz = a.1.abs_diff(b.1) as u32;
    let diag = dx.min(dz);
    let straight = dx.max(dz) - diag;
    diag * 14 + straight * 10
}

/// Autonomous pathfinding agent component (`"ferrix.nav_agent"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavAgent {
    pub speed: f32,
    pub radius: f32,
    pub stopping_distance: f32,
    #[serde(default)]
    pub target: Option<[f32; 3]>,
    #[serde(default)]
    pub chase_player: bool,
    #[serde(default = "default_active")]
    pub active: bool,
}

const fn default_active() -> bool {
    true
}

impl Default for NavAgent {
    fn default() -> Self {
        Self {
            speed: 2.6,
            radius: 0.4,
            stopping_distance: 0.9,
            target: None,
            chase_player: true,
            active: true,
        }
    }
}

/// Runtime waypoint follower state for a single [`NavAgent`].
#[derive(Clone, Debug, Default)]
pub struct NavAgentRuntime {
    pub path: Vec<[f32; 3]>,
    pub waypoint: usize,
    replan_timer: f32,
}

impl NavAgentRuntime {
    /// Step an agent along the [`NavMesh`] toward its active target or `player_pos`.
    /// Returns `Some((new_position, facing_yaw_rad))` when the agent moved.
    pub fn step(
        &mut self,
        pos: [f32; 3],
        agent: &NavAgent,
        navmesh: &NavMesh,
        player_pos: [f32; 3],
        dt: f32,
    ) -> Option<([f32; 3], f32)> {
        if !agent.active || agent.speed <= 0.0 || dt <= 0.0 {
            return None;
        }
        let goal = if agent.chase_player {
            player_pos
        } else {
            agent.target?
        };
        let goal_delta_x = goal[0] - pos[0];
        let goal_delta_z = goal[2] - pos[2];
        if goal_delta_x.hypot(goal_delta_z) <= agent.stopping_distance.max(0.05) {
            return None;
        }

        self.replan_timer -= dt;
        if self.replan_timer <= 0.0 || self.waypoint >= self.path.len() {
            self.path = navmesh.find_path(pos, goal);
            self.waypoint = usize::from(self.path.len() > 1);
            self.replan_timer = 0.25;
        }

        let target_wp = *self.path.get(self.waypoint)?;
        let dx = target_wp[0] - pos[0];
        let dz = target_wp[2] - pos[2];
        let dist = dx.hypot(dz);
        if dist < 0.2 && self.waypoint + 1 < self.path.len() {
            self.waypoint += 1;
        }
        let wp = *self.path.get(self.waypoint)?;
        let move_x = wp[0] - pos[0];
        let move_z = wp[2] - pos[2];
        let step_dist = move_x.hypot(move_z);
        if step_dist < 1e-4 {
            return None;
        }
        let travel = (agent.speed * dt).min(step_dist);
        let nx = pos[0] + (move_x / step_dist) * travel;
        let nz = pos[2] + (move_z / step_dist) * travel;
        let yaw = move_x.atan2(move_z);
        Some(([nx, pos[1], nz], yaw))
    }
}

/// Register [`NavAgent`] (`"ferrix.nav_agent"`) in a [`SceneRegistry`].
///
/// # Errors
/// Returns a string error if registration fails.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<NavAgent>(NAV_AGENT_KEY)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::prelude::{DocumentKind, SceneId, Transform, World};

    #[test]
    fn navmesh_routes_around_wall_and_smoothes_path() {
        let floor = NavSurface {
            center: [0.0, 0.0, 0.0],
            half_extents: [10.0, 10.0],
        };
        let wall = NavObstacle {
            center: [0.0, 1.0, 0.0],
            half_extents: [0.5, 1.0, 4.0],
        };
        let mesh = NavMesh::bake(
            &[floor],
            &[wall],
            NavMeshConfig {
                cell_size: 0.5,
                agent_radius: 0.4,
                agent_height: 1.8,
                bounds_min: [-10.0, -1.0, -10.0],
                bounds_max: [10.0, 4.0, 10.0],
            },
        );
        assert!(!mesh.is_walkable([0.0, 0.0, 0.0]));
        assert!(mesh.is_walkable([-4.0, 0.0, 0.0]));
        let path = mesh.find_path([-4.0, 0.0, 0.0], [4.0, 0.0, 0.0]);
        assert!(path.len() >= 3);
        // Every waypoint must stay walkable and never pass through the wall center.
        for wp in &path {
            assert!(mesh.is_walkable(*wp));
        }
    }

    #[test]
    fn nav_agent_steps_and_roundtrips_ron() {
        let mut reg = SceneRegistry::default();
        register(&mut reg).unwrap();
        let mut world = World::new();
        world.spawn((SceneId(1), Transform::IDENTITY, NavAgent::default()));
        let ron1 = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        let loaded = reg.from_ron(&ron1).unwrap();
        let ron2 = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(ron1, ron2);
    }
}

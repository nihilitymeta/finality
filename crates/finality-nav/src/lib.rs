//! Bounded navigation searches. The host supplies directed edges, including
//! collision checks and terrain penalties, from the live mob's node evaluator.
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

mod straight;
pub use straight::{Room, Walker, distance_to_block};

pub const MAX_COST: f32 = 32.0;
pub const MAX_NODES: usize = 1024;

#[derive(PartialEq, Debug)]
struct Visit(f32, u32);

// Only nonnegative finite costs enter the queue. Break ties by native node ID.
impl Eq for Visit {}
impl Ord for Visit {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0).then(self.1.cmp(&other.1))
    }
}
impl PartialOrd for Visit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// Finder assigns consecutive IDs, including to rejected neighbors. Keep the
// common case indexed without allocating gigabytes for sparse custom graphs.
#[derive(Default)]
struct Costs {
    dense: Vec<f32>,
    sparse: HashMap<u32, f32>,
}

impl Costs {
    fn slot(&mut self, id: u32) -> &mut f32 {
        let index = id as usize;
        if index >= MAX_NODES * 32 {
            return self.sparse.entry(id).or_insert(f32::INFINITY);
        }
        if index >= self.dense.len() {
            self.dense.resize(index + 1, f32::INFINITY);
        }
        &mut self.dense[index]
    }
}

/// Dijkstra over stable node IDs. Only finalized nodes are returned, in
/// increasing cost order. `true` means the node cap cut the search short.
pub fn reachable(
    start: u32,
    max_cost: f32,
    mut expand: impl FnMut(u32, &mut Vec<(u32, f32)>),
) -> (Vec<(u32, f32)>, bool) {
    let limit = max_cost.clamp(0.0, MAX_COST);
    let mut queue = BinaryHeap::from([Reverse(Visit(0.0, start))]);
    let mut best = Costs::default();
    *best.slot(start) = 0.0;
    let mut result = Vec::new();
    let mut edges = Vec::new();
    while let Some(Reverse(Visit(cost, id))) = queue.pop() {
        if cost > *best.slot(id) {
            continue;
        }
        if result.len() == MAX_NODES {
            return (result, true);
        }
        result.push((id, cost));
        edges.clear();
        expand(id, &mut edges);
        for &(next, step) in &edges {
            let total = cost + step;
            if step < 0.0 || !(0.0..=limit).contains(&total) {
                continue;
            }
            let old = best.slot(next);
            if total < *old {
                *old = total;
                queue.push(Reverse(Visit(total, next)));
            }
        }
    }
    (result, false)
}

pub type Point = [i32; 3];
pub type Vector = [f64; 3];

/// One reachable cell shortlisted for a cover probe. `distance` is to the
/// caller's last perceived threat and `progress` is straight-line distance
/// from the search origin; neither reads live entities.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverCandidate {
    pub point: Point,
    pub cost: f32,
    pub distance: f64,
    pub progress: f64,
}

/// Preferences score the reachable node's block center (feet at integer Y).
#[derive(Default)]
pub struct Preferences {
    pub min_cost: f32,
    pub direction: Option<Vector>,
    pub toward: Option<Vector>,
    pub away: Option<Vector>,
}

pub fn center([x, y, z]: Point) -> Vector {
    [f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5]
}

fn difference(a: Vector, b: Vector) -> Vector {
    std::array::from_fn(|i| a[i] - b[i])
}
fn length(v: Vector) -> f64 {
    v[0].hypot(v[1]).hypot(v[2])
}

/// Returns true when a block ID is opaque to Finality's coarse sight model.
/// Air variants, water, glass and glass panes are transparent.
pub fn is_sight_opaque(id: &str) -> bool {
    !matches!(
        id,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:glass"
            | "minecraft:glass_pane"
    )
}

/// Result of a voxel raycast hitting an opaque block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoxelHit {
    pub block: Point,
    pub position: Vector,
    pub normal: [i32; 3],
    pub distance: f64,
}

/// 3D Amanatides-Woo DDA from `from` to `to`. The caller supplies the opacity
/// rule, keeping this usable without a world or entity lookup.
pub fn raycast_voxels(
    from: Vector,
    to: Vector,
    mut is_opaque: impl FnMut(i32, i32, i32) -> bool,
) -> Option<VoxelHit> {
    if !from.iter().chain(to.iter()).all(|c| c.is_finite()) {
        return None;
    }
    let dir = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let max_dist = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if max_dist <= 1e-9 {
        let block = [
            from[0].floor() as i32,
            from[1].floor() as i32,
            from[2].floor() as i32,
        ];
        return is_opaque(block[0], block[1], block[2]).then_some(VoxelHit {
            block,
            position: from,
            normal: [0, 0, 0],
            distance: 0.0,
        });
    }
    let inv_len = 1.0 / max_dist;
    let ndir = [dir[0] * inv_len, dir[1] * inv_len, dir[2] * inv_len];

    let mut voxel = [
        from[0].floor() as i32,
        from[1].floor() as i32,
        from[2].floor() as i32,
    ];
    let end_voxel = [
        to[0].floor() as i32,
        to[1].floor() as i32,
        to[2].floor() as i32,
    ];

    let mut step = [0i32; 3];
    let mut t_max = [f64::INFINITY; 3];
    let mut t_delta = [f64::INFINITY; 3];

    for axis in 0..3 {
        if ndir[axis] > 0.0 {
            step[axis] = 1;
            let next_boundary = (voxel[axis] + 1) as f64;
            t_max[axis] = (next_boundary - from[axis]) / ndir[axis];
            t_delta[axis] = 1.0 / ndir[axis];
        } else if ndir[axis] < 0.0 {
            step[axis] = -1;
            let next_boundary = voxel[axis] as f64;
            t_max[axis] = (next_boundary - from[axis]) / ndir[axis];
            t_delta[axis] = -1.0 / ndir[axis];
        }
    }

    let mut normal = [0, 0, 0];
    let mut t = 0.0;
    const MAX_STEPS: usize = 512;
    for _ in 0..MAX_STEPS {
        if is_opaque(voxel[0], voxel[1], voxel[2]) {
            return Some(VoxelHit {
                block: voxel,
                position: [
                    from[0] + ndir[0] * t,
                    from[1] + ndir[1] * t,
                    from[2] + ndir[2] * t,
                ],
                normal,
                distance: t,
            });
        }
        if voxel == end_voxel || t > max_dist {
            break;
        }
        let axis = if t_max[0] <= t_max[1] && t_max[0] <= t_max[2] {
            0
        } else if t_max[1] <= t_max[2] {
            1
        } else {
            2
        };
        t = t_max[axis];
        if t > max_dist {
            break;
        }
        voxel[axis] += step[axis];
        t_max[axis] += t_delta[axis];
        normal = [0, 0, 0];
        normal[axis] = -step[axis];
    }
    None
}

/// Shortlist at most `limit` reachable cells for cover checks. The selection
/// deliberately mixes cheap cells, far-from-threat cells, high-progress cells
/// and cells that retreat from the threat, then enforces spatial separation
/// where possible. It performs no world reads; the caller probes each result.
pub fn cover_candidates(
    nodes: &[(Point, f32)],
    threat: Vector,
    limit: usize,
) -> Vec<CoverCandidate> {
    let limit = limit.min(16);
    if limit == 0 || nodes.len() <= 1 || !threat.iter().all(|v| v.is_finite()) {
        return Vec::new();
    }
    let origin = nodes[0].0;
    let origin_center = center(origin);
    let origin_threat_distance = length(difference(origin_center, threat));
    let mut all: Vec<(CoverCandidate, f64)> = Vec::with_capacity(nodes.len() - 1);
    for &(point, cost) in &nodes[1..] {
        if point == origin || !cost.is_finite() {
            continue;
        }
        let at = center(point);
        let distance = length(difference(at, threat));
        all.push((
            CoverCandidate {
                point,
                cost,
                distance,
                progress: length(difference(at, origin_center)),
            },
            distance - origin_threat_distance,
        ));
    }
    if all.is_empty() {
        return Vec::new();
    }

    let indices: Vec<usize> = (0..all.len()).collect();
    let point_order = |a: usize, b: usize| all[a].0.point.cmp(&all[b].0.point);
    let mut by_cost = indices.clone();
    by_cost.sort_by(|&a, &b| {
        all[a]
            .0
            .cost
            .total_cmp(&all[b].0.cost)
            .then_with(|| all[b].0.distance.total_cmp(&all[a].0.distance))
            .then_with(|| point_order(a, b))
    });
    let mut by_distance = indices.clone();
    by_distance.sort_by(|&a, &b| {
        all[b]
            .0
            .distance
            .total_cmp(&all[a].0.distance)
            .then_with(|| all[a].0.cost.total_cmp(&all[b].0.cost))
            .then_with(|| point_order(a, b))
    });
    let mut by_progress = indices.clone();
    by_progress.sort_by(|&a, &b| {
        all[b]
            .0
            .progress
            .total_cmp(&all[a].0.progress)
            .then_with(|| all[a].0.cost.total_cmp(&all[b].0.cost))
            .then_with(|| point_order(a, b))
    });
    let mut by_retreat = indices;
    by_retreat.sort_by(|&a, &b| {
        all[b]
            .1
            .total_cmp(&all[a].1)
            .then_with(|| all[a].0.cost.total_cmp(&all[b].0.cost))
            .then_with(|| point_order(a, b))
    });

    let lists = [&by_cost, &by_distance, &by_progress, &by_retreat];
    let mut used = vec![false; all.len()];
    let mut selected = Vec::with_capacity(limit);
    let separated = |index: usize, selected: &[usize]| {
        let at = center(all[index].0.point);
        selected
            .iter()
            .all(|&other| length(difference(at, center(all[other].0.point))) >= 2.0)
    };

    // Round-robin across criteria keeps the shortlist useful in an open field,
    // at a wall, and near a gate. If the area is too small for separation, a
    // second pass fills the remaining slots without the spacing constraint.
    'outer: for _ in 0..limit {
        let mut picked = false;
        for list in lists {
            if let Some(&index) = list
                .iter()
                .find(|&&index| !used[index] && separated(index, &selected))
            {
                used[index] = true;
                selected.push(index);
                picked = true;
                if selected.len() == limit {
                    break 'outer;
                }
            }
        }
        if !picked {
            break;
        }
    }
    if selected.len() < limit {
        'fill: for _ in 0..limit {
            let mut picked = false;
            for list in lists {
                if let Some(&index) = list.iter().find(|&&index| !used[index]) {
                    used[index] = true;
                    selected.push(index);
                    picked = true;
                    if selected.len() == limit {
                        break 'fill;
                    }
                }
            }
            if !picked {
                break;
            }
        }
    }

    selected.sort_by(|&a, &b| {
        all[a]
            .0
            .cost
            .total_cmp(&all[b].0.cost)
            .then_with(|| point_order(a, b))
    });
    selected.into_iter().map(|index| all[index].0).collect()
}

impl Preferences {
    /// Equal base weight. Each preference independently multiplies it by
    /// 0.05..1, preserving some chance to backtrack in a dead end.
    pub fn score(&self, origin: Point, point: Point, cost: f32) -> f64 {
        if point == origin || cost < self.min_cost {
            return 0.0;
        }
        let p = center(point);
        let delta = difference(p, center(origin));
        let mut weight = 1.0;
        if let Some(d) = self.direction {
            let cosine = (0..3).map(|i| delta[i] * d[i]).sum::<f64>() / (length(delta) * length(d));
            if cosine.is_finite() {
                weight *= 0.05 + 0.475 * (1.0 + cosine.clamp(-1.0, 1.0));
            }
        }
        if let Some(target) = self.toward {
            weight *= 0.05 + 0.95 / (1.0 + length(difference(p, target)));
        }
        if let Some(threat) = self.away {
            weight *= 1.0 - 0.95 / (1.0 + length(difference(p, threat)));
        }
        weight
    }

    /// `None` picks the first highest score (cheapest on ties); a draw in
    /// [0,1) samples proportional to score, keeping RNG policy with the caller.
    pub fn choose(&self, nodes: &[(Point, f32)], draw: Option<f64>) -> Option<Point> {
        let origin = nodes.first()?.0;
        if let Some(draw) = draw {
            // Keep the original summation and subtraction order, including
            // the choice at exact bucket boundaries. Evaluate each weight once.
            let mut weights = Vec::with_capacity(nodes.len());
            let mut total = 0.0;
            for &(p, cost) in nodes {
                let weight = self.score(origin, p, cost);
                total += weight;
                weights.push(weight);
            }
            let mut threshold = draw * total;
            let mut last = None;
            for (&(p, _), s) in nodes.iter().zip(weights) {
                if s == 0.0 {
                    continue;
                }
                last = Some(p);
                threshold -= s;
                if threshold < 0.0 {
                    break;
                }
            }
            last
        } else {
            nodes
                .iter()
                .map(|&(p, c)| (p, self.score(origin, p, c)))
                .filter(|&(_, s)| s > 0.0)
                .reduce(|a, b| if b.1 > a.1 { b } else { a })
                .map(|v| v.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directed_detour_finalizes_cheapest_cost_once() {
        let expand = |id, out: &mut Vec<_>| match id {
            0 => out.extend([(1, 5.0), (2, 1.0), (3, -1.0), (4, f32::NAN)]),
            2 => out.push((1, 1.0)),
            1 => out.extend([(2, 0.0), (5, 6.0)]),
            _ => (),
        };
        assert_eq!(
            reachable(0, 5.0, expand),
            (vec![(0, 0.0), (2, 1.0), (1, 2.0)], false)
        );
        assert_eq!(reachable(5, 5.0, expand).0, [(5, 0.0)]);
    }
    #[test]
    fn sparse_ids_and_nested_queries_do_not_share_costs() {
        for _ in 0..2 {
            let result = reachable(u32::MAX, 5.0, |id, out| {
                if id == u32::MAX {
                    let inner = reachable(0, 1.0, |_, _| {});
                    assert_eq!(inner, (vec![(0, 0.0)], false));
                    out.extend([(0, 3.0), (u32::MAX - 1, 2.0)]);
                }
            });
            assert_eq!(result.0, [(u32::MAX, 0.0), (u32::MAX - 1, 2.0), (0, 3.0)]);
        }
    }
    #[test]
    fn weighted_boundaries_skip_ineligible_nodes() {
        let nodes = [([0, 0, 0], 0.), ([1, 0, 0], 1.), ([2, 0, 0], 2.)];
        let prefs = Preferences::default();
        assert_eq!(prefs.choose(&nodes, Some(0.5)), Some([2, 0, 0]));
        assert_eq!(prefs.choose(&nodes[..1], Some(0.0)), None);
    }
    #[test]
    fn limits_zero_cost_edges() {
        let (nodes, truncated) = reachable(0, 1.0, |i, out| out.push((i + 1, 0.0)));
        assert!(truncated);
        assert_eq!(nodes.len(), MAX_NODES);
    }
    #[test]
    fn ranks_and_samples_only_valid_destinations() {
        let nodes = [([0, 0, 0], 0.), ([0, 1, 0], 1.), ([0, -1, 0], 1.)];
        let mut prefs = Preferences {
            direction: Some([0., -1., 0.]),
            ..Default::default()
        };
        assert_eq!(prefs.choose(&nodes, None), Some([0, -1, 0]));
        assert_eq!(prefs.choose(&nodes, Some(0.0)), Some([0, 1, 0]));
        assert_eq!(prefs.choose(&nodes, Some(0.1)), Some([0, -1, 0]));
        prefs.min_cost = 2.;
        assert_eq!(prefs.choose(&nodes, None), None);
    }
    #[test]
    fn voxel_raycast_and_coarse_opacity_match_the_sight_model() {
        assert!(is_sight_opaque("minecraft:stone"));
        assert!(!is_sight_opaque("minecraft:glass"));
        let hit = raycast_voxels([0.5, 0.5, 0.5], [3.5, 0.5, 0.5], |x, _, _| x == 2).unwrap();
        assert_eq!(hit.block, [2, 0, 0]);
        assert_eq!(hit.normal, [-1, 0, 0]);
        assert_eq!(hit.position, [2.0, 0.5, 0.5]);
        assert_eq!(hit.distance, 1.5);
    }
    #[test]
    fn cover_shortlist_is_bounded_diverse_and_deterministic() {
        let mut nodes = vec![([0, 0, 0], 0.)];
        for x in -3..=3 {
            for z in -2..=2 {
                if (x, z) != (0, 0) {
                    let cost = ((x * x + z * z) as f32).sqrt();
                    nodes.push(([x, 0, z], cost));
                }
            }
        }
        let threat = [5., 0., 0.];
        let picked = cover_candidates(&nodes, threat, 8);
        assert_eq!(picked.len(), 8);
        assert!(picked.iter().all(|c| c.point != [0, 0, 0]));
        assert!(picked.iter().any(|c| c.cost == 1.0));
        assert!(picked.iter().any(|c| c.point[0] == -3 && c.distance >= 7.5));
        assert_eq!(picked, cover_candidates(&nodes, threat, 8));
        assert_eq!(cover_candidates(&nodes, threat, 1).len(), 1);
        assert!(cover_candidates(&nodes[..1], threat, 8).is_empty());
    }
    #[test]
    fn cover_shortlist_keeps_a_corridor_endpoint() {
        let nodes = [
            ([0, 0, 0], 0.),
            ([1, 0, 0], 1.),
            ([2, 0, 0], 2.),
            ([3, 0, 0], 3.),
        ];
        let picked = cover_candidates(&nodes, [10., 0., 0.], 8);
        assert_eq!(picked.len(), 3);
        assert!(picked.iter().any(|candidate| candidate.point == [3, 0, 0]));
    }
}

//! Bounded navigation searches. The host supplies directed edges, including
//! collision checks and terrain penalties, from the live mob's node evaluator.
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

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
}

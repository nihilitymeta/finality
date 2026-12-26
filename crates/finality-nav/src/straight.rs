//! Walks a path of blocks in straight lines, instead of from the middle of one block to the middle of the next.
use crate::{Point, Vector};

/// Room to each side of the body. A body as wide as its blocks has little of it even in the middle of them.
const MARGIN: f64 = 0.02;
/// How many times per block along the way the ground is looked at.
const LOOKS: i32 = 4;

/// How far a body `radius` wide to each side goes from `at` toward the middle of a node until it touches the node's
/// block. The middle is `middle` from the node's corner.
pub fn distance_to_block(at: [f64; 2], radius: f64, middle: f64, node: Point) -> f64 {
    let way = [f64::from(node[0]) + middle - at[0], f64::from(node[2]) + middle - at[1]].map(f64::abs);
    // It touches once it is beside the block on neither axis.
    let part = way.map(|way| if way > middle + radius { 1.0 - (middle + radius) / way } else { 0.0 });
    part[0].max(part[1]) * way[0].hypot(way[1])
}

/// What a body finds in a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Room {
    /// Ground to stand on.
    Floor,
    /// It fits, but falls.
    Air,
    /// It doesn't fit, or shouldn't go there.
    No,
}

/// The body that walks, and what it finds.
pub struct Walker<F> {
    /// How far it reaches to each side.
    pub radius: f64,
    /// How far from a node's corner it stands.
    pub middle: f64,
    pub room: F,
}

impl<F: FnMut(Point) -> Room> Walker<F> {
    /// The blocks to walk to from `from` to follow the path `nodes`: those where it turns, and those it jumps up to.
    pub fn straighten(&mut self, from: Vector, nodes: &[Point]) -> Vec<Point> {
        let mut way = Vec::new();
        let Some(last) = nodes.len().checked_sub(1) else {
            return way;
        };
        let (mut at, mut current) = ([from[0], from[2]], 0);
        if last == 0 || self.walk(at, nodes[0][1], nodes[1]).is_none() {
            way.push(nodes[0]);
            at = self.place(nodes[0]);
        }
        while current < last {
            let level = nodes[current][1];
            // The search went from each node to the next, so that much is possible.
            let (mut good, mut found) = (current + 1, vec![nodes[current + 1]]);
            let (mut far, mut to) = (last + 1, last);
            while to > good {
                if let Some(line) = self.walk(at, level, nodes[to]) {
                    (good, found) = (to, line);
                } else {
                    far = to;
                }
                to = good.midpoint(far);
            }
            way.append(&mut found);
            (at, current) = (self.place(nodes[good]), good);
        }
        way
    }

    fn place(&self, node: Point) -> [f64; 2] {
        [node[0], node[2]].map(|v| f64::from(v) + self.middle)
    }

    fn stands(&mut self, block: Point) -> bool {
        (self.room)(block) == Room::Floor
    }

    /// The blocks to walk to from `at` to `to` without a detour: the ones it jumps up to on the way, and `to`.
    fn walk(&mut self, mut at: [f64; 2], mut level: i32, to: Point) -> Option<Vec<Point>> {
        let mut way = Vec::new();
        while let Some(climb) = self.line(at, &mut level, to)? {
            way.push(climb);
            at = self.place(climb);
        }
        (level == to[1]).then(|| {
            if way.last() != Some(&to) {
                way.push(to);
            }
            way
        })
    }

    /// Walks straight from `at` to `to`: on even ground, down single steps, and as far as the first one up, which it
    /// returns.
    fn line(&mut self, at: [f64; 2], level: &mut i32, to: Point) -> Option<Option<Point>> {
        let end = self.place(to);
        let way = [end[0] - at[0], end[1] - at[1]];
        let steps = (way[0].hypot(way[1]) * f64::from(LOOKS)).ceil().max(1.0) as i32;
        let block = |v: f64| v.floor() as i32;
        let reach = self.radius + MARGIN;
        // For about a block, an edge it came down from is still beside it, and one it is about to climb is already.
        let (mut above, mut above_until) = (*level, 0);
        let mut climb_by = None;
        let mut before = None;
        // Where it is already, it can stand, whatever is there. What it touches there is no obstacle, unless it goes there.
        let own = [block(at[0]), *level, block(at[1])];
        let mut start = None;
        for step in 0..=steps {
            let part = f64::from(step) / f64::from(steps);
            let [x, z] = [at[0] + way[0] * part, at[1] + way[1] * part];
            let under = [block(x), block(z)];
            let area = [block(x - reach), block(x + reach), block(z - reach), block(z + reach)];
            if climb_by.is_some_and(|by| step > by) {
                return None;
            }
            if step > above_until {
                above = *level;
            }
            if before == Some((under, area, *level, above)) {
                continue;
            }
            let here = [under[0], *level, under[1]];
            if here != own && !self.stands(here) {
                if self.stands([under[0], *level - 1, under[1]]) {
                    (above, above_until) = (*level, step + LOOKS);
                    *level -= 1;
                } else {
                    let up = *level + 1;
                    let from = before.map_or(under, |(under, ..)| under);
                    let jumps = self.stands([under[0], up, under[1]]) && (self.room)([from[0], up, from[1]]) != Room::No;
                    *level = up;
                    return jumps.then_some(Some([under[0], up, under[1]]));
                }
            }
            before = Some((under, area, *level, above));
            let touched = *start.get_or_insert(area);
            let touches = |x, z| (touched[0]..=touched[1]).contains(&x) && (touched[2]..=touched[3]).contains(&z);
            for x in area[0]..=area[1] {
                for z in area[2]..=area[3] {
                    if [x, z] == under || touches(x, z) || (*level - 1..=above).rev().any(|y| self.stands([x, y, z])) {
                        continue;
                    }
                    if !self.stands([x, *level + 1, z]) {
                        return None;
                    }
                    climb_by.get_or_insert(step + LOOKS);
                }
            }
        }
        climb_by.is_none().then_some(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cow's way over ground at the height `floor` gives for a column, `None` for a wall or a hole.
    fn way(from: [f64; 2], nodes: &[Point], floor: impl Fn(i32, i32) -> Option<i32>) -> Vec<Point> {
        let room = |[x, y, z]: Point| match floor(x, z) {
            Some(top) if top == y => Room::Floor,
            Some(top) if top < y => Room::Air,
            _ => Room::No,
        };
        Walker { radius: 0.45, middle: 0.5, room }.straighten([from[0], 0.0, from[1]], nodes)
    }

    fn row(n: i32, y: impl Fn(i32) -> i32) -> Vec<Point> {
        (0..=n).map(|x| [x, y(x), 0]).collect()
    }

    /// The stairs a search over blocks makes of a direction that is neither along an axis nor diagonal.
    fn stairs(n: i32, y: impl Fn(i32) -> i32) -> Vec<Point> {
        (0..=n).map(|x| [x, y(x), x / 3]).collect()
    }

    #[test]
    fn open_ground_is_one_line_from_where_the_mob_stands() {
        assert_eq!(way([0.9, 0.2], &stairs(20, |_| 0), |_, _| Some(0)), [[20, 0, 6]]);
        assert_eq!(way([0.5, 0.5], &[[0, 0, 0]], |_, _| Some(0)), [[0, 0, 0]]);
        assert!(way([0.5, 0.5], &[], |_, _| Some(0)).is_empty());
    }

    #[test]
    fn a_block_is_touched_at_its_edge() {
        let distance = |x: f64, z: f64| distance_to_block([x, z], 0.45, 0.5, [5, 1, 0]);
        assert!((distance(3.5, 0.5) - 1.05).abs() < 1e-9);
        // Diagonally, when it reaches the corner on the axis that takes longer.
        assert!((distance(3.5, -1.5) - 1.05 * 2f64.sqrt()).abs() < 1e-9);
        assert_eq!(distance(4.6, 0.5), 0.0);
    }

    #[test]
    fn walls_and_holes_are_walked_around() {
        let mut nodes: Vec<Point> = (0..=6).map(|z| [0, 0, z]).collect();
        nodes.extend((1..=6).map(|x| [x, 0, 6]));
        nodes.extend((0..6).rev().map(|z| [6, 0, z]));
        // One wall, with a gap at z = 6.
        let gap = |x: i32, z: i32| (x != 3 || z == 6).then_some(0);
        assert_eq!(way([0.5, 0.5], &nodes, gap), [[2, 0, 6], [6, 0, 6], [6, 0, 0]]);
        assert_eq!(way([2.55, 2.5], &[[2, 0, 2], [1, 0, 3], [0, 0, 4]], gap), [[0, 0, 4]], "away from the wall it touches");
        let edge = |x: i32, _| (x > 2).then_some(0);
        assert_eq!(way([2.5, 0.5], &[[2, 0, 0], [3, 0, 0], [4, 0, 0], [5, 0, 0]], edge), [[5, 0, 0]], "off a bad spot");
    }

    #[test]
    fn the_whole_body_needs_room() {
        let line = row(8, |_| 0);
        let post = |x: i32, z: i32| ([x, z] != [4, 1]).then_some(0);
        assert_eq!(way([0.5, 0.4], &line, post), [[8, 0, 0]]);
        assert!(way([0.5, 0.9], &line, post).len() > 1, "a post beside the way");
        assert!(way([0.5, 0.9], &line, |_, z| Some(i32::from(z > 0))).len() > 1, "an edge along the way");
    }

    #[test]
    fn a_line_goes_down_steps_and_jumps_up_where_it_meets_them() {
        let down = |x: i32| -(x / 4);
        assert_eq!(way([0.5, 0.5], &stairs(12, down), |x, _| Some(down(x))), [[12, -3, 4]]);
        let up = |x: i32| i32::from(x >= 5) + i32::from(x >= 9);
        assert_eq!(way([0.5, 0.5], &row(12, up), |x, _| Some(up(x))), [[5, 1, 0], [9, 2, 0], [12, 2, 0]]);
        assert_eq!(way([0.5, 0.5], &stairs(12, up), |x, _| Some(up(x))), [[5, 1, 2], [9, 2, 3], [12, 2, 4]]);
        assert_eq!(way([0.5, 0.5], &row(5, up), |x, _| Some(up(x))), [[5, 1, 0]], "to the step and no further");
        // A slope across the way.
        let across = |x: i32, z: i32| Some((x + z) / 6);
        let nodes: Vec<Point> = (0..=9).map(|i| [i, across(i, i).unwrap(), i]).collect();
        let climbs = way([0.5, 0.5], &nodes, across);
        assert_eq!(climbs.last(), nodes.last());
        assert!(climbs.len() <= 4, "{climbs:?}");
    }

    #[test]
    fn what_a_line_cannot_do_is_left_to_the_search() {
        let cliff = |x: i32| if x >= 5 { -2 } else { 0 };
        assert_eq!(way([0.5, 0.5], &row(8, cliff), |x, _| Some(cliff(x))), [[4, 0, 0], [5, -2, 0], [8, -2, 0]]);
        // A step up under a low roof: no room to jump.
        let nodes = row(8, |x| i32::from(x >= 5));
        let room = |[x, y, _]: Point| match y - i32::from(x >= 5) {
            0 => Room::Floor,
            1 if x != 4 => Room::Air,
            _ => Room::No,
        };
        let way = Walker { radius: 0.45, middle: 0.5, room }.straighten([0.5, 0.0, 0.5], &nodes);
        assert_eq!(way, [[4, 0, 0], [5, 1, 0], [8, 1, 0]]);
    }
}

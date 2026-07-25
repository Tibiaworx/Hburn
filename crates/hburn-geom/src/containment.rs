//! Nesting analysis for closed contours.
//!
//! Answers "which contour is inside which", which the toolpath optimizer needs
//! for the *inner shapes first* rule. Getting this wrong has a physical cost:
//! cut the outline of a part before its interior holes and the part drops
//! through the honeycomb mid-job, so the remaining hole cuts land on nothing.

use crate::{Polyline, Rect};

/// Index of a contour within the slice handed to [`ContainmentTree::build`].
pub type NodeId = usize;

/// Nesting relationships between a set of closed contours.
#[derive(Debug, Clone, Default)]
pub struct ContainmentTree {
    parent: Vec<Option<NodeId>>,
    children: Vec<Vec<NodeId>>,
    depth: Vec<usize>,
}

impl ContainmentTree {
    /// Analyse nesting among `polylines`.
    ///
    /// Open polylines are treated as roots at depth 0 — they enclose nothing
    /// and nothing meaningfully encloses them for cut-ordering purposes.
    ///
    /// Runs in O(n²) point-in-polygon tests in the worst case, narrowed by a
    /// bounding-box pre-filter. That is comfortable for realistic documents;
    /// if a pathological file ever makes it slow, the fix is an interval tree
    /// over the bounding boxes rather than a different containment rule.
    #[must_use]
    pub fn build(polylines: &[Polyline]) -> Self {
        let n = polylines.len();
        let mut tree = Self {
            parent: vec![None; n],
            children: vec![Vec::new(); n],
            depth: vec![0; n],
        };

        // Precompute a representative interior point and bounds per contour.
        let probes: Vec<Option<(crate::Point, Rect)>> = polylines
            .iter()
            .map(|p| {
                if p.closed {
                    Some((p.representative_interior_point()?, p.bounds()?))
                } else {
                    None
                }
            })
            .collect();

        // Candidate parents, smallest-area first, so the first container found
        // is the *immediate* parent rather than some distant ancestor.
        let mut by_area: Vec<NodeId> = (0..n).filter(|&i| polylines[i].closed).collect();
        by_area.sort_by(|&a, &b| {
            polylines[a]
                .area()
                .partial_cmp(&polylines[b].area())
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        for child in 0..n {
            let Some((probe, child_bounds)) = probes[child] else {
                continue;
            };
            for &candidate in &by_area {
                if candidate == child {
                    continue;
                }
                let Some((_, cand_bounds)) = probes[candidate] else {
                    continue;
                };
                // Cheap reject: a container's box must cover the child's box.
                if !contains_rect(cand_bounds, child_bounds) {
                    continue;
                }
                if polylines[candidate].contains_point(probe) {
                    tree.parent[child] = Some(candidate);
                    tree.children[candidate].push(child);
                    break;
                }
            }
        }

        tree.recompute_depths();
        tree
    }

    fn recompute_depths(&mut self) {
        let n = self.parent.len();
        for i in 0..n {
            let mut d = 0;
            let mut cur = self.parent[i];
            // Bounded by n to stay safe if a cycle ever slipped through.
            while let Some(p) = cur {
                d += 1;
                if d > n {
                    break;
                }
                cur = self.parent[p];
            }
            self.depth[i] = d;
        }
    }

    /// Immediate container of `id`, if any.
    #[must_use]
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.parent.get(id).copied().flatten()
    }

    /// Contours immediately contained by `id`.
    #[must_use]
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.children.get(id).map_or(&[], Vec::as_slice)
    }

    /// Nesting depth; 0 for an outermost contour.
    #[must_use]
    pub fn depth(&self, id: NodeId) -> usize {
        self.depth.get(id).copied().unwrap_or(0)
    }

    /// Whether `id` is a hole, i.e. sits at odd nesting depth.
    #[must_use]
    pub fn is_hole(&self, id: NodeId) -> bool {
        self.depth(id) % 2 == 1
    }

    /// Contours with no container.
    #[must_use]
    pub fn roots(&self) -> Vec<NodeId> {
        (0..self.parent.len())
            .filter(|&i| self.parent[i].is_none())
            .collect()
    }

    /// Number of contours analysed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    /// Whether no contours were analysed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    /// Contour indices ordered deepest-first — the cut order that keeps parts
    /// held in the material for as long as possible.
    ///
    /// Ties are broken by index so the ordering is deterministic, which matters
    /// for golden-file G-code tests.
    #[must_use]
    pub fn innermost_first(&self) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = (0..self.parent.len()).collect();
        ids.sort_by(|&a, &b| self.depth(b).cmp(&self.depth(a)).then(a.cmp(&b)));
        ids
    }
}

/// Whether `outer` fully covers `inner`.
fn contains_rect(outer: Rect, inner: Rect) -> bool {
    outer.x0 <= inner.x0 && outer.y0 <= inner.y0 && outer.x1 >= inner.x1 && outer.y1 >= inner.y1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    fn square(x: f64, y: f64, size: f64) -> Polyline {
        Polyline::from_points(
            [
                Point::new(x, y),
                Point::new(x + size, y),
                Point::new(x + size, y + size),
                Point::new(x, y + size),
            ],
            true,
        )
    }

    #[test]
    fn detects_two_levels_of_nesting() {
        // outer 100mm, hole 50mm inside it, island 10mm inside the hole
        let polys = vec![
            square(0.0, 0.0, 100.0),
            square(25.0, 25.0, 50.0),
            square(45.0, 45.0, 10.0),
        ];
        let tree = ContainmentTree::build(&polys);

        assert_eq!(tree.depth(0), 0);
        assert_eq!(tree.depth(1), 1);
        assert_eq!(tree.depth(2), 2);
        assert_eq!(tree.parent(1), Some(0));
        assert_eq!(tree.parent(2), Some(1));
        assert!(!tree.is_hole(0));
        assert!(tree.is_hole(1));
        assert!(!tree.is_hole(2));
        assert_eq!(tree.roots(), vec![0]);
    }

    #[test]
    fn parent_is_immediate_container_not_outermost() {
        let polys = vec![
            square(0.0, 0.0, 100.0),
            square(10.0, 10.0, 80.0),
            square(20.0, 20.0, 60.0),
        ];
        let tree = ContainmentTree::build(&polys);
        assert_eq!(tree.parent(2), Some(1), "must pick the tightest container");
        assert_eq!(tree.children(1), &[2]);
    }

    #[test]
    fn disjoint_shapes_are_all_roots() {
        let polys = vec![square(0.0, 0.0, 10.0), square(50.0, 50.0, 10.0)];
        let tree = ContainmentTree::build(&polys);
        assert_eq!(tree.roots().len(), 2);
        assert!(polys.iter().enumerate().all(|(i, _)| tree.depth(i) == 0));
    }

    #[test]
    fn innermost_first_orders_holes_before_outlines() {
        let polys = vec![
            square(0.0, 0.0, 100.0),
            square(25.0, 25.0, 50.0),
            square(45.0, 45.0, 10.0),
        ];
        let tree = ContainmentTree::build(&polys);
        assert_eq!(tree.innermost_first(), vec![2, 1, 0]);
    }

    #[test]
    fn open_polylines_are_roots() {
        let open = Polyline::from_points([Point::new(30.0, 30.0), Point::new(40.0, 40.0)], false);
        let polys = vec![square(0.0, 0.0, 100.0), open];
        let tree = ContainmentTree::build(&polys);
        assert_eq!(tree.depth(1), 0);
        assert_eq!(tree.parent(1), None);
    }

    #[test]
    fn concave_parent_is_detected_correctly() {
        // A "C" shape and a square sitting in its opening. The square is inside
        // the C's bounding box but outside the C itself, so it must not be
        // treated as nested.
        let c = Polyline::from_points(
            [
                Point::new(0.0, 0.0),
                Point::new(100.0, 0.0),
                Point::new(100.0, 20.0),
                Point::new(20.0, 20.0),
                Point::new(20.0, 80.0),
                Point::new(100.0, 80.0),
                Point::new(100.0, 100.0),
                Point::new(0.0, 100.0),
            ],
            true,
        );
        let polys = vec![c, square(50.0, 40.0, 20.0)];
        let tree = ContainmentTree::build(&polys);
        assert_eq!(
            tree.parent(1),
            None,
            "square sits in the C's mouth, not inside it"
        );
    }

    #[test]
    fn empty_input() {
        let tree = ContainmentTree::build(&[]);
        assert!(tree.is_empty());
        assert!(tree.roots().is_empty());
    }
}

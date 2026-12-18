//! Spatially cluster nearby raster elements to merge them into blocks.

use std::collections::BTreeMap;

use rstar::{AABB, RTree, RTreeObject};
use svg2star::turtle::elements::RasterImage;

use crate::{DotBox, vector::RasterFill};

pub enum RasterElement {
    Image(RasterImage),
    Fill { fill: RasterFill, power: u8 },
}

#[derive(Debug)]
pub struct RasterGroup {
    pub bbox: DotBox,
    pub images: Vec<RasterImage>,
    pub fills: Vec<(RasterFill, u8)>,
}

struct RasterElementEnvelope {
    idx: usize,
    bbox: DotBox,
}

impl RTreeObject for RasterElementEnvelope {
    type Envelope = AABB<[i32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [self.bbox.min.x, self.bbox.min.y],
            [self.bbox.max.x, self.bbox.max.y],
        )
    }
}

/// Group nearby raster elements (within `margin_x` dots horizontally and `margin_y` dots
/// vertically) into combined [`RasterGroup`]s.
pub fn group_raster_elements(
    valid_elements: Vec<(RasterElement, DotBox)>,
    margin_x: i32,
    margin_y: i32,
) -> Vec<RasterGroup> {
    let n_elements = valid_elements.len();
    if n_elements == 0 {
        return Vec::new();
    }

    let envelopes = valid_elements
        .iter()
        .enumerate()
        .map(|(idx, (_, bbox))| RasterElementEnvelope { idx, bbox: *bbox })
        .collect::<Vec<_>>();

    let tree = RTree::bulk_load(envelopes);
    let mut dsu = UnionFindDisjointSet::new(n_elements);

    for (i, (_, bbox)) in valid_elements.iter().enumerate() {
        let expanded = AABB::from_corners(
            [
                bbox.min.x.saturating_sub(margin_x),
                bbox.min.y.saturating_sub(margin_y),
            ],
            [
                bbox.max.x.saturating_add(margin_x),
                bbox.max.y.saturating_add(margin_y),
            ],
        );
        for other in tree.locate_in_envelope_intersecting(expanded) {
            dsu.union(i, other.idx);
        }
    }

    let mut merged_groups_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n_elements {
        let root = dsu.find(i);
        merged_groups_map.entry(root).or_default().push(i);
    }

    let mut valid_elements = valid_elements
        .into_iter()
        .map(|(el, bbox)| (Some(el), bbox))
        .collect::<Vec<_>>();

    let mut final_groups = Vec::new();
    for indices in merged_groups_map.values() {
        let mut group_bbox: Option<DotBox> = None;
        let mut images = Vec::new();
        let mut fills = Vec::new();

        for &idx in indices {
            if let Some((el_opt, bbox)) = valid_elements.get_mut(idx) {
                group_bbox = match group_bbox {
                    Some(gb) => Some(gb.union(bbox)),
                    None => Some(*bbox),
                };
                match el_opt.take().unwrap() {
                    RasterElement::Image(img) => images.push(img),
                    RasterElement::Fill { fill, power } => fills.push((fill, power)),
                }
            }
        }

        final_groups.push(RasterGroup {
            bbox: group_bbox.unwrap(),
            images,
            fills,
        });
    }

    // Sort final groups top-to-bottom, left-to-right.
    final_groups.sort_by(|a, b| {
        a.bbox
            .min
            .y
            .cmp(&b.bbox.min.y)
            .then_with(|| a.bbox.min.x.cmp(&b.bbox.min.x))
    });

    final_groups
}

struct UnionFindDisjointSet {
    parent: Vec<usize>,
}

impl UnionFindDisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, i: usize) -> usize {
        let mut root = i;
        while let Some(&p) = self.parent.get(root) {
            if root == p {
                break;
            }
            root = p;
        }
        let mut curr = i;
        while curr != root {
            let Some(slot) = self.parent.get_mut(curr) else {
                break;
            };
            let nxt = *slot;
            *slot = root;
            curr = nxt;
        }
        root
    }

    fn union(&mut self, i: usize, j: usize) {
        let root_i = self.find(i);
        let root_j = self.find(j);
        if root_i != root_j
            && let Some(slot) = self.parent.get_mut(root_i)
        {
            *slot = root_j;
        }
    }
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;
    use crate::{Dot, vector::RasterFill};

    #[hegel::test]
    fn grouping_satisfies_partition_and_margin_invariants(tc: TestCase) {
        let count = tc.draw(gs::integers::<usize>().min_value(0).max_value(12));
        let margin_x = tc.draw(gs::integers::<i32>().min_value(0).max_value(100));
        let margin_y = tc.draw(gs::integers::<i32>().min_value(0).max_value(100));

        let mut input_boxes = Vec::with_capacity(count);
        let mut elements = Vec::with_capacity(count);
        for id in 0..count {
            let x = tc.draw(gs::integers::<i32>().min_value(0).max_value(400));
            let y = tc.draw(gs::integers::<i32>().min_value(0).max_value(400));
            let w = tc.draw(gs::integers::<i32>().min_value(1).max_value(50));
            let h = tc.draw(gs::integers::<i32>().min_value(1).max_value(50));
            let bbox = DotBox::new(Dot::new(x, y), Dot::new(x + w, y + h));
            input_boxes.push(bbox);
            elements.push((
                RasterElement::Fill {
                    fill: RasterFill {
                        bbox,
                        spans: Vec::new(),
                    },
                    power: id as u8,
                },
                bbox,
            ));
        }

        let groups = group_raster_elements(elements, margin_x, margin_y);

        // 1. Every input element appears in exactly one group, and group bboxes are exact unions.
        let mut group_of = vec![None; count];
        for (g_idx, group) in groups.iter().enumerate() {
            assert!(!group.fills.is_empty());
            let mut expected_bbox: Option<DotBox> = None;
            for (fill, id) in &group.fills {
                let slot = group_of.get_mut(*id as usize).unwrap();
                assert!(slot.is_none(), "element {id} appeared in multiple groups");
                *slot = Some(g_idx);
                expected_bbox = Some(match expected_bbox {
                    Some(b) => b.union(&fill.bbox),
                    None => fill.bbox,
                });
            }
            assert_eq!(Some(group.bbox), expected_bbox);
        }
        assert!(group_of.iter().all(Option::is_some));

        // 2. Any two elements within (margin_x, margin_y) must be in the same group.
        for (i, a) in input_boxes.iter().enumerate() {
            for (j, b) in input_boxes.iter().enumerate().skip(i + 1) {
                let dx = (a.min.x.max(b.min.x) - a.max.x.min(b.max.x)).max(0);
                let dy = (a.min.y.max(b.min.y) - a.max.y.min(b.max.y)).max(0);
                if dx <= margin_x && dy <= margin_y {
                    assert_eq!(group_of.get(i), group_of.get(j));
                }
            }
        }

        // 3. Output groups are sorted top-to-bottom, then left-to-right.
        for pair in groups.windows(2) {
            if let [a, b] = pair {
                assert!(
                    (a.bbox.min.y, a.bbox.min.x) <= (b.bbox.min.y, b.bbox.min.x),
                    "groups not sorted: {:?} > {:?}",
                    a.bbox.min,
                    b.bbox.min
                );
            }
        }
    }

    #[hegel::test]
    fn grouping_is_monotone_in_margins(tc: TestCase) {
        let count = tc.draw(gs::integers::<usize>().min_value(0).max_value(12));
        let m1_x = tc.draw(gs::integers::<i32>().min_value(0).max_value(80));
        let m2_x = m1_x + tc.draw(gs::integers::<i32>().min_value(0).max_value(80));
        let m1_y = tc.draw(gs::integers::<i32>().min_value(0).max_value(80));
        let m2_y = m1_y + tc.draw(gs::integers::<i32>().min_value(0).max_value(80));

        let boxes: Vec<DotBox> = (0..count)
            .map(|_| {
                let x = tc.draw(gs::integers::<i32>().min_value(0).max_value(300));
                let y = tc.draw(gs::integers::<i32>().min_value(0).max_value(300));
                let w = tc.draw(gs::integers::<i32>().min_value(1).max_value(40));
                let h = tc.draw(gs::integers::<i32>().min_value(1).max_value(40));
                DotBox::new(Dot::new(x, y), Dot::new(x + w, y + h))
            })
            .collect();

        let make_els = || {
            boxes
                .iter()
                .map(|&bbox| {
                    (
                        RasterElement::Fill {
                            fill: RasterFill {
                                bbox,
                                spans: Vec::new(),
                            },
                            power: 50,
                        },
                        bbox,
                    )
                })
                .collect()
        };

        let g1 = group_raster_elements(make_els(), m1_x, m1_y);
        let g2 = group_raster_elements(make_els(), m2_x, m2_y);
        assert!(
            g1.len() >= g2.len(),
            "widening margins ({m1_x},{m1_y}) -> ({m2_x},{m2_y}) split groups: {} < {}",
            g1.len(),
            g2.len()
        );
    }
}

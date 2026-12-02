//! Chunk-exact density: `NoiseChunk`'s cell interpolation (cells 4 x 8 x 4 in the overworld).
//!
//! Every `interpolated` node's argument is evaluated at the cell corners (block coords that
//! are multiples of 4 / 8, where `flat_cache` / `cache_2d` equal the raw value) and blocks get
//! `NoiseInterpolator`'s trilinear value: lerp in y first, then x, then z, with fractions
//! `inCell / cellSize`. The rest of the graph is evaluated per block.

use crate::density::{clamped_map, mth_clamp, Eval, Graph, Node, NodeId};

pub const CELL_W: i32 = 4;
pub const CELL_H: i32 = 8;

/// A box of whole cells: blocks x0..x0+4nx, y0..y0+8ny, z0..z0+4nz (x0, z0 multiples of 4,
/// y0 a multiple of 8).
#[derive(Clone, Copy, Debug)]
pub struct CellBox {
    pub x0: i32,
    pub y0: i32,
    pub z0: i32,
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
}

impl CellBox {
    pub fn corners(&self) -> usize {
        (self.nx + 1) * (self.ny + 1) * (self.nz + 1)
    }
    #[inline]
    fn corner_index(&self, cx: usize, cy: usize, cz: usize) -> usize {
        (cx * (self.nz + 1) + cz) * (self.ny + 1) + cy
    }
}

/// Corner values of each interpolated node, for one box.
pub struct Interpolated {
    pub b: CellBox,
    /// node id -> slot
    slots: Vec<Option<usize>>,
    values: Vec<Vec<f64>>,
}

/// The interpolated nodes reachable from `root` (not inside another interpolated node).
pub fn interpolated_nodes(g: &Graph, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut seen = vec![false; g.nodes.len()];
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if seen[n as usize] {
            continue;
        }
        seen[n as usize] = true;
        match g.node(n) {
            Node::Interpolated(_) => out.push(n),
            other => children(g, other, &mut stack),
        }
    }
    out.sort();
    out
}

pub fn children(g: &Graph, n: &Node, out: &mut Vec<NodeId>) {
    use Node::*;
    match n {
        Add(a, b) | Mul(a, b) | Min(a, b) | Max(a, b) => {
            out.push(*a);
            out.push(*b)
        }
        Abs(a) | Square(a) | Cube(a) | HalfNegative(a) | QuarterNegative(a) | Squeeze(a) | Invert(a) | Clamp(a, _, _)
        | Interpolated(a) | FlatCache(a) | Cache2d(a) | CacheOnce(a) | CacheAllInCell(a) | BlendDensity(a) => out.push(*a),
        ShiftedNoise { shift_x, shift_y, shift_z, .. } => {
            out.push(*shift_x);
            out.push(*shift_y);
            out.push(*shift_z)
        }
        RangeChoice { input, in_range, out_of_range, .. } => {
            out.push(*input);
            out.push(*in_range);
            out.push(*out_of_range)
        }
        WeirdScaled { input, .. } => out.push(*input),
        Spline(s) => spline_children(&g.splines[*s as usize], out),
        _ => {}
    }
}

fn spline_children(s: &crate::density::Spline, out: &mut Vec<NodeId>) {
    if let crate::density::Spline::Multi { coordinate, values, .. } = s {
        out.push(*coordinate);
        for v in values {
            spline_children(v, out);
        }
    }
}

impl Interpolated {
    pub fn compute(ev: &Eval, root: NodeId, b: CellBox) -> Self {
        let nodes = interpolated_nodes(ev.g, root);
        let mut slots = vec![None; ev.g.nodes.len()];
        let mut values = Vec::new();
        for &n in &nodes {
            let Node::Interpolated(arg) = ev.g.node(n) else { unreachable!() };
            let mut v = vec![0.0; b.corners()];
            for cx in 0..=b.nx {
                for cz in 0..=b.nz {
                    for cy in 0..=b.ny {
                        let x = b.x0 + cx as i32 * CELL_W;
                        let y = b.y0 + cy as i32 * CELL_H;
                        let z = b.z0 + cz as i32 * CELL_W;
                        v[b.corner_index(cx, cy, cz)] = ev.compute(*arg, x, y, z);
                    }
                }
            }
            slots[n as usize] = Some(values.len());
            values.push(v);
        }
        Self { b, slots, values }
    }

    /// `NoiseInterpolator`'s value at block (x, y, z) inside the box.
    #[inline]
    pub fn value(&self, node: NodeId, x: i32, y: i32, z: i32) -> f64 {
        let v = &self.values[self.slots[node as usize].expect("not an interpolated node")];
        let b = &self.b;
        let (rx, ry, rz) = (x - b.x0, y - b.y0, z - b.z0);
        let (cx, cy, cz) = ((rx / CELL_W) as usize, (ry / CELL_H) as usize, (rz / CELL_W) as usize);
        let xf = (rx % CELL_W) as f64 / CELL_W as f64;
        let yf = (ry % CELL_H) as f64 / CELL_H as f64;
        let zf = (rz % CELL_W) as f64 / CELL_W as f64;
        let n = |dx: usize, dy: usize, dz: usize| v[b.corner_index(cx + dx, cy + dy, cz + dz)];
        let lerp = crate::noise::lerp;
        let xz00 = lerp(yf, n(0, 0, 0), n(0, 1, 0));
        let xz10 = lerp(yf, n(1, 0, 0), n(1, 1, 0));
        let xz01 = lerp(yf, n(0, 0, 1), n(0, 1, 1));
        let xz11 = lerp(yf, n(1, 0, 1), n(1, 1, 1));
        let z0 = lerp(xf, xz00, xz10);
        let z1 = lerp(xf, xz01, xz11);
        lerp(zf, z0, z1)
    }
}

/// Per-block evaluation of a graph whose interpolated nodes come from `Interpolated`.
pub struct BlockEval<'a> {
    pub ev: &'a Eval<'a>,
    pub interp: &'a Interpolated,
}

impl<'a> BlockEval<'a> {
    pub fn compute(&self, id: NodeId, x: i32, y: i32, z: i32) -> f64 {
        let g = self.ev.g;
        match g.node(id) {
            Node::Interpolated(_) => self.interp.value(id, x, y, z),
            Node::Const(c) => *c,
            Node::Add(a, b) => self.compute(*a, x, y, z) + self.compute(*b, x, y, z),
            Node::Mul(a, b) => {
                let d = self.compute(*a, x, y, z);
                if d == 0.0 {
                    0.0
                } else {
                    d * self.compute(*b, x, y, z)
                }
            }
            Node::Min(a, b) => {
                let d = self.compute(*a, x, y, z);
                d.min(self.compute(*b, x, y, z))
            }
            Node::Max(a, b) => {
                let d = self.compute(*a, x, y, z);
                d.max(self.compute(*b, x, y, z))
            }
            Node::Abs(a) => self.compute(*a, x, y, z).abs(),
            Node::Square(a) => {
                let d = self.compute(*a, x, y, z);
                d * d
            }
            Node::Cube(a) => {
                let d = self.compute(*a, x, y, z);
                d * d * d
            }
            Node::HalfNegative(a) => {
                let d = self.compute(*a, x, y, z);
                if d > 0.0 {
                    d
                } else {
                    d * 0.5
                }
            }
            Node::QuarterNegative(a) => {
                let d = self.compute(*a, x, y, z);
                if d > 0.0 {
                    d
                } else {
                    d * 0.25
                }
            }
            Node::Squeeze(a) => {
                let d = mth_clamp(self.compute(*a, x, y, z), -1.0, 1.0);
                d / 2.0 - d * d * d / 24.0
            }
            Node::Clamp(a, lo, hi) => mth_clamp(self.compute(*a, x, y, z), *lo, *hi),
            Node::YClampedGradient { from_y, to_y, from_value, to_value } => {
                clamped_map(y as f64, *from_y, *to_y, *from_value, *to_value)
            }
            Node::RangeChoice { input, min_inclusive, max_exclusive, in_range, out_of_range } => {
                let d = self.compute(*input, x, y, z);
                if d >= *min_inclusive && d < *max_exclusive {
                    self.compute(*in_range, x, y, z)
                } else {
                    self.compute(*out_of_range, x, y, z)
                }
            }
            Node::CacheOnce(a) | Node::CacheAllInCell(a) | Node::BlendDensity(a) => self.compute(*a, x, y, z),
            Node::Beardifier => 0.0,
            Node::BlendAlpha => 1.0,
            Node::BlendOffset => 0.0,
            // Anything else at block level (noises, flat caches): evaluate raw. flat_cache /
            // cache_2d at block level would need quart snapping: refuse instead of guessing.
            Node::FlatCache(_) | Node::Cache2d(_) => panic!("flat_cache/cache_2d at block level: not modeled"),
            _ => self.ev.compute(id, x, y, z),
        }
    }
}

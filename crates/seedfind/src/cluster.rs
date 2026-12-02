//! Merging lava lakes that share a surface height.
//!
//! At one height, a later lake's border check accepts the earlier lake's lava (`state ==
//! fluid`) and its cave air is above the lava line, so overlapping lakes simply union. Every
//! ellipsoid's center is at y >= 3, so each lake's lava footprint is its top lava layer
//! (y = 3) and 3D 6-connectivity of the union equals 4-connectivity of the footprints.

use crate::lake::{LakeShape, LAVA_TOP};

#[derive(Clone, Copy, Debug)]
pub struct PlacedLake {
    pub cx: i32,
    pub cz: i32,
    pub ox: u8,
    pub oz: u8,
    pub shape: LakeShape,
}

impl PlacedLake {
    /// Block x of the box's min corner (the placement position).
    pub fn x0(&self) -> i32 {
        self.cx * 16 + self.ox as i32
    }
    pub fn z0(&self) -> i32 {
        self.cz * 16 + self.oz as i32
    }
}

#[derive(Clone, Debug, Default)]
pub struct Component {
    /// Lava columns (= open lava on flat ground).
    pub area: u32,
    /// Lava blocks (union per layer).
    pub volume: u32,
    /// Indices (into the input) of the lakes with lava in this component.
    pub lakes: Vec<usize>,
    pub min_x: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_z: i32,
}

/// 4-connected components of the union of the lakes' lava footprints (at most 64 lakes).
pub fn components(lakes: &[PlacedLake]) -> Vec<Component> {
    if lakes.is_empty() {
        return Vec::new();
    }
    assert!(lakes.len() <= 64);
    let x0 = lakes.iter().map(|l| l.x0()).min().unwrap();
    let z0 = lakes.iter().map(|l| l.z0()).min().unwrap();
    let x1 = lakes.iter().map(|l| l.x0() + 16).max().unwrap();
    let z1 = lakes.iter().map(|l| l.z0() + 16).max().unwrap();
    let w = (x1 - x0) as usize;
    let h = (z1 - z0) as usize;
    // per cell: bit y set if any lake has lava at layer y (1..=3); which lakes cover it.
    let mut layers = vec![0u8; w * h];
    let mut owners = vec![0u64; w * h];
    for (i, l) in lakes.iter().enumerate() {
        let bx = (l.x0() - x0) as usize;
        let bz = (l.z0() - z0) as usize;
        for x in 0..16 {
            let top = l.shape.layers[LAVA_TOP][x];
            if top == 0 {
                continue;
            }
            for z in 0..16 {
                if top >> z & 1 == 0 {
                    continue;
                }
                let c = (bx + x) * h + bz + z;
                for y in 1..=3 {
                    if l.shape.get(x, y, z) {
                        layers[c] |= 1 << y;
                    }
                }
                owners[c] |= 1 << i;
            }
        }
    }
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if layers[start] == 0 || seen[start] {
            continue;
        }
        let mut comp = Component {
            min_x: i32::MAX,
            min_z: i32::MAX,
            max_x: i32::MIN,
            max_z: i32::MIN,
            ..Default::default()
        };
        let mut owner_bits = 0u64;
        seen[start] = true;
        stack.push(start);
        while let Some(c) = stack.pop() {
            let (cx, cz) = (c / h, c % h);
            comp.area += 1;
            comp.volume += layers[c].count_ones();
            owner_bits |= owners[c];
            let (bx, bz) = (x0 + cx as i32, z0 + cz as i32);
            comp.min_x = comp.min_x.min(bx);
            comp.min_z = comp.min_z.min(bz);
            comp.max_x = comp.max_x.max(bx);
            comp.max_z = comp.max_z.max(bz);
            let mut push = |n: usize| {
                if layers[n] != 0 && !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            };
            if cx > 0 {
                push(c - h);
            }
            if cx + 1 < w {
                push(c + h);
            }
            if cz > 0 {
                push(c - 1);
            }
            if cz + 1 < h {
                push(c + 1);
            }
        }
        comp.lakes = (0..lakes.len()).filter(|i| owner_bits >> i & 1 != 0).collect();
        out.push(comp);
    }
    out.sort_by(|a, b| b.area.cmp(&a.area).then(b.volume.cmp(&a.volume)));
    out
}

/// Text picture of the union footprint (`#` lava, digits = how many lakes overlap).
pub fn picture(lakes: &[PlacedLake], comp: &Component) -> String {
    let mut s = String::new();
    for z in comp.min_z - 1..=comp.max_z + 1 {
        for x in comp.min_x - 1..=comp.max_x + 1 {
            let mut n = 0;
            for &i in &comp.lakes {
                let l = &lakes[i];
                let (lx, lz) = (x - l.x0(), z - l.z0());
                if (0..16).contains(&lx) && (0..16).contains(&lz) && l.shape.get(lx as usize, LAVA_TOP, lz as usize) {
                    n += 1;
                }
            }
            s.push(match n {
                0 => '.',
                1 => '#',
                n => char::from_digit(n.min(9), 10).unwrap(),
            });
        }
        s.push('\n');
    }
    s
}

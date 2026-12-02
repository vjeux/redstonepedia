//! `DensityVolume`: a box of sample points, `size` points per axis from `min` with `step`
//! blocks between points; buffers are indexed y fastest, then x, then z.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub size_x: i32,
    pub size_y: i32,
    pub size_z: i32,
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub step_x: i32,
    pub step_y: i32,
    pub step_z: i32,
}

impl Volume {
    #[allow(clippy::too_many_arguments)]
    pub fn new(size_x: i32, size_y: i32, size_z: i32, min_x: i32, min_y: i32, min_z: i32, step_x: i32, step_y: i32, step_z: i32) -> Volume {
        assert!(size_x > 0 && size_y > 0 && size_z > 0, "Size must be positive, was: {size_x}x{size_y}x{size_z}");
        assert!(step_x > 0 && step_y > 0 && step_z > 0, "Step must be positive");
        Volume { size_x, size_y, size_z, min_x, min_y, min_z, step_x, step_y, step_z }
    }

    pub fn blocks(size_x: i32, size_y: i32, size_z: i32, min_x: i32, min_y: i32, min_z: i32) -> Volume {
        Volume::new(size_x, size_y, size_z, min_x, min_y, min_z, 1, 1, 1)
    }

    #[inline(always)]
    pub fn index(&self, x: i32, y: i32, z: i32) -> usize {
        (y + (x + z * self.size_x) * self.size_y) as usize
    }

    #[inline(always)]
    pub fn block_x(&self, x: i32) -> i32 {
        self.min_x + x * self.step_x
    }

    #[inline(always)]
    pub fn block_y(&self, y: i32) -> i32 {
        self.min_y + y * self.step_y
    }

    #[inline(always)]
    pub fn block_z(&self, z: i32) -> i32 {
        self.min_z + z * self.step_z
    }

    pub fn max_block_x(&self) -> i32 {
        self.min_x + self.size_x * self.step_x - 1
    }

    pub fn max_block_y(&self) -> i32 {
        self.min_y + self.size_y * self.step_y - 1
    }

    pub fn max_block_z(&self) -> i32 {
        self.min_z + self.size_z * self.step_z - 1
    }

    #[inline(always)]
    pub fn size(&self) -> usize {
        (self.size_x * self.size_y * self.size_z) as usize
    }

    /// `DensityVolume.indexOfBlock` (None for -1).
    #[inline]
    pub fn index_of_block(&self, bx: i32, by: i32, bz: i32) -> Option<usize> {
        let rx = bx.wrapping_sub(self.min_x);
        let ry = by.wrapping_sub(self.min_y);
        let rz = bz.wrapping_sub(self.min_z);
        if self.step_x == 1 && self.step_y == 1 && self.step_z == 1 {
            if rx >= 0 && ry >= 0 && rz >= 0 && rx < self.size_x && ry < self.size_y && rz < self.size_z {
                return Some(self.index(rx, ry, rz));
            }
        } else if rx >= 0
            && ry >= 0
            && rz >= 0
            && rx < self.size_x * self.step_x
            && ry < self.size_y * self.step_y
            && rz < self.size_z * self.step_z
            && rx.rem_euclid(self.step_x) == 0
            && ry.rem_euclid(self.step_y) == 0
            && rz.rem_euclid(self.step_z) == 0
        {
            return Some(self.index(rx.div_euclid(self.step_x), ry.div_euclid(self.step_y), rz.div_euclid(self.step_z)));
        }
        None
    }
}

//! A 3D scalar volume (medical scan) for volume rendering.

/// Voxels in x-fastest order (`x + dims[0] * (y + dims[1] * z)`), in the data's own units:
/// Hounsfield units for CT, raw intensities otherwise.
#[derive(Clone, Debug)]
pub struct VolumeData {
    pub dims: [usize; 3],
    /// Voxel size in mm (x, y, z).
    pub spacing: [f64; 3],
    pub values: Vec<f32>,
    /// Values are CT Hounsfield units (enables the CT presets' fixed thresholds).
    pub hounsfield: bool,
    /// Row index grows upwards (NIfTI, VTK); DICOM rows grow downwards.
    pub y_up: bool,
    /// What the volume came from, e.g. "361 DICOM slices".
    pub description: String,
}

impl VolumeData {
    /// World-space extent: voxel centers from 0 to `(dims - 1) * spacing` (mm).
    pub fn bounds(&self) -> [[f64; 2]; 3] {
        [0, 1, 2].map(|i| [0.0, (self.dims[i].max(1) - 1) as f64 * self.spacing[i]])
    }

    /// Smallest and largest finite value.
    pub fn range(&self) -> (f32, f32) {
        let (lo, hi) = self
            .values
            .iter()
            .filter(|v| v.is_finite())
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &v| {
                (lo.min(v), hi.max(v))
            });
        if lo <= hi { (lo, hi) } else { (0.0, 1.0) }
    }

    /// The `q` quantile (0..1) of the finite values, from an even sample of at most ~1M.
    pub fn quantile(&self, q: f64) -> f32 {
        let stride = (self.values.len() / 1_000_000).max(1);
        let mut sample: Vec<f32> = self
            .values
            .iter()
            .step_by(stride)
            .copied()
            .filter(|v| v.is_finite())
            .collect();
        if sample.is_empty() {
            return 0.0;
        }
        let i = ((sample.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
        *sample.select_nth_unstable_by(i, f32::total_cmp).1
    }

    /// Halve the resolution along each axis whose size exceeds what fits in `max_voxels`
    /// (averaging 2 voxels per halved axis), so huge scans fit in GPU memory.
    pub fn downsampled_to(self, max_voxels: usize) -> Self {
        let mut v = self;
        while v.dims.iter().product::<usize>() > max_voxels {
            // Halve the axis with the finest spacing relative to its length first: the
            // largest dimension.
            let axis = (0..3).max_by_key(|&i| v.dims[i]).unwrap_or(0);
            if v.dims[axis] < 2 {
                break;
            }
            v = v.halve(axis);
        }
        v
    }

    fn halve(&self, axis: usize) -> Self {
        let [nx, ny, nz] = self.dims;
        let mut dims = self.dims;
        dims[axis] = self.dims[axis] / 2;
        let mut out = Vec::with_capacity(dims.iter().product());
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    let mut p = [x, y, z];
                    p[axis] *= 2;
                    let a = self.values[p[0] + nx * (p[1] + ny * p[2])];
                    p[axis] += 1;
                    let b = self.values[p[0] + nx * (p[1] + ny * p[2])];
                    out.push((a + b) * 0.5);
                }
            }
        }
        let _ = nz;
        let mut spacing = self.spacing;
        spacing[axis] *= 2.0;
        Self {
            dims,
            spacing,
            values: out,
            hounsfield: self.hounsfield,
            y_up: self.y_up,
            description: self.description.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_quantiles_and_downsampling() {
        let dims = [4, 3, 2];
        let values: Vec<f32> = (0..24).map(|i| i as f32).collect();
        let v = VolumeData {
            dims,
            spacing: [0.5, 1.0, 2.0],
            values,
            hounsfield: false,
            y_up: true,
            description: String::new(),
        };
        assert_eq!(v.bounds(), [[0.0, 1.5], [0.0, 2.0], [0.0, 2.0]]);
        assert_eq!(v.range(), (0.0, 23.0));
        assert_eq!(v.quantile(0.0), 0.0);
        assert_eq!(v.quantile(1.0), 23.0);
        let d = v.downsampled_to(12);
        assert_eq!(d.dims, [2, 3, 2]);
        assert_eq!(d.spacing, [1.0, 1.0, 2.0]);
        // (0 + 1) / 2 and (2 + 3) / 2 on the first row.
        assert_eq!(&d.values[..2], &[0.5, 2.5]);
    }
}

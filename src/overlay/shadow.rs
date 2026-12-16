//! Drop shadows under the panel's floating surfaces (dropdown lists and
//! tooltips), worked out per device pixel. No Direct2D here: `render.rs`
//! turns the alpha into an image, caches it and draws it.

use super::theme::Rect;

/// A drop shadow as CSS `box-shadow: 0 <dy> <blur> rgba(0,0,0,<alpha>)`
/// draws it: the surface's shape moved down `dy`, blurred with a Gaussian
/// of standard deviation `blur / 2`.
#[derive(Clone, Copy)]
pub struct Shadow {
    pub dy: f32,
    pub blur: f32,
    pub alpha: f32,
}

/// Under a dropdown list: a wide, soft shadow and a tight one where it
/// meets the panel (`0 8px 24px rgba(0,0,0,.35), 0 1px 2px rgba(0,0,0,.3)`).
pub const LIST_SHADOW: [Shadow; 2] = [
    Shadow { dy: 8.0, blur: 24.0, alpha: 0.35 },
    Shadow { dy: 1.0, blur: 2.0, alpha: 0.3 },
];
/// Tooltips float lower over the panel than lists do: the same shadow,
/// smaller.
pub const TOOLTIP_SHADOW: [Shadow; 2] = [
    Shadow { dy: 4.0, blur: 12.0, alpha: 0.3 },
    Shadow { dy: 1.0, blur: 2.0, alpha: 0.3 },
];

/// The device pixels a shadow image covers: `w` x `h`, the first one's
/// top-left corner at (`x`, `y`) DIPs, each `px` DIPs wide.
pub struct PixelGrid {
    pub w: u32,
    pub h: u32,
    pub x: f32,
    pub y: f32,
    pub px: f32,
}

/// How far `shadows` reach past the surface: out to three standard
/// deviations. Past that a shadow is under 0.2% of its alpha, less than a
/// grey level.
pub fn reach(shadows: &[Shadow]) -> f32 {
    shadows.iter().map(|s| 1.5 * s.blur + s.dy.abs()).fold(0.0, f32::max)
}

/// The alpha of `shadows` under the rounded rectangle `r`, for each pixel
/// of `grid`, row by row. Computed exactly, it falls off evenly to
/// nothing, with no steps and no outer edge.
pub fn alpha(r: Rect, radius: f32, shadows: &[Shadow], grid: &PixelGrid) -> Vec<u8> {
    let (w, h) = (grid.w as usize, grid.h as usize);
    let center = |i: usize, origin: f32| origin + (i as f32 + 0.5) * grid.px;
    let mut clear = vec![1.0f32; w * h];
    for s in shadows {
        let sigma = (s.blur / 2.0).max(0.01);
        let moved = r.offset_y(s.dy);
        if sigma >= radius {
            // Much wider than the corners: blur the shape as a plain
            // rectangle, which separates into a column factor times a
            // row factor.
            let cover = |p: f32, lo: f32, hi: f32| phi((p - lo) / sigma) - phi((p - hi) / sigma);
            let xs: Vec<f32> = (0..w).map(|i| cover(center(i, grid.x), moved.x, moved.right())).collect();
            let ys: Vec<f32> = (0..h).map(|j| cover(center(j, grid.y), moved.y, moved.bottom())).collect();
            for (j, fy) in ys.iter().enumerate() {
                for (i, fx) in xs.iter().enumerate() {
                    clear[j * w + i] *= 1.0 - s.alpha * fx * fy;
                }
            }
        } else {
            // Tighter than the corners: the falloff across the rounded
            // edge, by distance from it. Past three standard deviations it
            // is flat (under 0.2% of its alpha off), so only that band
            // needs the error function.
            for j in 0..h {
                for i in 0..w {
                    let d = rounded_distance(moved, radius, center(i, grid.x), center(j, grid.y));
                    let a = if d > 3.0 * sigma {
                        continue;
                    } else if d < -3.0 * sigma {
                        s.alpha
                    } else {
                        s.alpha * phi(-d / sigma)
                    };
                    clear[j * w + i] *= 1.0 - a;
                }
            }
        }
    }
    clear.iter().map(|c| ((1.0 - c) * 255.0).round().clamp(0.0, 255.0) as u8).collect()
}

/// Signed distance from (x, y) to the edge of the rounded rectangle `r`:
/// negative inside.
fn rounded_distance(r: Rect, radius: f32, x: f32, y: f32) -> f32 {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let qx = (x - (r.x + r.w / 2.0)).abs() - (r.w / 2.0 - radius);
    let qy = (y - r.center_y()).abs() - (r.h / 2.0 - radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// The standard normal distribution's cumulative function.
fn phi(x: f32) -> f32 {
    0.5 * erfc(-x / std::f32::consts::SQRT_2)
}

/// The complementary error function (Abramowitz and Stegun 7.1.26,
/// accurate to about 1e-7: far below one grey level).
fn erfc(x: f32) -> f32 {
    let z = x.abs() as f64;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t * (0.254_829_592 + t * (-0.284_496_736 + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let tail = (poly * (-z * z).exp()) as f32;
    if x >= 0.0 { tail } else { 2.0 - tail }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_shadow_falls_off_evenly_to_nothing() {
        // A 200 x 100 list at 100%, its area outset by the shadow's reach.
        let r = Rect::new(100.0, 100.0, 200.0, 100.0);
        let area = r.outset(reach(&LIST_SHADOW));
        let grid = PixelGrid { w: area.w as u32, h: area.h as u32, x: area.x, y: area.y, px: 1.0 };
        let a = alpha(r, 8.0, &LIST_SHADOW, &grid);
        assert_eq!(a.len(), (grid.w * grid.h) as usize);
        // Down the middle column, from the list's bottom edge outwards:
        // never darker further out, and gone by the edge of the area.
        let x = grid.w as usize / 2;
        let below: Vec<u8> = ((r.bottom() - area.y) as usize..grid.h as usize).map(|y| a[y * grid.w as usize + x]).collect();
        assert!(below.windows(2).all(|p| p[1] <= p[0]), "{below:?}");
        assert!(below[0] > 60 && *below.last().unwrap() <= 1, "{below:?}");
        // Left and right mirror each other.
        let row = (r.center_y() - area.y) as usize * grid.w as usize;
        assert_eq!(a[row + 30], a[row + grid.w as usize - 31]);
    }
}

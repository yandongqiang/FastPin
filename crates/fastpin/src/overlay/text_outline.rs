//! Text outline by alpha dilation (N2).
//!
//! The export used to paint a text outline by blitting the outline-coloured
//! glyph raster eight times at `(±r, 0)`, `(0, ±r)` and `(±r, ±r)`. For
//! `r >= 2` that leaves notches between the copies on thin strokes, and with a
//! semi-transparent outline colour the copies compound where they overlap.
//! Here the raster's alpha is dilated once by a round disk of radius `r`
//! (each output pixel takes the strongest coverage within `r`), tinted with
//! the outline colour and composited once. Pure, platform independent.

/// Disk offsets of radius `r`: `dx² + dy² <= r² + r`. The `+ r` keeps the
/// diagonal neighbours at `r = 1` (the old 3×3 ring) and gives a visibly round
/// edge for larger radii.
pub(crate) fn disk_offsets(r: i32) -> Vec<(i32, i32)> {
    let r = r.max(0);
    let limit = r * r + r;
    let mut out = Vec::new();
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= limit {
                out.push((dx, dy));
            }
        }
    }
    out
}

/// Dilates the alpha channel of a tight premultiplied BGRA raster (`w*4`
/// stride) by a disk of radius `r`. Returns the alpha mask and its size,
/// which is the raster grown by `r` on every side (its origin sits `r` px up
/// and left of the raster's).
pub(crate) fn dilate_alpha(px: &[u8], w: u32, h: u32, r: i32) -> (Vec<u8>, u32, u32) {
    let r = r.max(0);
    let ow = w + 2 * r as u32;
    let oh = h + 2 * r as u32;
    let mut out = vec![0u8; ow as usize * oh as usize];
    let disk = disk_offsets(r);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let a = px[(y as usize * w as usize + x as usize) * 4 + 3];
            if a == 0 {
                continue;
            }
            // Scatter: sparse glyph rasters keep this well below w*h*disk.
            for &(dx, dy) in &disk {
                let i = (y + r + dy) as usize * ow as usize + (x + r + dx) as usize;
                if out[i] < a {
                    out[i] = a;
                }
            }
        }
    }
    (out, ow, oh)
}

/// Premultiplied BGRA layer of `argb`'s colour at the mask's coverage. The
/// mask already carries the colour's own alpha when it was dilated from a
/// raster drawn in that colour, so only the RGB is applied here.
pub(crate) fn tint(mask: &[u8], argb: u32) -> Vec<u8> {
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    let mul = |c: u32, a: u32| ((c * a + 127) / 255) as u8;
    let mut out = Vec::with_capacity(mask.len() * 4);
    for &a in mask {
        let a = a as u32;
        out.extend_from_slice(&[mul(b, a), mul(g, a), mul(r, a), a as u8]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old export: eight source-over copies of `px` onto a transparent
    /// canvas grown by `r`, alpha only.
    fn eight_copies(px: &[u8], w: u32, h: u32, r: i32) -> Vec<u8> {
        let ow = w + 2 * r as u32;
        let oh = h + 2 * r as u32;
        let mut out = vec![0f64; (ow * oh) as usize];
        for (dx, dy) in [
            (r, 0),
            (-r, 0),
            (0, r),
            (0, -r),
            (r, r),
            (r, -r),
            (-r, r),
            (-r, -r),
        ] {
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let a = px[(y as usize * w as usize + x as usize) * 4 + 3] as f64 / 255.0;
                    if a == 0.0 {
                        continue;
                    }
                    let i = ((y + r + dy) as u32 * ow + (x + r + dx) as u32) as usize;
                    out[i] = a + out[i] * (1.0 - a);
                }
            }
        }
        out.iter().map(|a| (a * 255.0).round() as u8).collect()
    }

    /// Synthetic anti-aliased "glyph": a ring and a thin diagonal stroke, the
    /// shapes where eight copies leave notches.
    fn glyph(w: u32, h: u32, alpha: f64) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        let (cx, cy) = (w as f64 * 0.35, h as f64 / 2.0);
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
                let ring = ((fx - cx).hypot(fy - cy) - h as f64 * 0.3).abs();
                let diag = ((fx - w as f64 * 0.6) - (fy - 2.0)).abs() / 2f64.sqrt();
                let d = ring.min(if fx > w as f64 * 0.6 { diag } else { f64::MAX });
                let cov = (1.5 - d).clamp(0.0, 1.0);
                px[((y * w + x) * 4 + 3) as usize] = (cov * alpha * 255.0).round() as u8;
            }
        }
        px
    }

    #[test]
    fn radius_one_disk_is_the_old_three_by_three_ring() {
        let d = disk_offsets(1);
        assert_eq!(d.len(), 9);
        let r2 = disk_offsets(2);
        assert!(!r2.contains(&(2, 2)) && r2.contains(&(2, 1)) && r2.contains(&(1, 1)));
    }

    #[test]
    fn dilation_covers_the_glyph_and_grows_by_r() {
        let (w, h) = (40u32, 24u32);
        let px = glyph(w, h, 1.0);
        for r in 1..=6 {
            let (mask, ow, oh) = dilate_alpha(&px, w, h, r);
            assert_eq!((ow, oh), (w + 2 * r as u32, h + 2 * r as u32));
            for y in 0..h {
                for x in 0..w {
                    let a = px[((y * w + x) * 4 + 3) as usize];
                    let m = mask[((y + r as u32) * ow + x + r as u32) as usize];
                    assert!(m >= a, "dilation lost coverage at r={r}");
                }
            }
        }
    }

    #[test]
    fn dilation_fills_the_notches_eight_copies_leave() {
        // A single opaque pixel: eight copies at r = 4 light exactly eight
        // isolated pixels; the disk lights a full round blob.
        let mut px = vec![0u8; 4];
        px[3] = 255;
        let old = eight_copies(&px, 1, 1, 4);
        let (new, _, _) = dilate_alpha(&px, 1, 1, 4);
        assert_eq!(old.iter().filter(|a| **a > 0).count(), 8);
        assert_eq!(
            new.iter().filter(|a| **a > 0).count(),
            disk_offsets(4).len()
        );
    }

    /// Old vs new on the synthetic glyph: report how far apart they are. At
    /// r = 1 the shapes are the same ring (only AA compounding differs);
    /// larger radii differ where the old copies left gaps.
    #[test]
    fn old_vs_new_outline_difference_is_reported() {
        let (w, h) = (48u32, 28u32);
        for alpha in [1.0, 0.5] {
            let px = glyph(w, h, alpha);
            for r in 1..=6 {
                let old = eight_copies(&px, w, h, r);
                let (new, _, _) = dilate_alpha(&px, w, h, r);
                let diffs: Vec<i32> = old
                    .iter()
                    .zip(&new)
                    .map(|(a, b)| *b as i32 - *a as i32)
                    .collect();
                let max = diffs.iter().map(|d| d.abs()).max().unwrap();
                let changed = diffs.iter().filter(|d| **d != 0).count();
                let gained = diffs.iter().filter(|d| **d > 0).count();
                println!(
                    "alpha={alpha} r={r}: max |diff|={max}, changed px={changed}/{} (gained {gained})",
                    old.len()
                );
            }
        }
    }

    /// What the user sees: white fill over a black outline on a mid-grey
    /// background, old vs new. Reported per radius (luma 0..255).
    #[test]
    fn composited_old_vs_new_is_reported() {
        let (w, h) = (48u32, 28u32);
        let px = glyph(w, h, 1.0);
        for r in 1..=6 {
            let ow = w + 2 * r as u32;
            let old = eight_copies(&px, w, h, r);
            let (new, _, _) = dilate_alpha(&px, w, h, r);
            let shade = |outline: &[u8], i: usize| -> f64 {
                let (x, y) = ((i as u32 % ow) as i32 - r, (i as u32 / ow) as i32 - r);
                let fill = if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                    px[((y as u32 * w + x as u32) * 4 + 3) as usize] as f64 / 255.0
                } else {
                    0.0
                };
                let o = outline[i] as f64 / 255.0;
                let under = 128.0 * (1.0 - o); // black outline over grey
                255.0 * fill + under * (1.0 - fill)
            };
            let mut max = 0.0f64;
            let mut changed = 0;
            for i in 0..old.len() {
                let d = (shade(&new, i) - shade(&old, i)).abs();
                if d >= 1.0 {
                    changed += 1;
                }
                max = max.max(d);
            }
            println!(
                "composited r={r}: max |diff|={max:.0}, visibly changed px={changed}/{}",
                old.len()
            );
        }
    }

    #[test]
    fn tint_premultiplies_the_colour() {
        let layer = tint(&[0, 255, 128], 0xFF_10_80_FF);
        assert_eq!(&layer[0..4], &[0, 0, 0, 0]);
        assert_eq!(&layer[4..8], &[0xFF, 0x80, 0x10, 255]);
        assert_eq!(&layer[8..12], &[128, 64, 8, 128]);
    }
}

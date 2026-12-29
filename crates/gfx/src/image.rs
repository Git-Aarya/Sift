use std::sync::atomic::{AtomicU64, Ordering};

/// A picture in premultiplied BGRA, the layout GDI and DWM use.
pub struct Bitmap {
    pub w: u32,
    pub h: u32,
    pub px: Box<[u32]>,
    /// Never reused, so two frames can tell whether they show the same picture.
    pub id: u64,
}

impl Bitmap {
    pub fn new(w: u32, h: u32, px: Box<[u32]>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        assert_eq!(px.len(), w as usize * h as usize);
        Self { w, h, px, id: NEXT.fetch_add(1, Ordering::Relaxed) }
    }
    pub fn bytes(&self) -> usize {
        self.px.len() * 4
    }
    /// The largest size with the same proportions that fits, never larger than the picture itself.
    pub fn fit(&self, max_w: f32, max_h: f32) -> (f32, f32) {
        let k = (max_w / self.w as f32).min(max_h / self.h as f32).min(1.0);
        (self.w as f32 * k, self.h as f32 * k)
    }

    /// Resizes by averaging every source pixel under each result pixel, which keeps small
    /// thumbnails sharp without the shimmer of sampling only a few points.
    pub fn resized(&self, w: u32, h: u32) -> Bitmap {
        let (w, h) = (w.max(1), h.max(1));
        if self.w == 0 || self.h == 0 {
            return Bitmap::new(w, h, vec![0; w as usize * h as usize].into());
        }
        if (w, h) == (self.w, self.h) {
            return Bitmap::new(w, h, self.px.clone());
        }
        // Across first, then down, so the cost grows with w + h of the kernel and not w * h.
        let xs = spans(self.w, w);
        let ys = spans(self.h, h);
        let mut mid = vec![[0f32; 4]; w as usize * self.h as usize];
        for y in 0..self.h as usize {
            let src = &self.px[y * self.w as usize..][..self.w as usize];
            for (x, (at, ws)) in xs.iter().enumerate() {
                let mut acc = [0f32; 4];
                for (i, k) in ws.iter().enumerate() {
                    let p = src[at + i];
                    acc[0] += (p & 255) as f32 * k;
                    acc[1] += (p >> 8 & 255) as f32 * k;
                    acc[2] += (p >> 16 & 255) as f32 * k;
                    acc[3] += (p >> 24) as f32 * k;
                }
                mid[y * w as usize + x] = acc;
            }
        }
        let mut out = vec![0u32; w as usize * h as usize].into_boxed_slice();
        for (y, (at, ws)) in ys.iter().enumerate() {
            for x in 0..w as usize {
                let mut acc = [0.5f32; 4];
                for (i, k) in ws.iter().enumerate() {
                    let p = &mid[(at + i) * w as usize + x];
                    for c in 0..4 {
                        acc[c] += p[c] * k;
                    }
                }
                out[y * w as usize + x] = (acc[3] as u32).min(255) << 24 | (acc[2] as u32).min(255) << 16 | (acc[1] as u32).min(255) << 8 | (acc[0] as u32).min(255);
            }
        }
        Bitmap::new(w, h, out)
    }
}

/// For each result pixel: the first source pixel it covers and a weight for each one, summing to 1.
fn spans(from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
    let k = from as f32 / to as f32;
    (0..to)
        .map(|i| {
            if k >= 1.0 {
                let (a, b) = (i as f32 * k, ((i + 1) as f32 * k).min(from as f32));
                let first = a as usize;
                let last = (b.ceil() as usize).clamp(first + 1, from as usize);
                let mut ws: Vec<f32> = (first..last).map(|s| (b.min(s as f32 + 1.0) - a.max(s as f32)).max(0.0)).collect();
                let sum: f32 = ws.iter().sum();
                ws.iter_mut().for_each(|w| *w /= sum);
                (first, ws)
            } else {
                // Enlarging: blend the two nearest pixels.
                let c = ((i as f32 + 0.5) * k - 0.5).clamp(0.0, from as f32 - 1.0);
                let first = c as usize;
                if first + 1 < from as usize {
                    let t = c - first as f32;
                    (first, vec![1.0 - t, t])
                } else {
                    (first, vec![1.0])
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_empty() {
        for (w, h) in [(0, 0), (1, 0), (0, 1)] {
            let b = Bitmap::new(w, h, vec![].into());
            assert_eq!(&*b.resized(3, 1).px, &[0; 3]);
        }
    }

    #[test]
    fn resizing_keeps_flat_colour_flat() {
        let b = Bitmap::new(37, 21, vec![0xff10_2030; 37 * 21].into());
        for (w, h) in [(5, 5), (37, 21), (90, 64), (1, 1)] {
            let r = b.resized(w, h);
            assert!(r.px.iter().all(|&p| p == 0xff10_2030), "{w}x{h}: {:x}", r.px[0]);
        }
    }

    #[test]
    fn fit_never_enlarges() {
        let b = Bitmap::new(100, 50, vec![0; 5000].into());
        assert_eq!(b.fit(400.0, 400.0), (100.0, 50.0));
        assert_eq!(b.fit(50.0, 400.0), (50.0, 25.0));
    }
}

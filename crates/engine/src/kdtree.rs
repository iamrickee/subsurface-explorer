//! A static 2-D k-d tree for k-nearest-neighbour queries (local kriging and
//! IDW neighbourhoods). Built once per fitted surface; queries are read-only,
//! so one tree serves many threads.

#[derive(Clone, Debug)]
pub struct KdTree<const D: usize = 2> {
    pts: Vec<[f64; D]>,
    /// Point indices in tree order: node `m` of a slice is its median.
    idx: Vec<u32>,
}

impl<const D: usize> KdTree<D> {
    pub fn new(pts: &[[f64; D]]) -> Self {
        let mut idx: Vec<u32> = (0..pts.len() as u32).collect();
        build(pts, &mut idx, 0);
        Self {
            pts: pts.to_vec(),
            idx,
        }
    }

    pub fn len(&self) -> usize {
        self.pts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    pub fn point(&self, i: usize) -> [f64; D] {
        self.pts[i]
    }

    /// The `k` nearest points to `q` as (index, squared distance), nearest first.
    pub fn nearest(&self, q: [f64; D], k: usize, out: &mut Vec<(usize, f64)>) {
        out.clear();
        if k == 0 || self.pts.is_empty() {
            return;
        }
        let k = k.min(self.pts.len());
        self.search(&self.idx, 0, q, k, out);
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
    }

    /// `out` is kept as an unsorted list of at most k; its worst is found by scan
    /// (k is small, ~10-30, so this beats a heap).
    fn search(
        &self,
        slice: &[u32],
        depth: usize,
        q: [f64; D],
        k: usize,
        out: &mut Vec<(usize, f64)>,
    ) {
        if slice.is_empty() {
            return;
        }
        let m = slice.len() / 2;
        let i = slice[m] as usize;
        let p = self.pts[i];
        let d2: f64 = (0..D).map(|a| (p[a] - q[a]).powi(2)).sum();
        if out.len() < k {
            out.push((i, d2));
        } else {
            let (w, wd) = worst(out);
            if d2 < wd {
                out[w] = (i, d2);
            }
        }
        let axis = depth % D;
        let diff = q[axis] - p[axis];
        let (near, far) = if diff < 0.0 {
            (&slice[..m], &slice[m + 1..])
        } else {
            (&slice[m + 1..], &slice[..m])
        };
        self.search(near, depth + 1, q, k, out);
        if out.len() < k || diff * diff < worst(out).1 {
            self.search(far, depth + 1, q, k, out);
        }
    }
}

fn worst(v: &[(usize, f64)]) -> (usize, f64) {
    let mut w = (0, v[0].1);
    for (j, e) in v.iter().enumerate().skip(1) {
        if e.1 > w.1 {
            w = (j, e.1);
        }
    }
    w
}

fn build<const D: usize>(pts: &[[f64; D]], idx: &mut [u32], depth: usize) {
    if idx.len() <= 1 {
        return;
    }
    let axis = depth % D;
    let m = idx.len() / 2;
    idx.select_nth_unstable_by(m, |&a, &b| {
        pts[a as usize][axis].total_cmp(&pts[b as usize][axis])
    });
    let (lo, hi) = idx.split_at_mut(m);
    build(pts, lo, depth + 1);
    build(pts, &mut hi[1..], depth + 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    #[test]
    fn matches_brute_force() {
        let mut r = Rng::new(7);
        let pts: Vec<[f64; 2]> = (0..2000)
            .map(|_| [r.uniform() * 1000.0, r.uniform() * 500.0])
            .collect();
        let t = KdTree::new(&pts);
        let mut out = Vec::new();
        for _ in 0..200 {
            let q = [r.uniform() * 1200.0 - 100.0, r.uniform() * 600.0 - 50.0];
            for k in [1, 5, 24] {
                t.nearest(q, k, &mut out);
                let mut bf: Vec<f64> = pts
                    .iter()
                    .map(|p| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2))
                    .collect();
                bf.sort_by(f64::total_cmp);
                let got: Vec<f64> = out.iter().map(|e| e.1).collect();
                assert_eq!(got, bf[..k].to_vec());
            }
        }
    }

    #[test]
    fn small_and_duplicate_inputs() {
        let t = KdTree::new(&[[1.0, 1.0], [1.0, 1.0], [2.0, 2.0]]);
        let mut out = Vec::new();
        t.nearest([0.0, 0.0], 10, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].0, 2);
        KdTree::new(&[]).nearest([0.0, 0.0], 3, &mut out);
        assert!(out.is_empty());
    }
}

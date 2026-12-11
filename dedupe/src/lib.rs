use std::borrow::Cow;

use image::DynamicImage;

const STICKER_SIZE: u32 = 512;
const CHANNELS: [(f32, f32, f32); 4] = [(1.0, 4.0, 7.0), (3.0, 1.0, 8.0), (3.0, 1.0, 8.0), (1.0, 4.0, 7.0)];
const MAX_NOISE: f32 = 20.0;
const MAX_PEAK_RATIO: f32 = 6.5;
const BLOCK: usize = 4;
const WIDE_SIGMA: f32 = 2.0;

#[derive(Debug, thiserror::Error)]
#[error("sticker image is {width}x{height}, expected 512 px on its longer side")]
pub struct UnexpectedSize {
    pub width: u32,
    pub height: u32,
}

pub fn same_image(a: &DynamicImage, b: &DynamicImage) -> Result<bool, UnexpectedSize> {
    for img in [a, b] {
        if img.width().max(img.height()) != STICKER_SIZE {
            return Err(UnexpectedSize { width: img.width(), height: img.height() });
        }
    }
    if (a.width(), a.height()) != (b.width(), b.height()) {
        return Ok(false);
    }
    let (w, h) = (a.width() as usize, a.height() as usize);
    let (a, b) = (planes(a), planes(b));
    let visible: Vec<bool> = a[3].iter().zip(&b[3]).map(|(x, y)| x.max(*y) > 0.0).collect();
    Ok(CHANNELS.iter().enumerate().all(|(c, &(sigma, floor, wide))| {
        let d: Vec<f32> = a[c].iter().zip(&b[c]).map(|(x, y)| x - y).collect();
        if wide_peak(&d, &visible, w, h) >= wide {
            return false;
        }
        let mut v: Vec<f32> = blur(&d, w, h, sigma)
            .into_iter()
            .zip(&visible)
            .filter(|(_, v)| **v)
            .map(|(x, _)| x.abs())
            .collect();
        if v.is_empty() {
            return true;
        }
        let p90 = (v.len() - 1) * 9 / 10;
        let (_, noise, above) = v.select_nth_unstable_by(p90, f32::total_cmp);
        let noise = *noise;
        let peak = above.iter().copied().fold(noise, f32::max);
        noise < MAX_NOISE && peak / (noise + floor) < MAX_PEAK_RATIO
    }))
}

fn planes(img: &DynamicImage) -> [Vec<f32>; 4] {
    let img = img.as_rgba8().map_or_else(|| Cow::Owned(img.to_rgba8()), Cow::Borrowed);
    let n = img.len() / 4;
    let [mut y, mut cb, mut cr, mut al] = std::array::from_fn(|_| vec![0.0; n]);
    let out = y.iter_mut().zip(&mut cb).zip(&mut cr).zip(&mut al);
    for (px, (((y, cb), cr), al)) in img.as_raw().as_chunks::<4>().0.iter().zip(out) {
        let a = f32::from(px[3]) / 255.0;
        let (r, g, b) = (f32::from(px[0]) * a, f32::from(px[1]) * a, f32::from(px[2]) * a);
        *y = 0.114f32.mul_add(b, 0.587f32.mul_add(g, 0.299 * r));
        *cb = 0.5f32.mul_add(b, 0.3313f32.mul_add(-g, -0.1687 * r));
        *cr = 0.0813f32.mul_add(-b, 0.4187f32.mul_add(-g, 0.5 * r));
        *al = f32::from(px[3]);
    }
    [y, cb, cr, al]
}

#[expect(clippy::cast_possible_truncation)]
fn wide_peak(d: &[f32], visible: &[bool], w: usize, h: usize) -> f32 {
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    let (mut sum, mut count, mut seen) = (vec![0.0; bw * bh], vec![0u8; bw * bh], vec![false; bw * bh]);
    for (y, (row, vis)) in d.chunks_exact(w).zip(visible.chunks_exact(w)).enumerate() {
        let i = y / BLOCK * bw;
        let blocks = sum[i..i + bw]
            .iter_mut()
            .zip(&mut count[i..i + bw])
            .zip(&mut seen[i..i + bw]);
        for (((sum, count), seen), (row, vis)) in blocks.zip(row.chunks(BLOCK).zip(vis.chunks(BLOCK))) {
            *sum += row.iter().sum::<f32>();
            *count += row.len() as u8;
            *seen |= vis.contains(&true);
        }
    }
    let mean: Vec<f32> = sum.iter().zip(&count).map(|(s, n)| s / f32::from(*n)).collect();
    blur(&mean, bw, bh, WIDE_SIGMA)
        .into_iter()
        .zip(&seen)
        .filter(|(_, s)| **s)
        .fold(0.0, |m, (x, _)| x.abs().max(m))
}

fn blur(v: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let r = (3.0 * sigma).ceil() as usize;
    #[expect(clippy::cast_precision_loss)]
    let k: Vec<f32> = (0..=r)
        .map(|i| (-((i * i) as f32) / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum = 2.0f32.mul_add(k[1..].iter().sum::<f32>(), k[0]);
    let k: Vec<f32> = k.iter().map(|x| x / sum).collect();
    let mut tmp = vec![0.0; w * h];
    let mut row = vec![0.0; w + 2 * r];
    for (src, dst) in v.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        row[..r].fill(src[0]);
        row[r..r + w].copy_from_slice(src);
        row[r + w..].fill(src[w - 1]);
        add_pair(dst, &row[r..r + w], &row[r..r + w], k[0] / 2.0);
        for (j, kj) in k.iter().enumerate().skip(1) {
            add_pair(dst, &row[r - j..r - j + w], &row[r + j..r + j + w], *kj);
        }
    }
    let mut out = vec![0.0; w * h];
    let line = |y: usize| &tmp[y * w..(y + 1) * w];
    for (y, dst) in out.chunks_exact_mut(w).enumerate() {
        add_pair(dst, line(y), line(y), k[0] / 2.0);
        for (j, kj) in k.iter().enumerate().skip(1) {
            add_pair(dst, line(y.saturating_sub(j)), line((y + j).min(h - 1)), *kj);
        }
    }
    out
}

fn add_pair(dst: &mut [f32], a: &[f32], b: &[f32], k: f32) {
    for ((d, a), b) in dst.iter_mut().zip(a).zip(b) {
        *d = (a + b).mul_add(k, *d);
    }
}

#[cfg(test)]
mod tests {
    use itertools::Itertools;
    use rayon::prelude::*;
    use std::ops::Add;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;

    const TEST_CODE_TO_WORK: &str = "expect test code to work";

    #[derive(Debug)]
    struct TestStatistics {
        successful: i32,
        not_successful: i32,
        not_successful_pairs: Vec<(String, String)>,
    }

    impl Add for TestStatistics {
        type Output = Self;

        fn add(self, rhs: Self) -> Self::Output {
            Self {
                not_successful: self.not_successful + rhs.not_successful,
                successful: self.successful + rhs.successful,
                not_successful_pairs: self
                    .not_successful_pairs
                    .into_iter()
                    .chain(rhs.not_successful_pairs)
                    .collect_vec(),
            }
        }
    }

    fn get_test_resources_dir() -> PathBuf {
        let mut d = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        d.push("resources/test");
        d
    }

    fn test_case_iter(test_type: &str, expected_result: bool) -> TestStatistics {
        let mut d = get_test_resources_dir();
        d.push(test_type);

        fs::read_dir(d)
            .expect(TEST_CODE_TO_WORK)
            .collect_vec()
            .into_par_iter()
            .map(|case| {
                let case = case.expect(TEST_CODE_TO_WORK);
                compare_each(&case.path(), expected_result)
            })
            .reduce(
                || TestStatistics {
                    not_successful: 0,
                    successful: 0,
                    not_successful_pairs: vec![],
                },
                |a, b| a + b,
            )
    }

    fn compare_each(path: &Path, expected_result: bool) -> TestStatistics {
        let mut images = Vec::new();
        for file_entry in fs::read_dir(path).expect(TEST_CODE_TO_WORK) {
            let file_entry = file_entry.expect(TEST_CODE_TO_WORK);
            let buf = fs::read(file_entry.path()).expect(TEST_CODE_TO_WORK);
            let img = image::load_from_memory(&buf).expect(TEST_CODE_TO_WORK);
            images.push((file_entry.path(), img))
        }
        let mut stats = TestStatistics {
            not_successful: 0,
            successful: 0,
            not_successful_pairs: vec![],
        };
        for [a, b] in images.iter().array_combinations() {
            if same_image(&a.1, &b.1).expect(TEST_CODE_TO_WORK) == expected_result {
                stats.successful += 1;
            } else {
                stats.not_successful += 1;
                stats
                    .not_successful_pairs
                    .push((a.0.to_string_lossy().to_string(), b.0.to_string_lossy().to_string()));
            }
        }
        stats
    }

    #[test]
    fn detects_different_stickers() {
        let stats = test_case_iter("different", false);
        assert_eq!(stats.not_successful, 0, "pairs detected as same: {:?}", stats.not_successful_pairs);
    }

    #[test]
    fn detects_same_stickers() {
        let stats = test_case_iter("same", true);
        assert_eq!(stats.not_successful, 0, "pairs detected as different: {:?}", stats.not_successful_pairs);
    }

    #[test]
    fn requires_512_px_on_the_longer_side() {
        let img = |w, h| DynamicImage::new_rgba8(w, h);
        same_image(&img(320, 320), &img(320, 320)).expect_err("too small");
        assert!(same_image(&img(512, 300), &img(512, 300)).expect("comparable"));
        assert!(!same_image(&img(512, 300), &img(300, 512)).expect("comparable"));
    }
}

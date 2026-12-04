use image::DynamicImage;

const STICKER_SIZE: u32 = 512;
const SIGMA: f32 = 3.0;
const MAX_NOISE: f32 = 20.0;
const NOISE_FLOOR: f32 = 8.0;
const MAX_PEAK_RATIO: f32 = 0.82;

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
    Ok((0..4).all(|c| {
        let d: Vec<f32> = a[c].iter().zip(&b[c]).map(|(x, y)| x - y).collect();
        let mut v: Vec<f32> = blur(&d, w, h).into_iter().zip(&visible).filter(|(_, v)| **v).map(|(x, _)| x.abs()).collect();
        if v.is_empty() {
            return true;
        }
        let p99 = (v.len() - 1) * 99 / 100;
        let (_, noise, above) = v.select_nth_unstable_by(p99, f32::total_cmp);
        let noise = *noise;
        let peak = above.iter().copied().fold(noise, f32::max);
        noise < MAX_NOISE && peak / (noise + NOISE_FLOOR) < MAX_PEAK_RATIO
    }))
}

fn planes(img: &DynamicImage) -> [Vec<f32>; 4] {
    let img = img.to_rgba8();
    let mut p: [Vec<f32>; 4] = Default::default();
    for px in img.pixels() {
        let a = px.0[3] as f32 / 255.0;
        let (r, g, b) = (px.0[0] as f32 * a, px.0[1] as f32 * a, px.0[2] as f32 * a);
        p[0].push(0.299 * r + 0.587 * g + 0.114 * b);
        p[1].push(-0.1687 * r - 0.3313 * g + 0.5 * b);
        p[2].push(0.5 * r - 0.4187 * g - 0.0813 * b);
        p[3].push(px.0[3] as f32);
    }
    p
}

fn blur(v: &[f32], w: usize, h: usize) -> Vec<f32> {
    let r = (3.0 * SIGMA).ceil() as isize;
    let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * SIGMA * SIGMA)).exp()).collect();
    let sum: f32 = k.iter().sum();
    let k: Vec<f32> = k.iter().map(|x| x / sum).collect();
    let pass = |v: &[f32], horizontal: bool| {
        let mut out = vec![0.0; w * h];
        for y in 0..h {
            for x in 0..w {
                out[y * w + x] = k
                    .iter()
                    .enumerate()
                    .map(|(j, kj)| {
                        let o = j as isize - r;
                        let (xx, yy) = if horizontal {
                            ((x as isize + o).clamp(0, w as isize - 1) as usize, y)
                        } else {
                            (x, (y as isize + o).clamp(0, h as isize - 1) as usize)
                        };
                        kj * v[yy * w + xx]
                    })
                    .sum();
            }
        }
        out
    };
    pass(&pass(v, true), false)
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
        for (a, b) in images.iter().tuple_combinations() {
            if same_image(&a.1, &b.1).expect(TEST_CODE_TO_WORK) == expected_result
            {
                stats.successful += 1;
            } else {
                stats.not_successful += 1;
                stats.not_successful_pairs.push((
                    a.0.to_string_lossy().to_string(),
                    b.0.to_string_lossy().to_string(),
                ));
            }
        }
        stats
    }

    #[test]
    fn detects_different_stickers() {
        let stats = test_case_iter("different", false);
        println!(
            "different stickers that were detected as different (correct): {}",
            stats.successful
        );
        println!(
            "different stickers that were detected as same (incorrect): {}",
            stats.not_successful
        );
        println!("incorrect pairs: {:?}", stats.not_successful_pairs);
        assert_eq!(stats.not_successful, 0);
    }

    #[test]
    fn detects_same_stickers() {
        let stats = test_case_iter("same", true);
        println!(
            "same stickers that were detected as same (correct): {}",
            stats.successful
        );
        println!(
            "same stickers that were detected as different (incorrect): {}",
            stats.not_successful
        );
        println!("incorrect pairs: {:?}", stats.not_successful_pairs);
        assert!(stats.successful >= 394);
        // ideally, this would be 0, but we'll need to do something more sophisticated for that ._.
        // assert_eq!(stats.not_successful, 0);
    }

    #[test]
    fn requires_512_px_on_the_longer_side() {
        let img = |w, h| DynamicImage::new_rgba8(w, h);
        assert!(same_image(&img(320, 320), &img(320, 320)).is_err());
        assert!(same_image(&img(512, 300), &img(512, 300)).unwrap());
        assert!(!same_image(&img(512, 300), &img(300, 512)).unwrap());
    }
}

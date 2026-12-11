mod file;
mod metrics;

pub use file::{FileError, read_model, write_model};
pub use metrics::{average_precision, precision_threshold, roc_auc};

use ndarray::linalg::general_mat_mul;
use ndarray::{ArrayView2, ArrayViewMut2, ShapeBuilder};

pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub const fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn uniform(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, usize::try_from(self.next_u64() % (i as u64 + 1)).expect("below i + 1"));
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mlp {
    pub inputs: usize,
    pub hidden: usize,
    pub outputs: usize,
    pub shift: Vec<f32>,
    pub scale: Vec<f32>,
    pub w1: Vec<f32>,
    pub b1: Vec<f32>,
    pub w2: Vec<f32>,
    pub b2: Vec<f32>,
}

pub trait Samples {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn fill(&self, rows: &[usize], rng: &mut Rng, x: &mut [f32], y: &mut [f32], mask: &mut [f32]);
}

pub struct Options {
    pub hidden: usize,
    pub dropout: f32,
    pub learning_rate: f32,
    pub weight_decay: f32,
    pub batch: usize,
    pub max_epochs: usize,
    pub patience: usize,
    pub seed: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            hidden: 1024,
            dropout: 0.3,
            learning_rate: 1e-3,
            weight_decay: 1e-4,
            batch: 128,
            max_epochs: 300,
            patience: 10,
            seed: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prior {
    pub dims: usize,
    pub vectors: Vec<f32>,
    pub scale: f32,
    pub bias: f32,
}

impl Prior {
    pub fn cosines(&self, x: &[f32], stride: usize) -> Vec<f32> {
        let units: Vec<f32> = x.chunks_exact(stride).flat_map(|row| unit(&row[..self.dims])).collect();
        dot_rows(&units, &self.vectors, self.dims)
    }

    pub fn offsets(&self, x: &[f32], stride: usize) -> Vec<f32> {
        let mut offsets = self.cosines(x, stride);
        offsets.iter_mut().for_each(|c| *c = self.scale.mul_add(*c, self.bias));
        offsets
    }
}

pub fn unit(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|a| a * a).sum::<f32>().sqrt().max(1e-12);
    v.iter().map(|a| a / norm).collect()
}

/// every row of `a` times every row of `b`, both `k` wide: `a · bᵀ`
pub fn dot_rows(a: &[f32], b: &[f32], k: usize) -> Vec<f32> {
    let (m, n) = (a.len() / k, b.len() / k);
    let mut c = vec![0.0; m * n];
    if c.is_empty() {
        return c;
    }
    gemm(m, k, n, a, (k, 1), b, (1, k), 0.0, &mut c);
    c
}

pub fn fit_scale_bias(x: &[f32], labels: &[f32], weights: &[f32]) -> (f32, f32) {
    let total: f64 = weights.iter().map(|w| f64::from(*w)).sum();
    if total <= 0.0 {
        return (0.0, 0.0);
    }
    let base = (labels.iter().zip(weights).map(|(l, w)| f64::from(l * w)).sum::<f64>() / total).clamp(1e-6, 1.0 - 1e-6);
    let (mut a, mut b) = (0.0f64, (base / (1.0 - base)).ln());
    for _ in 0..50 {
        let (mut ga, mut gb, mut haa, mut hab, mut hbb) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for ((&x, &y), &w) in x.iter().zip(labels).zip(weights) {
            let (x, y, w) = (f64::from(x), f64::from(y), f64::from(w));
            let p = 1.0 / (1.0 + (-a.mul_add(x, b)).exp());
            let (d, h) = (w * (p - y), w * p * (1.0 - p));
            ga = d.mul_add(x, ga);
            gb += d;
            haa = (h * x).mul_add(x, haa);
            hab = h.mul_add(x, hab);
            hbb += h;
        }
        let det = haa.mul_add(hbb, -hab * hab);
        if det.abs() < 1e-12 {
            break;
        }
        a -= hbb.mul_add(ga, -hab * gb) / det;
        b -= haa.mul_add(gb, -hab * ga) / det;
    }
    #[expect(clippy::cast_possible_truncation)]
    (a as f32, b as f32)
}

pub fn sigmoid(logit: f32) -> f32 {
    1.0 / (1.0 + (-logit).exp())
}

pub fn standardization(x: &[f32], dims: usize) -> (Vec<f32>, Vec<f32>) {
    let n = (x.len() / dims).max(1) as f64;
    let mut sum = vec![0f64; dims];
    let mut sq = vec![0f64; dims];
    for row in x.chunks_exact(dims) {
        for ((s, q), &v) in sum.iter_mut().zip(&mut sq).zip(row) {
            *s += f64::from(v);
            *q = f64::mul_add(f64::from(v), f64::from(v), *q);
        }
    }
    #[expect(clippy::cast_possible_truncation)]
    let shift = sum.iter().map(|s| (s / n) as f32).collect();
    #[expect(clippy::cast_possible_truncation)]
    let scale = sum
        .iter()
        .zip(&sq)
        .map(|(s, q)| (1.0 / ((s / n).mul_add(-(s / n), q / n).max(0.0).sqrt() + 1e-6)) as f32)
        .collect();
    (shift, scale)
}

fn gemm(
    m: usize,
    k: usize,
    n: usize,
    a: &[f32],
    a_strides: (usize, usize),
    b: &[f32],
    b_strides: (usize, usize),
    beta: f32,
    c: &mut [f32],
) {
    fn view(rows: usize, cols: usize, data: &[f32], strides: (usize, usize)) -> ArrayView2<'_, f32> {
        ArrayView2::from_shape((rows, cols).strides(strides), data).expect("matrix fits its slice")
    }
    let mut c = ArrayViewMut2::from_shape((m, n), c).expect("matrix fits its slice");
    general_mat_mul(1.0, &view(m, k, a, a_strides), &view(k, n, b, b_strides), beta, &mut c);
}

struct Grads {
    w1: Vec<f32>,
    b1: Vec<f32>,
    w2: Vec<f32>,
    b2: Vec<f32>,
}

impl Mlp {
    pub fn new(shift: Vec<f32>, scale: Vec<f32>, hidden: usize, outputs: usize, rng: &mut Rng) -> Self {
        let inputs = shift.len();
        let mut init = |len: usize, fan_in: usize| {
            let bound = 1.0 / (fan_in as f32).sqrt();
            (0..len)
                .map(|_| rng.uniform().mul_add(2.0, -1.0) * bound)
                .collect::<Vec<_>>()
        };
        let (w1, b1) = (init(hidden * inputs, inputs), init(hidden, inputs));
        let (w2, b2) = (init(outputs * hidden, hidden), init(outputs, hidden));
        Self {
            inputs,
            hidden,
            outputs,
            shift,
            scale,
            w1,
            b1,
            w2,
            b2,
        }
    }

    fn standardize(&self, x: &mut [f32]) {
        for row in x.chunks_exact_mut(self.inputs) {
            for ((v, s), c) in row.iter_mut().zip(&self.shift).zip(&self.scale) {
                *v = (*v - s) * c;
            }
        }
    }

    fn hidden_layer(&self, x: &[f32], n: usize) -> Vec<f32> {
        let mut h: Vec<f32> = self.b1.iter().copied().cycle().take(n * self.hidden).collect();
        gemm(n, self.inputs, self.hidden, x, (self.inputs, 1), &self.w1, (1, self.inputs), 1.0, &mut h);
        h
    }

    fn output_layer(&self, h: &[f32], n: usize) -> Vec<f32> {
        let mut z: Vec<f32> = self.b2.iter().copied().cycle().take(n * self.outputs).collect();
        gemm(n, self.hidden, self.outputs, h, (self.hidden, 1), &self.w2, (1, self.hidden), 1.0, &mut z);
        z
    }

    pub fn logits(&self, x: &[f32]) -> Vec<f32> {
        let n = x.len() / self.inputs;
        let mut x = x.to_vec();
        self.standardize(&mut x);
        let mut h = self.hidden_layer(&x, n);
        h.iter_mut().for_each(|v| *v = v.max(0.0));
        self.output_layer(&h, n)
    }

    fn loss_and_grads(&self, batch: &Batch, keep: Option<&[f32]>) -> (f32, Grads) {
        let (x, y, mask) = (&batch.x[..], &batch.y[..], &batch.mask[..]);
        let n = x.len() / self.inputs;
        let mut h = self.hidden_layer(x, n);
        for (i, v) in h.iter_mut().enumerate() {
            *v = if *v > 0.0 { *v * keep.map_or(1.0, |k| k[i]) } else { 0.0 };
        }
        let mut dz = self.output_layer(&h, n);
        dz.iter_mut().zip(&batch.offset).for_each(|(z, o)| *z += o);
        let total: f32 = mask.iter().sum();
        let mut loss = 0.0;
        for ((z, &t), &m) in dz.iter_mut().zip(y).zip(mask) {
            loss = f32::mul_add(m, f32::mul_add(*z, -t, z.max(0.0)) + (-z.abs()).exp().ln_1p(), loss);
            *z = if total > 0.0 {
                m * (sigmoid(*z) - t) / total
            } else {
                0.0
            };
        }
        let mut w2 = vec![0.0; self.outputs * self.hidden];
        gemm(self.outputs, n, self.hidden, &dz, (1, self.outputs), &h, (self.hidden, 1), 0.0, &mut w2);
        let mut dh = vec![0.0; n * self.hidden];
        gemm(n, self.outputs, self.hidden, &dz, (self.outputs, 1), &self.w2, (self.hidden, 1), 0.0, &mut dh);
        for (i, (d, &a)) in dh.iter_mut().zip(&h).enumerate() {
            *d = if a > 0.0 { *d * keep.map_or(1.0, |k| k[i]) } else { 0.0 };
        }
        let mut w1 = vec![0.0; self.hidden * self.inputs];
        gemm(self.hidden, n, self.inputs, &dh, (1, self.hidden), x, (self.inputs, 1), 0.0, &mut w1);
        let column_sums = |d: &[f32], width: usize| {
            let mut sums = vec![0.0; width];
            for row in d.chunks_exact(width) {
                sums.iter_mut().zip(row).for_each(|(s, v)| *s += v);
            }
            sums
        };
        let grads = Grads {
            b1: column_sums(&dh, self.hidden),
            b2: column_sums(&dz, self.outputs),
            w1,
            w2,
        };
        (if total > 0.0 { loss / total } else { 0.0 }, grads)
    }

    const fn params_mut(&mut self) -> [&mut Vec<f32>; 4] {
        [&mut self.w1, &mut self.b1, &mut self.w2, &mut self.b2]
    }
}

struct Batch {
    x: Vec<f32>,
    y: Vec<f32>,
    mask: Vec<f32>,
    offset: Vec<f32>,
}

impl Batch {
    fn fill(samples: &dyn Samples, mlp: &Mlp, prior: Option<&Prior>, rows: &[usize], rng: &mut Rng) -> Self {
        let mut batch = Self {
            x: vec![0.0; rows.len() * mlp.inputs],
            y: vec![0.0; rows.len() * mlp.outputs],
            mask: vec![0.0; rows.len() * mlp.outputs],
            offset: vec![],
        };
        samples.fill(rows, rng, &mut batch.x, &mut batch.y, &mut batch.mask);
        batch.offset = prior.map_or_else(|| vec![0.0; batch.y.len()], |prior| prior.offsets(&batch.x, mlp.inputs));
        mlp.standardize(&mut batch.x);
        batch
    }
}

fn validation_loss(mlp: &Mlp, val: &dyn Samples, prior: Option<&Prior>, seed: u64) -> f32 {
    let mut rng = Rng::new(seed);
    let rows: Vec<usize> = (0..val.len()).collect();
    let (mut loss, mut total) = (0.0, 0.0);
    for chunk in rows.chunks(1024) {
        let batch = Batch::fill(val, mlp, prior, chunk, &mut rng);
        let weight: f32 = batch.mask.iter().sum();
        loss = mlp.loss_and_grads(&batch, None).0.mul_add(weight, loss);
        total += weight;
    }
    if total > 0.0 { loss / total } else { 0.0 }
}

pub fn train(
    fit: &dyn Samples,
    val: &dyn Samples,
    shift: Vec<f32>,
    scale: Vec<f32>,
    outputs: usize,
    options: &Options,
    prior: Option<&Prior>,
) -> Mlp {
    let mut rng = Rng::new(options.seed);
    let mut mlp = Mlp::new(shift, scale, options.hidden, outputs, &mut rng);
    let mut moments: Vec<(Vec<f32>, Vec<f32>)> = mlp
        .params_mut()
        .iter()
        .map(|p| (vec![0.0; p.len()], vec![0.0; p.len()]))
        .collect();
    let (beta1, beta2, eps) = (0.9f32, 0.999f32, 1e-8f32);
    let val_seed = options.seed ^ 0x5EED;
    let (mut best, mut best_loss, mut bad, mut step) = (mlp.clone(), validation_loss(&mlp, val, prior, val_seed), 0, 0);
    let mut rows: Vec<usize> = (0..fit.len()).collect();
    for _ in 0..options.max_epochs {
        rng.shuffle(&mut rows);
        for chunk in rows.chunks(options.batch) {
            let batch = Batch::fill(fit, &mlp, prior, chunk, &mut rng);
            let keep: Vec<f32> = (0..chunk.len() * mlp.hidden)
                .map(|_| {
                    if rng.uniform() < options.dropout {
                        0.0
                    } else {
                        1.0 / (1.0 - options.dropout)
                    }
                })
                .collect();
            let (_, grads) = mlp.loss_and_grads(&batch, Some(&keep));
            step += 1;
            let (c1, c2) = (1.0 - beta1.powi(step), 1.0 - beta2.powi(step));
            let grads = [grads.w1, grads.b1, grads.w2, grads.b2];
            for ((param, grad), (m, v)) in mlp.params_mut().into_iter().zip(&grads).zip(&mut moments) {
                for (((p, g), m), v) in param.iter_mut().zip(grad).zip(m.iter_mut()).zip(v.iter_mut()) {
                    *p = (options.learning_rate * options.weight_decay).mul_add(-*p, *p);
                    *m = f32::mul_add(beta1, *m, (1.0 - beta1) * g);
                    *v = f32::mul_add(beta2, *v, (1.0 - beta2) * g * g);
                    *p -= options.learning_rate * (*m / c1) / ((*v / c2).sqrt() + eps);
                }
            }
        }
        let loss = validation_loss(&mlp, val, prior, val_seed);
        if loss < best_loss - 1e-4 {
            (best, best_loss, bad) = (mlp.clone(), loss, 0);
        } else {
            bad += 1;
            if bad >= options.patience {
                break;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradients_match_numeric_differences() {
        let mut rng = Rng::new(7);
        let (inputs, hidden, outputs, n) = (5, 6, 3, 4);
        let mlp = Mlp::new(vec![0.0; inputs], vec![1.0; inputs], hidden, outputs, &mut rng);
        let x: Vec<f32> = (0..n * inputs).map(|_| rng.uniform().mul_add(2.0, -1.0)).collect();
        let y: Vec<f32> = (0..n * outputs)
            .map(|_| if rng.uniform() < 0.5 { 1.0 } else { 0.0 })
            .collect();
        let mask: Vec<f32> = (0..n * outputs)
            .map(|_| if rng.uniform() < 0.7 { 1.0 } else { 0.3 })
            .collect();
        let offset: Vec<f32> = (0..n * outputs).map(|_| rng.uniform().mul_add(2.0, -1.0)).collect();
        let batch = Batch { x, y, mask, offset };
        let keep: Vec<f32> = (0..n * hidden)
            .map(|_| if rng.uniform() < 0.3 { 0.0 } else { 1.0 / 0.7 })
            .collect();
        let (_, grads) = mlp.loss_and_grads(&batch, Some(&keep));
        let analytic = [grads.w1, grads.b1, grads.w2, grads.b2];
        for (p, grad) in analytic.iter().enumerate() {
            for (i, &g) in grad.iter().enumerate() {
                let loss_at = |delta: f32| {
                    let mut moved = mlp.clone();
                    moved.params_mut()[p][i] += delta;
                    f64::from(moved.loss_and_grads(&batch, Some(&keep)).0)
                };
                let numeric = (loss_at(1e-2) - loss_at(-1e-2)) / 2e-2;
                let diff = (numeric - f64::from(g)).abs();
                assert!(
                    diff < 1e-2f64.mul_add(numeric.abs(), 1e-3),
                    "parameter {p}[{i}]: analytic {g} numeric {numeric}"
                );
            }
        }
    }
}

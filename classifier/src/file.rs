use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Mlp;

const FORMAT: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("model header: {0}")]
    Header(#[from] serde_json::Error),
    #[error("model file has format {0}, expected {FORMAT}")]
    Format(u32),
    #[error("model file has {found} weight bytes, expected {expected}")]
    Size { found: usize, expected: usize },
    #[error("model file has no header line")]
    NoHeader,
    #[error("model has {found} outputs, expected {expected}")]
    Outputs { found: usize, expected: usize },
    #[error("model has input layout {found}, expected {expected}")]
    Layout { found: u32, expected: u32 },
}

#[derive(Serialize, Deserialize)]
struct Header<M> {
    format: u32,
    inputs: usize,
    hidden: usize,
    outputs: usize,
    #[serde(default)]
    extra: usize,
    meta: M,
}

pub fn write_model<M: Serialize>(mlp: &Mlp, meta: &M, extra: &[f32]) -> Result<Vec<u8>, FileError> {
    let header = Header {
        format: FORMAT,
        inputs: mlp.inputs,
        hidden: mlp.hidden,
        outputs: mlp.outputs,
        extra: extra.len(),
        meta,
    };
    let mut bytes = serde_json::to_vec(&header)?;
    bytes.push(b'\n');
    for part in [&mlp.shift[..], &mlp.scale, &mlp.w1, &mlp.b1, &mlp.w2, &mlp.b2, extra] {
        bytes.extend(part.iter().flat_map(|v| v.to_le_bytes()));
    }
    Ok(bytes)
}

pub fn read_model<M: DeserializeOwned>(bytes: &[u8]) -> Result<(Mlp, M, Vec<f32>), FileError> {
    let split = bytes.iter().position(|&b| b == b'\n').ok_or(FileError::NoHeader)?;
    let header: Header<M> = serde_json::from_slice(&bytes[..split])?;
    if header.format != FORMAT {
        return Err(FileError::Format(header.format));
    }
    let (inputs, hidden, outputs) = (header.inputs, header.hidden, header.outputs);
    let sizes = [
        inputs,
        inputs,
        hidden * inputs,
        hidden,
        outputs * hidden,
        outputs,
        header.extra,
    ];
    let weights = &bytes[split + 1..];
    let expected = sizes.iter().sum::<usize>() * 4;
    if weights.len() != expected {
        return Err(FileError::Size { found: weights.len(), expected });
    }
    let mut values = weights.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c));
    let mut take = |n: usize| values.by_ref().take(n).collect::<Vec<f32>>();
    let [shift, scale, w1, b1, w2, b2, extra] = sizes.map(&mut take);
    Ok((
        Mlp {
            inputs,
            hidden,
            outputs,
            shift,
            scale,
            w1,
            b1,
            w2,
            b2,
        },
        header.meta,
        extra,
    ))
}

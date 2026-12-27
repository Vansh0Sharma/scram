//! In-process CPU executor for the pinned, unpadded MiniLM ONNX graph.
use super::{Embedder, MODEL};
use crate::database::Error;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};
use tokenizers::Tokenizer;
use tract_onnx::prelude::*;

const TOKENIZER_SHA: &str = "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037";
const MODEL_SHA: &str = "6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452";

fn asset(dir: &Path, name: &str, expected: &str, size: usize) -> Result<Vec<u8>, Error> {
    let file = File::open(dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != size as u64 {
        return Err(format!("{name}: expected a {size}-byte regular file").into());
    }
    // Bound the read even if a file is concurrently replaced or extended.
    let mut bytes = Vec::with_capacity(size);
    file.take(size as u64 + 1).read_to_end(&mut bytes)?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != expected {
        return Err(format!("{name}: SHA-256 mismatch (expected {expected}, got {actual})").into());
    }
    Ok(bytes)
}

pub struct Local {
    tokenizer: Tokenizer,
    plan: TypedRunnableModel<TypedModel>,
}
impl Local {
    pub fn open(dir: &Path) -> Result<Self, Error> {
        let mut tokenizer =
            Tokenizer::from_bytes(asset(dir, "tokenizer.json", TOKENIZER_SHA, 466_247)?)?;
        tokenizer.with_truncation(None)?.with_padding(None);
        let bytes = asset(dir, "model.onnx", MODEL_SHA, 90_405_214)?;
        let mut graph = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .model_for_read(&mut bytes.as_slice())?;
        let length = graph.sym("sequence_length");
        for input in 0..3 {
            graph.set_input_fact(
                input,
                InferenceFact::dt_shape(i64::datum_type(), [1.to_dim(), length.to_dim()]),
            )?;
        }
        let plan = graph.into_optimized()?.into_runnable()?;
        Ok(Self { tokenizer, plan })
    }
}
impl Embedder for Local {
    fn model(&self) -> &str {
        MODEL
    }
    fn deterministic(&self) -> bool {
        true
    }
    fn embed(&mut self, text: &str) -> Result<Option<Vec<f64>>, Error> {
        let token = crate::profile::span("tokenize");
        let encoded = self.tokenizer.encode(text, true)?;
        drop(token);
        let _inference = crate::profile::span("inference");
        let n = encoded.len();
        if n > 256 {
            return Ok(None);
        }
        let shape = [1, n];
        let ids: Vec<i64> = encoded.get_ids().iter().copied().map(i64::from).collect();
        let inputs = tvec![
            Tensor::from_shape(&shape, &ids)?.into(),
            Tensor::from_shape(&shape, &[1i64; 256][..n])?.into(),
            Tensor::from_shape(&shape, &[0i64; 256][..n])?.into()
        ];
        let outputs = self.plan.run(inputs)?;
        let hidden = outputs[0].to_array_view::<f32>()?;
        if hidden.shape() != [1, n, 384] {
            return Err("unexpected MiniLM last_hidden_state shape".into());
        }
        let rows = hidden.index_axis(tract_ndarray::Axis(0), 0);
        let pooled = rows
            .mean_axis(tract_ndarray::Axis(0))
            .ok_or("empty MiniLM output")?;
        Ok(Some(pooled.iter().copied().map(f64::from).collect()))
    }
}

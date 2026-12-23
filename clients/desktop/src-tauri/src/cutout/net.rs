//! The network that sees what stands out in a picture.
//!
//! TRACER with an EfficientNet-B2 backbone (Lee, Shin, Han 2022), trained to find the
//! salient object; `model/README.md` says where the weights come from and how the file was
//! made. It takes a picture squeezed into a square and answers with one number a pixel, how
//! likely that pixel belongs to the subject.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use rten::{op_registry, Model, ModelOptions, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;

use super::CutError;

/// Side of the square the network looks at.
pub(super) const SIDE: usize = 352;

/// The network, deflated. Its weights are stored in a few bits each and unpacked on load.
static PACKED: &[u8] = include_bytes!("model/subject.onnx.z");
/// Size of the unpacked file: more than this is not ours.
const UNPACKED_LIMIT: usize = 32 * 1024 * 1024;

/// What the training pictures were normalised with: mean and spread of each channel.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const SPREAD: [f32; 3] = [0.229, 0.224, 0.225];

fn load() -> Result<Model, CutError> {
    let file = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(PACKED, UNPACKED_LIMIT)
        .map_err(|_| CutError::Internal)?;
    // Only the operators the network uses, so that the linker drops the rest.
    let ops = op_registry!(
        Abs,
        Add,
        BatchNormalization,
        Cast,
        Concat,
        Conv,
        DequantizeLinear,
        Div,
        Elu,
        Flatten,
        Greater,
        LessOrEqual,
        MatMul,
        Mul,
        Neg,
        ReduceMean,
        Relu,
        Resize,
        Sigmoid,
        Slice,
        Softmax,
        Squeeze,
        Sub,
        TopK,
        Transpose,
        Unsqueeze
    );
    ModelOptions::with_ops(ops)
        .load(file)
        .map_err(|_| CutError::Internal)
}

/// How likely each pixel of a [`SIDE`] × [`SIDE`] picture belongs to its subject. `rgba` is
/// interleaved, four values a pixel, 0..=1.
pub(super) fn look(model: &Model, rgba: &[f32]) -> Result<Vec<f32>, CutError> {
    debug_assert_eq!(rgba.len(), SIDE * SIDE * 4);
    let input = NdTensor::<f32, 4>::from_fn([1, 3, SIDE, SIDE], |[_, c, y, x]| {
        (rgba[(y * SIDE + x) * 4 + c] - MEAN[c]) / SPREAD[c]
    });
    let output = model
        .run_one(ValueOrView::from(input.view()), None)
        .map_err(|_| CutError::Internal)?;
    let map: NdTensor<f32, 4> = output.try_into().map_err(|_| CutError::Internal)?;
    if map.shape() != [1, 1, SIDE, SIDE] {
        return Err(CutError::Internal);
    }
    Ok(map
        .iter()
        .map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect())
}

/// The network, ready to use.
pub(super) fn model() -> Result<Arc<Model>, CutError> {
    static KEPT: Mutex<Weak<Model>> = Mutex::new(Weak::new());
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(model) = kept.upgrade() {
        return Ok(model);
    }
    let model = Arc::new(load()?);
    *kept = Arc::downgrade(&model);
    Ok(model)
}

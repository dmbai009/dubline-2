//! Xiph RNNoise (vendor/rnnoise), the denoiser the original runs as WebAssembly.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

/// Samples per call: 10 ms at 48 kHz.
pub const FRAME: usize = 480;

#[repr(C)]
struct DenoiseState {
    _private: [u8; 0],
}

#[repr(C)]
struct RnnModel {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn rnnoise_get_frame_size() -> c_int;
    fn rnnoise_create(model: *mut RnnModel) -> *mut DenoiseState;
    fn rnnoise_destroy(state: *mut DenoiseState);
    fn rnnoise_process_frame(state: *mut DenoiseState, out: *mut f32, input: *const f32) -> f32;
    fn rnnoise_model_from_buffer(ptr: *const c_void, len: c_int) -> *mut RnnModel;
    /// The C runtime's `free`, which the library allocates with.
    fn free(ptr: *mut c_void);
}

/// The layers point straight into the blob, which holds 64-byte aligned float/int arrays.
#[repr(C, align(64))]
struct Aligned<T: ?Sized>(T);

static WEIGHTS: &Aligned<[u8]> = &Aligned(*include_bytes!("../vendor/rnnoise/weights_blob.bin"));

/// One channel's denoiser state with the default model.
pub struct Denoiser(NonNull<DenoiseState>);

// The state is plain heap memory owned by this value; the model data it reads is immutable.
unsafe impl Send for Denoiser {}

impl Denoiser {
    pub fn new() -> Self {
        // SAFETY: the blob is 'static and outlives every state; the model handle only
        // wraps the pointer and is not referenced by the state once it is created.
        let state = unsafe {
            assert_eq!(rnnoise_get_frame_size() as usize, FRAME);
            let model =
                rnnoise_model_from_buffer(WEIGHTS.0.as_ptr().cast(), WEIGHTS.0.len() as c_int);
            assert!(!model.is_null(), "RNNoise model allocation failed");
            let state = rnnoise_create(model);
            // Not `rnnoise_model_free`: `rnnoise_model_from_buffer` leaves the struct's
            // `file` field uninitialized, and the handle owns nothing but itself.
            free(model.cast());
            state
        };
        Self(NonNull::new(state).expect("RNNoise model failed to load"))
    }

    /// Denoises one frame of samples scaled to ±32768; returns the voice probability.
    pub fn process(&mut self, output: &mut [f32; FRAME], input: &[f32; FRAME]) -> f32 {
        // SAFETY: both buffers hold FRAME samples and the state is exclusively borrowed.
        unsafe { rnnoise_process_frame(self.0.as_ptr(), output.as_mut_ptr(), input.as_ptr()) }
    }
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Denoiser {
    fn drop(&mut self) {
        // SAFETY: created by rnnoise_create and dropped once.
        unsafe { rnnoise_destroy(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_the_model_and_processes_a_frame() {
        let mut denoiser = Denoiser::new();
        let input = std::array::from_fn(|i| (i as f32 * 0.05).sin() * 3000.0);
        let mut output = [0.0; FRAME];
        let vad = denoiser.process(&mut output, &input);
        assert!((0.0..=1.0).contains(&vad));
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
}

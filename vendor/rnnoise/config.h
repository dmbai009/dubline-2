/* Hand-written configuration for building RNNoise from build.rs.

   The library is compiled as generic scalar C: no SIMD, no run-time CPU
   detection, which is how the original's WebAssembly build runs it. The model
   is the default one of upstream commit 70f1d256acd4b34a572f999a05c87bf00b67730d
   (model_version 0a8755f8e2d834eff6a54714ecc7d75f9932e845df35f8b59bc52a7cfe6e8b37);
   its weights are read from weights_blob.bin, written by upstream's
   dump_weights_blob (src/write_weights.c) built with the configure default
   DISABLE_DEBUG_FLOAT, so the int8 matrices are the ones used. */

#define USE_WEIGHTS_FILE 1

#if defined(_MSC_VER) && !defined(__STDC_VERSION__)
#define restrict __restrict
#endif

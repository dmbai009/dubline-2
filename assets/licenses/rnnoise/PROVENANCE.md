# RNNoise in Dubline 2

- RNNoise source: Xiph, BSD-3-Clause (LICENSE), commit
  `70f1d256acd4b34a572f999a05c87bf00b67730d`.
  https://github.com/xiph/rnnoise
- Official default model archive SHA256:
  `0a8755f8e2d834eff6a54714ecc7d75f9932e845df35f8b59bc52a7cfe6e8b37`.
  https://media.xiph.org/rnnoise/models/rnnoise_data-0a8755f8e2d834eff6a54714ecc7d75f9932e845df35f8b59bc52a7cfe6e8b37.tar.gz
- The same source and model as the original DubLine's
  `@shiguredo/rnnoise-wasm@2025.1.5` runtime, compiled natively as generic C.
  The weights are embedded as the blob upstream's `dump_weights_blob` writes
  from that archive's `rnnoise_data.c`.

Ordinary application use requires no external model/CDN download. Native code
uses the package's default model, not an alternative filter.

The exact published upstream model archive was hash-verified. It has no
separate license text in its generated weights. Applying the RNNoise
repository's BSD license to those particular weights remains an inference, not
a separately confirmed model grant. Unrestricted commercial redistribution is
not asserted; clarification from Xiph/Jean-Marc Valin remains a release
consideration. This does not change Dubline's own project license.

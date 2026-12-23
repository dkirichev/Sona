# The network behind "find the subject"

`subject.onnx.z` is TRACER (Lee, Shin, Han: "TRACER: Extreme Attention Guided Salient Object
Tracing Network", AAAI 2022) with an EfficientNet-B2 backbone, for pictures of 352 × 352 pixels.

- Source: <https://github.com/Karel911/TRACER>, release `v1.0`, file `TRACER-Efficient-2.pth`,
  sha256 `21700c6d3ed5b189972cf557d1bcf5808ade90b957750b6c82f4d82aea76a9af`.
- Licence of the code and of the published weights: Apache-2.0, Copyright 2021 Min Seok (Karel) Lee
  (`LICENSE` in this directory). The backbone starts from Google's EfficientNet weights, also
  Apache-2.0.
- Changed for Sona: written out as an ONNX file without its training-only parts and without a
  Fourier transform operator, weights rounded to 5 to 8 bits, deflated.
  `make.py` does all of it and names the library versions it was run with.

`subject.onnx.z`: 7,648,409 bytes, sha256
`40e93b47b816c45a2cce99ba4567c691a21e5a44f491bba0677e1a13a4bd6b05`.

It is compiled into the app and runs there. Nothing is fetched when the app runs, and no picture
leaves the device for it.

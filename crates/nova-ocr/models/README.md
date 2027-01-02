# 识别文字的模型

`det.onnx` 找出文字的位置，`rec.onnx` 认出每一行的字，支持中文、英文、日文等。

- 来源：PaddleOCR 的 PP-OCRv6 small，版权归百度和 PaddleOCR 作者，Apache-2.0。
- 取自 PyPI 上的 `rapidocr` 3.10.1，原名 `PP-OCRv6_det_small.onnx`、`PP-OCRv6_rec_small.onnx`，没有改动。
- 换模型时一起改 `src/lib.rs` 里的预处理参数，它们来自同一个包的 `config.yaml`。

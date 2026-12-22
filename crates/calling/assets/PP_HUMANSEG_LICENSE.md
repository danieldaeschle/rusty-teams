# pp_humansegv2_portrait.onnx

| Item | Value |
|---|---|
| Model | PP-HumanSegV2-Lite, portrait segmentation (MobileNetV3 backbone, trained at 256x144) |
| Author | PaddlePaddle Authors, https://github.com/PaddlePaddle/PaddleSeg/tree/release/2.9/contrib/PP-HumanSeg |
| License | Apache License 2.0, https://www.apache.org/licenses/LICENSE-2.0 (license of the PaddleSeg repository; its README says the portrait models "can be directly integrated into products at zero cost". PaddleSeg does not name the training data) |
| Weights | https://paddleseg.bj.bcebos.com/dygraph/pp_humanseg_v2/portrait_pp_humansegv2_lite_256x144_smaller/portrait_pp_humansegv2_lite_256x144_inference_model_with_softmax.zip (SHA-256 d7b6835ce8faec098d8286a53d91eed8ad22186fae9322acc653d0a0943d4b1b) |
| Input | `x` float32 [1, 3, 192, 320], RGB, (pixel - 127.5) / 127.5 |
| Output | float32 [1, 2, 192, 320], background and person probability |
| Changes | input fixed to 320x192 with PaddlePaddle 2.6.2, converted to ONNX opset 11 with paddle2onnx 1.0.6; weights stored as float16 with a Cast to float32 in front of each (ONNX Runtime folds the casts at load) |

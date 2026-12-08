# Gemma 4 memory plan

The current CPU loader opens Google's 10.2 GB Gemma 4 E2B instruction-tuned checkpoint and quantizes it to four bits at startup. During the previous debug smoke test, private memory rose from roughly 9 GB to 13.4 GB while Windows was paging. The test stopped before the first answer. These readings represent the cold run and leave steady-state memory unmeasured. [Google model files](https://huggingface.co/google/gemma-4-E2B-it/tree/main)

1. Establish a release baseline on Windows with one fixed synthetic OCR prompt. Record peak private bytes and working set, paging, time to first token, overall completion time, and memory after unload. Measure the WebView and any inference worker alongside the app.
2. Pin a prequantized E2B model by revision and checksum. Start with the 2.84 GB Q4_0 GGUF from ggml-org. The bundled mistral.rs 0.8.1 GGUF parser lacks the Gemma 4 architecture. Benchmark a compatible llama.cpp build through the loopback provider first, or validate a newer embedded loader. [GGUF files](https://huggingface.co/ggml-org/gemma-4-E2B-it-GGUF/tree/main)
3. Start with a 2,048-token context, 256 new tokens, and one active request. If using a loopback worker, give the app ownership of its lifetime so cancellation and idle unload release the model.
4. Repeat cold and warm runs using short and long OCR excerpts. Use 5 GiB peak private memory as a provisional target. Require a streamed answer, a responsive UI, and a verified unload before making the smaller model the default. Keep the existing checkpoint until the replacement passes.

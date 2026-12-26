// Batch 16 kHz mono input. Leave output silent so the mic never feeds back.
class DictationPCM extends AudioWorkletProcessor {
  buffer = new Float32Array(1024);
  offset = 0;
  process(inputs) {
    const samples = inputs[0]?.[0];
    if (samples) {
      for (const sample of samples) {
        this.buffer[this.offset++] = sample;
        if (this.offset === this.buffer.length) {
          this.port.postMessage(this.buffer);
          this.offset = 0;
        }
      }
    }
    return true;
  }
}
registerProcessor("dictation-pcm", DictationPCM);

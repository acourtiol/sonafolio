import { Pcm16Chunker } from "./pcm-encoder.js";

class LocalScribePcmProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.encoder = new Pcm16Chunker(sampleRate, packet => this.port.postMessage(packet, [packet.pcm]), options.processorOptions?.packetSamples ?? 3200);
  }
  process(inputs) {
    this.encoder.process(inputs[0] || [], currentTime, sampleRate);
    return true;
  }
}
registerProcessor("localscribe-pcm", LocalScribePcmProcessor);

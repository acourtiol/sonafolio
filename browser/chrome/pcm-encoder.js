// Weighted downsampling preserves sample order for 44.1/48/96 kHz browser devices.
export class Pcm16Chunker {
  constructor(inputRate, onChunk, packetSamples = 3200) {
    if (inputRate < 16000 || inputRate > 192000) throw new Error("Unsupported audio sample rate");
    if (![800, 3200].includes(packetSamples)) throw new Error("Unsupported PCM packet size");
    this.packetSamples = packetSamples;
    this.ratio = inputRate / 16000;
    this.remaining = this.ratio;
    this.sum = 0;
    this.buffer = new ArrayBuffer(this.packetSamples * 2);
    this.view = new DataView(this.buffer);
    this.count = 0;
    this.sequence = 0;
    this.sampleOffset = 0;
    this.onChunk = onChunk;
  }

  process(channels, startTime, inputRate) {
    if (!channels.length) return;
    for (let i = 0; i < channels[0].length; i++) {
      let sample = 0;
      for (const channel of channels) sample += channel[i] || 0;
      sample /= channels.length;
      let weight = 1;
      while (weight > 1e-8) {
        const taken = Math.min(weight, this.remaining);
        this.sum += sample * taken;
        this.remaining -= taken;
        weight -= taken;
        if (this.remaining < 1e-8) {
          const value = Math.max(-1, Math.min(1, this.sum / this.ratio));
          this.view.setInt16(this.count * 2, Math.round(value * (value < 0 ? 32768 : 32767)), true);
          this.count++;
          this.remaining = this.ratio;
          this.sum = 0;
          if (this.count === this.packetSamples) {
            this.onChunk({ pcm: this.buffer, sequence: this.sequence++, sampleOffset: this.sampleOffset,
              endTime: startTime + (i + 1) / inputRate });
            this.sampleOffset += this.packetSamples;
            this.buffer = new ArrayBuffer(this.packetSamples * 2);
            this.view = new DataView(this.buffer);
            this.count = 0;
          }
        }
      }
    }
  }
}

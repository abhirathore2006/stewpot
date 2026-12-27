'use strict';
// Hands the sound of the microphone to the page while somebody dictates. It runs where the browser makes
// sound, apart from the page, so that nothing is lost while the page is busy.
registerProcessor('recorder', class extends AudioWorkletProcessor {
  constructor() { super(); this.kept = new Float32Array(4096); this.n = 0; }
  process([input]) {
    for (const x of input[0] || []) {
      this.kept[this.n++] = x;
      if (this.n === this.kept.length) { this.port.postMessage(this.kept.slice()); this.n = 0; }
    }
    return true;
  }
});

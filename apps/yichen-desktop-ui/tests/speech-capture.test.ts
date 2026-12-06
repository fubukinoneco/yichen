import assert from "node:assert/strict";
import test from "node:test";

import {
  encodePcmWave,
  SeamlessVoiceRecorder,
} from "../src/speech/audio-capture.js";

test("speech capture produces bounded mono 16 kHz PCM WAV", () => {
  const source = new Float32Array(48_000).fill(0.25);
  const wav = encodePcmWave([source], 48_000, 16_000, 1);
  const view = new DataView(wav.buffer, wav.byteOffset, wav.byteLength);

  assert.equal(new TextDecoder().decode(wav.subarray(0, 4)), "RIFF");
  assert.equal(new TextDecoder().decode(wav.subarray(8, 12)), "WAVE");
  assert.equal(view.getUint16(22, true), 1);
  assert.equal(view.getUint32(24, true), 16_000);
  assert.equal(view.getUint16(34, true), 16);
  assert.equal(wav.byteLength, 44 + 16_000 * 2);
});

test("stopping seamless capture also closes a microphone granted later", async () => {
  const previousNavigator = Object.getOwnPropertyDescriptor(
    globalThis,
    "navigator",
  );
  let resolveStream: ((stream: MediaStream) => void) | undefined;
  let stopped = 0;
  const pendingStream = new Promise<MediaStream>((resolve) => {
    resolveStream = resolve;
  });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      mediaDevices: {
        getUserMedia: () => pendingStream,
      },
    },
  });
  try {
    const recorder = new SeamlessVoiceRecorder({
      onUtterance: () => assert.fail("cancelled capture emitted audio"),
      onError: (error) => assert.fail(error),
    });
    const started = recorder.start();
    await recorder.stop();
    assert.equal(stopped, 0, "cancelling does not wait for the OS permission prompt");
    resolveStream?.({
      getTracks: () => [{ stop: () => (stopped += 1) }],
    } as unknown as MediaStream);
    await started;
    assert.equal(stopped, 1);
  } finally {
    if (previousNavigator === undefined) {
      Reflect.deleteProperty(globalThis, "navigator");
    } else {
      Object.defineProperty(globalThis, "navigator", previousNavigator);
    }
  }
});

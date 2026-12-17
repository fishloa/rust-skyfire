import { test, expect, mock } from "bun:test";

let videoAus = [];

const MockBridge = class SkyfireBridgeMock {
  get selected_audio_pid() { return null; }
  select_audio() {}
  select_subtitle() {}
  video_codec() { return "avc1.640028"; }
  video_config_description() { return new Uint8Array(8); }
  take_video_aus() { const a = videoAus; videoAus = []; return a; }
  audio_native_channels() { return null; }
  set_playing() {}
  feed() {}
  track_list() { return null; }
  flush() {}
};

mock.module("@firemedia/skyfire-core/pkg/skyfire_wasm.js", () => ({
  SkyfireBridge: MockBridge,
  ProbeResult: class {},
  WasmAudioTrack: class {},
  WasmEngine: class {},
  WasmMediaSegment: class {},
  WasmPcmChunk: class {},
  WasmSubtitleCue: class {},
  WasmSubtitleRegion: class {},
  WasmSubtitleTrack: class {},
  WasmTrackList: class {},
  WasmVideoAu: class {},
  WasmVideoUnit: class {},
}));

mock.module("@firemedia/skyfire-core", () => ({
  initSkyfire: () => Promise.resolve(),
  SkyfireBridge: MockBridge,
  PTS_HZ: 90000,
  ticksToMicros: (t) => Math.floor((t * 1_000_000) / 90000),
}));

let sourcesMade = 0;
mock.module("./hls-source.js", () => ({
  makeSource: (_src, { signal }) => {
    sourcesMade++;
    return {
      isLive: true,
      read: () => new Promise((resolve, reject) => {
        if (signal.aborted) { resolve({ done: true }); return; }
        signal.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")));
      }),
      cancel() {},
    };
  },
}));

const decoders = [];
class FakeVideoDecoder {
  constructor(init) {
    this.init = init;
    this.state = "unconfigured";
    this.decoded = [];
    decoders.push(this);
  }
  configure() { this.state = "configured"; }
  decode(chunk) {
    if (this.state === "closed") throw new DOMException("Cannot call 'decode' on a closed codec.", "InvalidStateError");
    this.decoded.push(chunk);
  }
  fail() {
    this.state = "closed";
    this.init.error(new DOMException("Decoding error.", "EncodingError"));
  }
  close() { this.state = "closed"; }
  async flush() {}
}
globalThis.VideoDecoder = FakeVideoDecoder;
globalThis.EncodedVideoChunk = class { constructor(o) { Object.assign(this, o); } };
globalThis.window = globalThis.window ?? { addEventListener() {}, removeEventListener() {} };

const { SkyfirePlayer } = await import("./skyfire-player.js");

const canvas = { getContext: () => ({}), parentElement: null };
const au = (key) => ({ is_keyframe: key, pts_ticks: 0, bytes: new Uint8Array(4) });

function webcodecsPlayer() {
  const p = new SkyfirePlayer(canvas, { streamUrl: "about:blank" });
  p.bridge = new MockBridge();
  p._videoPath = "webcodecs";
  p._status = () => {};
  const errors = [];
  p.on("error", (e) => errors.push(e));
  return { p, errors };
}

test("destroy() during a live read stops init(): no reconnect, no error", async () => {
  sourcesMade = 0;
  const p = new SkyfirePlayer(canvas, { streamUrl: "http://x/live.ts" });
  p._createSubsCanvas = () => {};
  p._decideVideoPath = async () => {};
  const errors = [];
  p.on("error", (e) => errors.push(e));
  const consoleError = console.error;
  console.error = () => {};
  try {
    const run = p.init();
    await new Promise((r) => setTimeout(r, 20));
    p._isLive = true;
    p.destroy();
    await Promise.race([run, new Promise((r) => setTimeout(r, 2500))]);
  } finally {
    console.error = consoleError;
  }
  expect(sourcesMade).toBe(1);
  expect(errors).toEqual([]);
}, 5000);

test("VideoDecoder error: decoder is rebuilt and decoding resumes at the next keyframe", () => {
  decoders.length = 0;
  const { p, errors } = webcodecsPlayer();

  videoAus = [au(true), au(false)];
  p._pumpVideoInner();
  expect(decoders.length).toBe(1);
  expect(decoders[0].decoded.length).toBe(2);

  decoders[0].fail();

  videoAus = [au(false), au(false)];
  expect(() => p._pumpVideoInner()).not.toThrow();
  expect(errors).toEqual([]);

  videoAus = [au(true), au(false)];
  p._pumpVideoInner();
  expect(decoders.length).toBe(2);
  expect(decoders[1].decoded.map((c) => c.type)).toEqual(["key", "delta"]);
  expect(errors).toEqual([]);
});

test("VideoDecoder that keeps failing without output gives up with one error", () => {
  decoders.length = 0;
  const { p, errors } = webcodecsPlayer();
  const consoleError = console.error;
  console.error = () => {};
  try {
    for (let i = 0; i < 6; i++) {
      videoAus = [au(true)];
      p._pumpVideoInner();
      decoders[decoders.length - 1].fail();
    }
  } finally {
    console.error = consoleError;
  }
  expect(errors.length).toBe(1);
  expect(decoders.length).toBe(3);
});

test("a decoded frame resets the failure budget", () => {
  decoders.length = 0;
  const { p, errors } = webcodecsPlayer();
  p._schedulePresent = () => {};
  for (let i = 0; i < 6; i++) {
    videoAus = [au(true)];
    p._pumpVideoInner();
    const d = decoders[decoders.length - 1];
    d.init.output({ timestamp: 0, close() {} });
    d.fail();
  }
  expect(errors).toEqual([]);
  expect(decoders.length).toBe(6);
});

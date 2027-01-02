/**
 * The collaboration room: the Selkies session in a frame, with the people
 * sharing it beside it, their cameras and microphones over the room's socket,
 * the chat, the start menu, and the hand-off of input and gamepads. The
 * server's room route serves the page with what the visitor may do in
 * `window.COLLAB_DATA`; it loads as a classic script.
 * @module
 */

import { getTranslator } from './translation.ts';
import { markLanguage } from '../../lib/direction.ts';
import { browserTimezone } from '../../lib/timezone.ts';
import type { Translator } from '../../lib/i18n.ts';
import { byId as $, closestTo, findById, query } from '../../lib/elements.ts';
import { holdFocus } from '../../lib/modal.ts';
import { fields, isRecord, messageOf, recordsOf, stringOr, type Fields } from '../../lib/narrow.ts';

// ---------------------------------------------------------------------------
// WebCodecs track plumbing: capture (MediaStreamTrack -> VideoFrame/AudioData for
// the encoders) and presentation (decoded VideoFrame -> MediaStreamTrack for a
// <video> element). The same two capabilities ship in three different shapes:
//
//   * Chromium exposes MediaStreamTrackProcessor and MediaStreamTrackGenerator on
//     Window only (non-standard), and both handle audio and video.
//   * Safari 18+ implements the standard, where MediaStreamTrackProcessor and
//     VideoTrackGenerator are exposed to a DedicatedWorker *only* and are
//     video-only; a MediaStreamTrack is transferred into the worker to reach them.
//   * Firefox has neither yet and intends to follow Safari, so it stays on the DOM
//     shims at the bottom of this block (as does Safari's audio, which the standard
//     processor does not cover).
//
// Note the shape difference: a VideoTrackGenerator *has* a .track, while a
// MediaStreamTrackGenerator *is* a track. Everything below is written against a
// { track, ... } pair so the paths stay interchangeable at the call sites.
// ---------------------------------------------------------------------------

const hasWindowTrackProcessor = (typeof MediaStreamTrackProcessor !== 'undefined');
const hasWindowTrackGenerator = (typeof MediaStreamTrackGenerator !== 'undefined');

// ---------------------------------------------------------------------------
// Camera orientation. Nothing downstream re-orients a frame (the receiver
// paints whatever arrives), so the sender has to hand the encoder upright
// pixels. Chromium stamps each VideoFrame with rotation/flip and applies them
// in drawImage. Mobile WebKit delivers sensor-fixed frames with no metadata
// at all, and the only thing that says which way is up is the window
// orientation relative to the one the sensor is upright in.
// ---------------------------------------------------------------------------

const hasFrameOrientation = typeof VideoFrame !== 'undefined'
    && typeof VideoFrame.prototype === 'object'
    && 'rotation' in VideoFrame.prototype;

const SENSOR_UPRIGHT_ORIENTATION = -90;

const canDeriveOrientation = (): boolean =>
    !hasFrameOrientation && typeof window.orientation === 'number';

const deriveRotation = (): number =>
    ((window.orientation - SENSOR_UPRIGHT_ORIENTATION) % 360 + 360) % 360;

// Frames a worker-hosted generator may be behind before new ones are dropped, and
// the consecutive-drop count after which a generator is considered stalled for good.
const SINK_MAX_IN_FLIGHT = 3;
const SINK_STALL_DROP_LIMIT = 30;
// A worker that never reports its capabilities must not hang the media startup.
const MEDIA_WORKER_PROBE_TIMEOUT_MS = 3000;

// Hosts the DedicatedWorker-only halves of mediacapture-transform. Multiplexed by
// id so a single worker serves every capture source and every presentation sink.
const MEDIA_WORKER_SRC = `
const sources = new Map();
const sinks = new Map();
const MAX_IN_FLIGHT = ${SINK_MAX_IN_FLIGHT};
const STALL_DROP_LIMIT = ${SINK_STALL_DROP_LIMIT};

self.postMessage({
    type: 'caps',
    processor: (typeof MediaStreamTrackProcessor !== 'undefined'),
    generator: (typeof VideoTrackGenerator !== 'undefined')
});

async function startSource(id, track) {
    let reader;
    try {
        reader = new MediaStreamTrackProcessor({ track: track }).readable.getReader();
    } catch (err) {
        try { track.stop(); } catch (e) {}
        self.postMessage({ type: 'sourceFailed', id: id });
        return;
    }
    // Settles the page's rung choice before any frame: on failure it falls
    // through to its own processor in the same call instead of erroring later.
    self.postMessage({ type: 'sourceStarted', id: id });
    const state = { reader: reader, track: track, inFlight: 0 };
    sources.set(id, state);
    try {
        for (;;) {
            const result = await reader.read();
            if (result.done) break;
            const frame = result.value;
            // Stopped while a read was outstanding.
            if (sources.get(id) !== state) { frame.close(); return; }
            // The page has not drained what it already has, so this frame would only
            // add latency and pin GPU memory: drop it and keep reading fresher ones.
            if (state.inFlight >= MAX_IN_FLIGHT) { frame.close(); continue; }
            state.inFlight++;
            self.postMessage({ type: 'frame', id: id, frame: frame }, [frame]);
        }
    } catch (err) {}
    if (sources.get(id) === state) {
        sources.delete(id);
        try { track.stop(); } catch (e) {}
        self.postMessage({ type: 'sourceEnd', id: id });
    }
}

function stopSource(id) {
    const state = sources.get(id);
    if (!state) return;
    sources.delete(id);
    try { state.reader.cancel(); } catch (e) {}
    try { state.track.stop(); } catch (e) {}
}

function startSink(id) {
    let generator;
    try {
        generator = new VideoTrackGenerator();
    } catch (err) {
        self.postMessage({ type: 'sinkFailed', id: id });
        return;
    }
    sinks.set(id, { writer: generator.writable.getWriter(), drops: 0 });
    // The generator has a track rather than being one; the page needs it for
    // <video>.srcObject, and it is only reachable from here by transfer.
    self.postMessage({ type: 'sinkTrack', id: id, track: generator.track }, [generator.track]);
}

function presentToSink(id, frame) {
    const state = sinks.get(id);
    if (!state) { frame.close(); return; }
    // A generator whose consumer stopped pulling stays backpressured forever, so
    // drop rather than queue, and give the sink up once it is clearly stalled.
    if (state.writer.desiredSize !== null && state.writer.desiredSize <= 0) {
        frame.close();
        self.postMessage({ type: 'sinkAck', id: id });
        if (++state.drops >= STALL_DROP_LIMIT) {
            closeSink(id);
            self.postMessage({ type: 'sinkError', id: id });
        }
        return;
    }
    state.drops = 0;
    // write() consumes the frame on success; on rejection it does not, so it is
    // closed here to avoid leaking it.
    state.writer.write(frame).then(function () {
        self.postMessage({ type: 'sinkAck', id: id });
    }, function () {
        try { frame.close(); } catch (e) {}
        self.postMessage({ type: 'sinkAck', id: id });
        closeSink(id);
        self.postMessage({ type: 'sinkError', id: id });
    });
}

function closeSink(id) {
    const state = sinks.get(id);
    if (!state) return;
    sinks.delete(id);
    try { state.writer.close(); } catch (e) {}
}

self.onmessage = (e) => {
    const m = e.data;
    if (!m) return;
    switch (m.type) {
        case 'source': startSource(m.id, m.track); break;
        case 'sourceAck': {
            const state = sources.get(m.id);
            if (state && state.inFlight > 0) state.inFlight--;
            break;
        }
        case 'sourceStop': stopSource(m.id); break;
        case 'sink': startSink(m.id); break;
        case 'present': presentToSink(m.id, m.frame); break;
        case 'sinkClose': closeSink(m.id); break;
    }
};
`;

// Worklet for the shim capture path: hands raw channel data to the page, which
// packs it into AudioData. Kept tiny because it runs on the audio render thread.
const SHIM_AUDIO_WORKLET_SRC = `
registerProcessor('mstp-shim', class extends AudioWorkletProcessor {
    constructor() {
        super();
        // Handed a port, channel data goes straight to its holder (the socket
        // worker) instead of through the page.
        this.out = this.port;
        this.port.onmessage = (e) => {
            if (e.data && e.data.port) this.out = e.data.port;
        };
    }
    process(inputs) {
        const input = inputs[0];
        if (input && input.length > 0 && input[0] && input[0].length > 0) {
            this.out.postMessage(input);
        }
        return true;
    }
});
`;

/** Which of the worker-only interfaces the media worker has. */
interface WorkerCaps {
    processor: boolean;
    generator: boolean;
}

/** A capture source the media worker reads for the page. */
interface WorkerSource {
    onStart(): void;
    onFrame(frame: VideoFrame): void;
    onEnd(failed: boolean): void;
}

/** A presentation sink the media worker holds for the page. */
interface WorkerSink {
    onTrack(track: MediaStreamTrack | null): void;
    onFail(): void;
    onAck(): void;
}

/** A MediaStreamTrackProcessor-alike: the track's frames, and how to stop reading them. */
interface TrackProcessor {
    readable: ReadableStream<VideoFrame | AudioData>;
    close(): void;
}

/** Where decoded frames are presented: a track for a `<video>`, fed one frame at a time. */
interface VideoSink {
    track: MediaStreamTrack;
    readonly alive: boolean;
    /** Hands a frame over; true when the sink took ownership of it. */
    write(frame: VideoFrame): boolean;
    close(): void;
}

let mediaWorker: Worker | null = null;
let mediaWorkerProbe: Promise<WorkerCaps | null> | null = null;
let mediaWorkerSeq = 0;
// Set once the worker's processor failed to read a transferred track: a second
// track would fail the same way, so the worker capture rung is not offered again.
let mediaWorkerTrackUnsupported = false;
const mediaWorkerSources = new Map<number, WorkerSource>();
const mediaWorkerSinks = new Map<number, WorkerSink>();

// Which path a session settled on, said once: knowing that a client fell back to a
// canvas readback is the difference between explaining its CPU cost and guessing.
const loggedMediaPaths = new Set<string>();
const logMediaPath = (message: string): void => {
    if (loggedMediaPaths.has(message)) return;
    loggedMediaPaths.add(message);
    console.info(`[Media] ${message}`);
};

// Every client of the worker gives up when it dies; from then on callers fall back
// to the DOM shims and the canvas rather than restarting a worker that just failed.
const failMediaWorker = (): void => {
    mediaWorker = null;
    mediaWorkerProbe = Promise.resolve(null);
    const sources = Array.from(mediaWorkerSources.values());
    const sinks = Array.from(mediaWorkerSinks.values());
    mediaWorkerSources.clear();
    mediaWorkerSinks.clear();
    sources.forEach(source => source.onEnd(true));
    sinks.forEach(sink => sink.onFail());
};

// Create the shared media worker and resolve once it has reported which of the
// worker-only interfaces it actually has. Resolves null when there is no worker or
// it has neither, so callers can fall back without probing again.
const ensureMediaWorker = (): Promise<WorkerCaps | null> => {
    if (mediaWorkerProbe) return mediaWorkerProbe;
    mediaWorkerProbe = new Promise((resolve) => {
        let worker: Worker;
        try {
            const workerURL = URL.createObjectURL(new Blob([MEDIA_WORKER_SRC], { type: 'text/javascript' }));
            worker = new Worker(workerURL);
            // The worker holds its own reference to the fetched script.
            URL.revokeObjectURL(workerURL);
        } catch (err) {
            console.warn('[Media] media worker unavailable:', err);
            resolve(null);
            return;
        }

        let settled = false;
        const settle = (caps: WorkerCaps | null): void => {
            if (settled) return;
            settled = true;
            clearTimeout(probeTimer);
            if (!caps) {
                try { worker.terminate(); } catch (e) {}
            } else {
                mediaWorker = worker;
            }
            resolve(caps);
        };
        const probeTimer = setTimeout(() => settle(null), MEDIA_WORKER_PROBE_TIMEOUT_MS);

        worker.onerror = (event: ErrorEvent) => {
            if (!settled) {
                console.warn('[Media] media worker failed to start:', event.message || event);
                settle(null);
                return;
            }
            console.warn('[Media] media worker error:', event.message || event);
            try { worker.terminate(); } catch (e) {}
            failMediaWorker();
        };

        worker.onmessage = (e: MessageEvent<unknown>) => {
            if (!isRecord(e.data)) return;
            const m = e.data;
            const id = Number(m.id);
            switch (m.type) {
                case 'caps':
                    // Nothing worker-only here: not worth keeping the worker alive.
                    settle((m.processor || m.generator) ? { processor: Boolean(m.processor), generator: Boolean(m.generator) } : null);
                    return;
                case 'frame': {
                    if (!(m.frame instanceof VideoFrame)) return;
                    const source = mediaWorkerSources.get(id);
                    if (source) source.onFrame(m.frame);
                    else m.frame.close();
                    return;
                }
                case 'sourceStarted': {
                    const source = mediaWorkerSources.get(id);
                    if (source) source.onStart();
                    return;
                }
                case 'sourceEnd':
                case 'sourceFailed': {
                    if (m.type === 'sourceFailed') mediaWorkerTrackUnsupported = true;
                    const source = mediaWorkerSources.get(id);
                    if (source) source.onEnd(m.type === 'sourceFailed');
                    return;
                }
                case 'sinkTrack': {
                    const track = m.track instanceof MediaStreamTrack ? m.track : null;
                    const sink = mediaWorkerSinks.get(id);
                    if (sink) sink.onTrack(track);
                    else { try { track?.stop(); } catch (err) {} }
                    return;
                }
                case 'sinkFailed':
                case 'sinkError': {
                    const sink = mediaWorkerSinks.get(id);
                    if (sink) sink.onFail();
                    return;
                }
                case 'sinkAck': {
                    const sink = mediaWorkerSinks.get(id);
                    if (sink) sink.onAck();
                    return;
                }
            }
        };
    });
    return mediaWorkerProbe;
};

// Standard capture path: the track is transferred into the worker, which reads it
// with the real MediaStreamTrackProcessor and transfers frames back one at a time.
// Resolves null when the worker cannot read the track, so the caller can take a
// page rung in the same call instead of erroring at the first read.
const createWorkerTrackProcessor = async (track: MediaStreamTrack): Promise<TrackProcessor | null> => {
    const worker = mediaWorker;
    if (!worker) return null;
    // The page keeps the original track for the local preview and the enabled
    // toggle -- transferring it would detach it -- so the worker gets a clone.
    let clone: MediaStreamTrack;
    try {
        clone = track.clone();
        // The original's enabled toggle never reaches a clone, and the page
        // already drops frames while the camera is off.
        clone.enabled = true;
    } catch (err) {
        console.warn('[Media] track clone failed:', err);
        return null;
    }

    const id = ++mediaWorkerSeq;
    let stopped = false;
    const stop = () => {
        if (stopped) return;
        stopped = true;
        mediaWorkerSources.delete(id);
        if (mediaWorker) mediaWorker.postMessage({ type: 'sourceStop', id });
        // A no-op once the clone has been transferred away; the worker stops its own.
        try { clone.stop(); } catch (err) {}
        // Lets a reader waiting on the next frame settle instead of hanging.
        if (streamController) { try { streamController.close(); } catch (err) {} }
    };

    let streamController: ReadableStreamDefaultController<VideoFrame> | null = null;
    let settleStart: (value: boolean) => void = () => {};
    const started = new Promise<boolean>((resolve) => { settleStart = resolve; });
    const readable = new ReadableStream<VideoFrame>({
        start(controller) {
            streamController = controller;
            mediaWorkerSources.set(id, {
                onStart() { settleStart(true); },
                onFrame(frame) {
                    if (stopped) { frame.close(); return; }
                    // Enqueue only what the encoder is keeping up with.
                    if (controller.desiredSize !== null && controller.desiredSize <= 0) frame.close();
                    else controller.enqueue(frame);
                    if (mediaWorker) mediaWorker.postMessage({ type: 'sourceAck', id });
                },
                onEnd(failed) {
                    settleStart(false);
                    mediaWorkerSources.delete(id);
                    if (stopped) return;
                    stopped = true;
                    try {
                        if (failed) controller.error(new Error('worker MediaStreamTrackProcessor failed'));
                        else controller.close();
                    } catch (err) {}
                }
            });
        },
        cancel() { stop(); }
    });

    try {
        worker.postMessage({ type: 'source', id, track: clone }, [clone]);
    } catch (err) {
        // No transferable MediaStreamTrack here after all.
        console.warn('[Media] track transfer failed:', err);
        mediaWorkerSources.delete(id);
        stopped = true;
        try { clone.stop(); } catch (e) {}
        return null;
    }

    if (!(await started)) return null;
    return { readable, close: stop };
};

// Shim capture path for engines with no processor at all (Firefox today).
const createShimVideoSource = (track: MediaStreamTrack, controller: ReadableStreamDefaultController<VideoFrame | AudioData>): (() => void) => {
    const video = document.createElement('video');
    video.muted = true;
    video.playsInline = true;
    video.autoplay = true;
    video.disableRemotePlayback = true;
    // Visually inert but still in the DOM and painted: a fully detached <video> is
    // allowed to stop producing frames.
    video.style.cssText = 'position:fixed; top:0; left:0; width:1px; height:1px; opacity:0; pointer-events:none;';
    document.body.appendChild(video);
    video.srcObject = new MediaStream([track]);

    let closed = false;
    let usesFrameCallback = false;
    let handle: number | null = null;
    let canvas: HTMLCanvasElement | null = null;
    let canvasCtx: CanvasRenderingContext2D | null = null;
    let needsReadback = false;

    const teardown = () => {
        if (closed) return;
        closed = true;
        if (handle !== null) {
            if (usesFrameCallback) {
                try { video.cancelVideoFrameCallback(handle); } catch (err) {}
            } else {
                cancelAnimationFrame(handle);
            }
            handle = null;
        }
        try { video.srcObject = null; } catch (err) {}
        video.remove();
    };

    const schedule = () => {
        if (closed) return;
        usesFrameCallback = (typeof video.requestVideoFrameCallback === 'function');
        handle = usesFrameCallback ? video.requestVideoFrameCallback(onFrame) : requestAnimationFrame(onFrame);
    };

    function onFrame(now: number, metadata?: VideoFrameCallbackMetadata): void {
        handle = null;
        if (closed) return;
        if (track.readyState === 'ended') {
            teardown();
            try { controller.close(); } catch (err) {}
            return;
        }
        // Skip the work entirely while the encoder is behind.
        const draining = (controller.desiredSize === null || controller.desiredSize > 0);
        if (draining && video.readyState >= 2 && video.videoWidth > 0) {
            const timestamp = Math.round(metadata && metadata.mediaTime != null
                ? metadata.mediaTime * 1e6
                : performance.now() * 1000);
            let frame: VideoFrame | null = null;
            try {
                // Zero-copy where the engine takes a video element: no CPU readback.
                if (needsReadback) throw new Error('readback');
                frame = new VideoFrame(video, { timestamp });
            } catch (err) {
                // Engines that reject HTMLVideoElement fall back to a canvas readback,
                // latched so the rejection is not re-thrown on every single frame.
                needsReadback = true;
                if (!canvas) {
                    canvas = document.createElement('canvas');
                    canvasCtx = canvas.getContext('2d', { desynchronized: true, willReadFrequently: true });
                }
                if (canvas.width !== video.videoWidth || canvas.height !== video.videoHeight) {
                    canvas.width = video.videoWidth;
                    canvas.height = video.videoHeight;
                }
                try {
                    if (canvasCtx) {
                        canvasCtx.drawImage(video, 0, 0);
                        frame = new VideoFrame(canvas, { timestamp });
                    }
                } catch (readbackErr) {}
            }
            if (frame) controller.enqueue(frame);
        }
        schedule();
    }

    video.play().catch(() => {});
    schedule();

    return teardown;
};

const createShimAudioSource = (track: MediaStreamTrack, controller: ReadableStreamDefaultController<VideoFrame | AudioData>): (() => void) => {
    let closed = false;
    let audioCtx: AudioContext | null = null;
    let sourceNode: MediaStreamAudioSourceNode | null = null;
    let workletNode: AudioWorkletNode | null = null;

    const teardown = () => {
        closed = true;
        if (workletNode) {
            workletNode.port.onmessage = null;
            try { workletNode.disconnect(); } catch (err) {}
            workletNode = null;
        }
        if (sourceNode) {
            try { sourceNode.disconnect(); } catch (err) {}
            sourceNode = null;
        }
        if (audioCtx) {
            const ctx = audioCtx;
            audioCtx = null;
            if (ctx.state !== 'closed') ctx.close().catch(() => {});
        }
    };

    void (async () => {
        let workletURL = null;
        try {
            const ctx = new (window.AudioContext || window.webkitAudioContext)();
            audioCtx = ctx;
            workletURL = URL.createObjectURL(new Blob([SHIM_AUDIO_WORKLET_SRC], { type: 'application/javascript' }));
            await ctx.audioWorklet.addModule(workletURL);
            if (closed) { teardown(); return; }

            sourceNode = ctx.createMediaStreamSource(new MediaStream([track]));
            workletNode = new AudioWorkletNode(ctx, 'mstp-shim');
            sourceNode.connect(workletNode);

            // AudioEncoder wants a gap-free, monotonic timeline, which a wall clock
            // read at message-delivery time does not give.
            let sampleCursor = 0;
            workletNode.port.onmessage = ({ data }: MessageEvent<unknown>) => {
                const channels = Array.isArray(data) ? data.filter((ch) => ch instanceof Float32Array) : [];
                if (closed || channels.length === 0) return;
                const numberOfFrames = channels[0].length;
                const numberOfChannels = channels.length;
                const timestamp = Math.round(sampleCursor / ctx.sampleRate * 1e6);
                sampleCursor += numberOfFrames;
                if (controller.desiredSize !== null && controller.desiredSize <= 0) return;

                // "f32" is the interleaved layout.
                const interleaved = new Float32Array(numberOfFrames * numberOfChannels);
                for (let i = 0; i < numberOfFrames; i++) {
                    for (let ch = 0; ch < numberOfChannels; ch++) {
                        interleaved[i * numberOfChannels + ch] = channels[ch][i];
                    }
                }
                controller.enqueue(new AudioData({
                    format: 'f32',
                    sampleRate: ctx.sampleRate,
                    numberOfFrames,
                    numberOfChannels,
                    timestamp,
                    data: interleaved
                }));
            };
        } catch (err) {
            teardown();
            try { controller.error(err); } catch (controllerErr) {}
        } finally {
            if (workletURL) URL.revokeObjectURL(workletURL);
        }
    })();

    return teardown;
};

const createShimTrackProcessor = (track: MediaStreamTrack): TrackProcessor => {
    logMediaPath(`${track.kind} capture: DOM shim (no MediaStreamTrackProcessor in this browser).`);
    let teardown = (): void => {};
    let streamController: ReadableStreamDefaultController<VideoFrame | AudioData> | null = null;
    const readable = new ReadableStream<VideoFrame | AudioData>({
        start(controller) {
            streamController = controller;
            teardown = (track.kind === 'video')
                ? createShimVideoSource(track, controller)
                : createShimAudioSource(track, controller);
        },
        cancel() { teardown(); }
    });
    return {
        readable,
        close: () => {
            teardown();
            // Lets a reader waiting on the next frame settle instead of hanging.
            try { streamController?.close(); } catch (err) {}
        }
    };
};

// Capture side. Returns a MediaStreamTrackProcessor-alike: { readable, close() }.
// A worker reader keeps every frame off the page's thread, so it is asked first;
// the page's own processor is the rung below it, not above. The standard
// processor is worker-only and video-only, so audio starts at the page rung.
const createTrackProcessor = async (track: MediaStreamTrack): Promise<TrackProcessor> => {
    if (track.kind === 'video' && !mediaWorkerTrackUnsupported) {
        const caps = await ensureMediaWorker();
        if (caps && caps.processor) {
            const processor = await createWorkerTrackProcessor(track);
            if (processor) {
                logMediaPath('video capture: MediaStreamTrackProcessor in the media worker.');
                return processor;
            }
        }
    }
    if (hasWindowTrackProcessor) {
        try {
            const processor = new MediaStreamTrackProcessor({ track });
            logMediaPath(`${track.kind} capture: MediaStreamTrackProcessor on the page.`);
            // The native processor's readable ends with its track, so there is
            // nothing of our own to unwind.
            return { readable: processor.readable, close: () => {} };
        } catch (err) {
            console.warn('[Media] page MediaStreamTrackProcessor failed:', err);
        }
    }
    return createShimTrackProcessor(track);
};

// Chromium's generator, which is a track rather than having one.
const createWindowVideoSink = (onFail?: () => void): VideoSink | null => {
    let generator: MediaStreamTrackGenerator | undefined;
    let writer: WritableStreamDefaultWriter<VideoFrame>;
    try {
        if (typeof MediaStreamTrackGenerator === 'undefined') throw new Error('no MediaStreamTrackGenerator');
        generator = new MediaStreamTrackGenerator({ kind: 'video' });
        writer = generator.writable.getWriter();
    } catch (err) {
        console.warn('[Media] MediaStreamTrackGenerator unavailable:', err);
        if (generator) { try { generator.stop(); } catch (e) {} }
        return null;
    }

    const track = generator;
    let dead = false;
    let drops = 0;
    const die = (): void => {
        if (dead) return;
        dead = true;
        writer.close().catch(() => {});
        try { track.stop(); } catch (err) {}
        if (onFail) onFail();
    };

    return {
        track,
        get alive() { return !dead; },
        // Returns true when the sink took ownership of the frame.
        write(frame) {
            if (dead) return false;
            if (writer.desiredSize !== null && writer.desiredSize <= 0) {
                frame.close();
                if (++drops >= SINK_STALL_DROP_LIMIT) {
                    console.warn('[Media] video sink stalled; falling back to the canvas.');
                    die();
                }
                return true;
            }
            drops = 0;
            writer.write(frame).catch(() => {
                try { frame.close(); } catch (err) {}
                die();
            });
            return true;
        },
        close() {
            if (dead) return;
            dead = true;
            writer.close().catch(() => {});
            try { track.stop(); } catch (err) {}
        }
    };
};

// Standard sink: the worker builds the generator and transfers its track back here
// for <video>.srcObject; decoded frames are transferred the other way.
const createWorkerVideoSink = async (onFail?: () => void): Promise<VideoSink | null> => {
    const worker = mediaWorker;
    if (!worker) return null;
    const id = ++mediaWorkerSeq;
    let dead = false;
    let inFlight = 0;

    const track = await new Promise<MediaStreamTrack | null>((resolve) => {
        mediaWorkerSinks.set(id, {
            onTrack: resolve,
            onFail() {
                mediaWorkerSinks.delete(id);
                const wasLive = !dead;
                dead = true;
                resolve(null);
                if (wasLive && onFail) onFail();
            },
            onAck() { if (inFlight > 0) inFlight--; }
        });
        try {
            worker.postMessage({ type: 'sink', id });
        } catch (err) {
            console.warn('[Media] media worker sink request failed:', err);
            mediaWorkerSinks.delete(id);
            dead = true;
            resolve(null);
        }
    });
    if (!track) return null;

    const close = (): void => {
        if (dead) return;
        dead = true;
        mediaWorkerSinks.delete(id);
        if (mediaWorker) mediaWorker.postMessage({ type: 'sinkClose', id });
        try { track.stop(); } catch (err) {}
    };

    return {
        track,
        get alive() { return !dead; },
        write(frame) {
            if (dead) return false;
            // Backpressure: the worker acks each frame it hands to the generator.
            if (inFlight >= SINK_MAX_IN_FLIGHT) {
                frame.close();
                return true;
            }
            try {
                worker.postMessage({ type: 'present', id, frame }, [frame]);
                inFlight++;
            } catch (err) {
                try { frame.close(); } catch (e) {}
                close();
                if (onFail) onFail();
            }
            return true;
        },
        close
    };
};

// Presentation side. Resolves to { track, write(frame), close() }, or null when the
// browser has no generator at all and the caller should paint a canvas instead.
// onFail is called if a live sink dies later, so the caller can go back to canvas.
// The worker's VideoTrackGenerator outranks the page's MediaStreamTrackGenerator,
// so the worker is asked first and the page generator is taken only once it has
// reported it holds no generator of its own.
const createVideoSink = async (onFail?: () => void): Promise<VideoSink | null> => {
    const caps = await ensureMediaWorker();
    if (caps && caps.generator) {
        const sink = await createWorkerVideoSink(onFail);
        if (sink) {
            logMediaPath('video sink: VideoTrackGenerator in the media worker.');
            return sink;
        }
    }
    if (hasWindowTrackGenerator) {
        const sink = createWindowVideoSink(onFail);
        if (sink) {
            logMediaPath('video sink: MediaStreamTrackGenerator on the page.');
            return sink;
        }
    }
    logMediaPath('video sink: 2D canvas - no track generator in this browser, so every '
        + 'frame is drawn by hand instead of being handed to a <video> element.');
    return null;
};

const MSG_TYPE = {
    VIDEO_FRAME: 0x01,
    AUDIO_FRAME: 0x02,
    VIDEO_CONFIG: 0x03,
    PCM_FRAME: 0x04,
};

// ---------------------------------------------------------------------------
// Room socket in a worker. The page's thread is otherwise between the socket
// and every remote voice: anything occupying it -- a getUserMedia prompt, a
// start-menu render -- stops audio being delivered for as long as it lasts.
// Here the worker owns the WebSocket, decodes AUDIO_FRAME (Opus) itself, and
// hands PCM straight down a port to the speaking tile's worklet; PCM_FRAME is
// upsampled the same way. Everything else -- JSON control, video -- reaches
// the page unchanged, and sends keep their order through the worker's port.
// The microphone runs here too: capture frames arrive over a transferred
// track-processor stream or the capture worklet's port, are encoded in this
// worker, and leave framed -- so a stalled page delays outgoing voice no
// more than incoming.
// Gecko still routes a worker's WebSocket delivery through the page's main
// thread, so there a page stall costs what the playback buffer cannot cover;
// Chromium and WebKit deliver to the worker directly.
// ---------------------------------------------------------------------------

const ROOM_SOCKET_WORKER_SRC = `
const AUDIO_FRAME = ${MSG_TYPE.AUDIO_FRAME};
const PCM_FRAME = ${MSG_TYPE.PCM_FRAME};
let ws = null;
const ports = new Map();
const muted = new Set();
const decoders = new Map();
const idDecoder = new TextDecoder();
const hasAudioDecoder = (typeof AudioDecoder !== 'undefined');

function portFor(publicId) {
    const port = ports.get(publicId);
    return (port && !muted.has(publicId)) ? port : null;
}

function decoderFor(publicId) {
    let dec = decoders.get(publicId);
    if (dec && dec.state === 'configured') return dec;
    if (dec) { try { dec.close(); } catch (e) {} }
    dec = new AudioDecoder({
        output: (frame) => {
            const port = portFor(publicId);
            if (!port) { frame.close(); return; }
            const pcm = new Float32Array(frame.allocationSize({ planeIndex: 0, format: 'f32' }) / 4);
            frame.copyTo(pcm, { planeIndex: 0, format: 'f32' });
            frame.close();
            port.postMessage(pcm, [pcm.buffer]);
        },
        // A fresh decoder recovers on the next packet.
        error: () => { decoders.delete(publicId); },
    });
    dec.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 });
    decoders.set(publicId, dec);
    return dec;
}

// True when the frame was consumed here; anything else goes to the page.
function divertAudio(data) {
    if (data.byteLength < 10) return false;
    const type = new Uint8Array(data, 8, 1)[0];
    if (type !== AUDIO_FRAME && type !== PCM_FRAME) return false;
    const publicId = idDecoder.decode(new Uint8Array(data, 0, 8));
    if (!ports.has(publicId)) return false;
    if (muted.has(publicId)) return true;
    if (type === AUDIO_FRAME) {
        if (!hasAudioDecoder) return false;
        try {
            decoderFor(publicId).decode(new EncodedAudioChunk({
                type: 'key', timestamp: performance.now() * 1000, data: data.slice(10) }));
        } catch (err) {
            const dec = decoders.get(publicId);
            if (dec) { decoders.delete(publicId); try { dec.close(); } catch (e) {} }
        }
        return true;
    }
    // 16 kHz mono int16 from an iOS sender, tripled to the 48 kHz context rate.
    const int16 = new Int16Array(data.slice(9));
    const pcm = new Float32Array(int16.length * 3);
    for (let i = 0; i < int16.length; i++) {
        const s = int16[i] < 0 ? int16[i] / 0x8000 : int16[i] / 0x7FFF;
        const at = i * 3;
        pcm[at] = s; pcm[at + 1] = s; pcm[at + 2] = s;
    }
    const port = portFor(publicId);
    if (port) port.postMessage(pcm, [pcm.buffer]);
    return true;
}

// Microphone uplink: capture frames reach this worker directly (a
// transferred track-processor stream, or the capture worklet's port), are
// encoded here, and go out framed -- a stalled page then delays outgoing
// voice no more than incoming.
let micEncoder = null, micActive = false, micId = null, micCursor = 0;
const hasAudioEncoder = (typeof AudioEncoder !== 'undefined');

function micEnsureEncoder() {
    if (!hasAudioEncoder) return null;
    if (micEncoder && micEncoder.state === 'configured') return micEncoder;
    if (micEncoder) { try { micEncoder.close(); } catch (e) {} }
    micEncoder = new AudioEncoder({
        output: (chunk) => {
            if (!micActive || !micId || !ws || ws.readyState !== 1) return;
            const msg = new Uint8Array(10 + chunk.byteLength);
            msg.set(micId, 0);
            msg[8] = AUDIO_FRAME;
            msg[9] = 0x00;
            chunk.copyTo(msg.subarray(10));
            try { ws.send(msg.buffer); } catch (err) {}
        },
        error: () => { micEncoder = null; },
    });
    micEncoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1, bitrate: 128000 });
    return micEncoder;
}

function micEncode(frame) {
    const enc = micActive ? micEnsureEncoder() : null;
    if (enc) { try { enc.encode(frame); } catch (err) {} }
    frame.close();
}

self.onmessage = (e) => {
    const m = e.data;
    if (m.type === 'micState') {
        if (m.active !== undefined) micActive = !!m.active;
        if (m.id !== undefined) micId = m.id;
        return;
    }
    if (m.type === 'micStream') {
        const reader = m.readable.getReader();
        (async () => {
            for (;;) {
                let r;
                try { r = await reader.read(); } catch (err) { break; }
                if (r.done) break;
                micEncode(r.value);
            }
        })();
        return;
    }
    if (m.type === 'micPort') {
        // Channel arrays from the capture worklet; mono, at its context rate.
        const rate = m.sampleRate || 48000;
        micCursor = 0;
        m.port.onmessage = (ev) => {
            const channels = ev.data;
            if (!micActive || !channels || !channels[0]) return;
            const n = channels[0].length;
            const frame = new AudioData({
                format: 'f32', sampleRate: rate, numberOfFrames: n,
                numberOfChannels: 1,
                timestamp: Math.round(micCursor / rate * 1e6), data: channels[0] });
            micCursor += n;
            micEncode(frame);
        };
        return;
    }
    if (m.type === 'micStop') {
        micActive = false;
        if (micEncoder) { try { micEncoder.close(); } catch (err) {} micEncoder = null; }
        return;
    }
    if (m.type === 'audioPort') { ports.set(m.publicId, m.port); return; }
    if (m.type === 'audioState') { m.active ? muted.delete(m.publicId) : muted.add(m.publicId); return; }
    if (m.type === 'audioClose') {
        ports.delete(m.publicId);
        muted.delete(m.publicId);
        const dec = decoders.get(m.publicId);
        if (dec) { decoders.delete(m.publicId); try { dec.close(); } catch (err) {} }
        return;
    }
    if (m.type === 'open') {
        ws = new WebSocket(m.url);
        ws.binaryType = 'arraybuffer';
        ws.onopen = () => self.postMessage({ type: 'open' });
        ws.onerror = () => self.postMessage({ type: 'error' });
        ws.onclose = (ev) => {
            self.postMessage({ type: 'close', code: ev.code, reason: ev.reason, wasClean: ev.wasClean });
            ws = null;
        };
        ws.onmessage = (ev) => {
            const d = ev.data;
            if (d instanceof ArrayBuffer) {
                if (divertAudio(d)) return;
                self.postMessage({ type: 'message', data: d }, [d]);
                return;
            }
            self.postMessage({ type: 'message', data: d });
        };
        return;
    }
    if (!ws) return;
    if (m.type === 'send') {
        try { ws.send(m.data); } catch (err) { /* a closing socket reports through onclose */ }
        return;
    }
    if (m.type === 'close') { try { ws.close(m.code, m.reason); } catch (err) {} }
};
`;

// A WebSocket-shaped handle onto the socket the worker owns. Call sites keep
// the API they had; only the thread the bytes are read on changes.
class RoomSocket {
    readyState: number = WebSocket.CONNECTING;
    binaryType = 'arraybuffer';
    onopen: (() => void) | null = null;
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;
    onclose: ((ev: { code?: unknown; reason?: unknown; wasClean?: unknown }) => void) | null = null;
    // Called instead of onclose when the worker itself dies before it ever
    // spoke: a policy that blocks blob workers reports there, not as a
    // synchronous throw, and the caller retries on a page socket.
    onworkerdead: ((ev: ErrorEvent) => void) | null = null;
    private _listeners: Record<string, ((ev: unknown) => void)[]> = {};
    private _workerSpoke = false;
    private _retiring = false;
    private readonly _worker: Worker;

    /**
     * Open the room's socket in a worker of its own.
     * @param url The socket's address.
     * @throws Error Where no worker can be made.
     */
    constructor(url: string) {
        const workerURL = URL.createObjectURL(new Blob([ROOM_SOCKET_WORKER_SRC], { type: 'text/javascript' }));
        try {
            this._worker = new Worker(workerURL);
        } finally {
            URL.revokeObjectURL(workerURL);
        }
        this._worker.onmessage = (e: MessageEvent<unknown>) => {
            const m = fields(e.data);
            this._workerSpoke = true;
            if (m.type === 'message') {
                const ev = { data: m.data };
                if (this.onmessage) this.onmessage(ev);
                this._emit('message', ev);
                return;
            }
            if (m.type === 'open') {
                this.readyState = WebSocket.OPEN;
                if (this.onopen) this.onopen();
                this._emit('open', {});
                return;
            }
            if (m.type === 'error') { if (this.onerror) this.onerror(m); this._emit('error', m); return; }
            if (m.type === 'close') {
                this.readyState = WebSocket.CLOSED;
                if (this.onclose) this.onclose(m);
                this._emit('close', m);
                this._retire();
            }
        };
        // A worker that died reports like a failed socket, not a silent hang.
        this._worker.onerror = (event: ErrorEvent) => {
            if (this.readyState === WebSocket.CLOSED) return;
            this.readyState = WebSocket.CLOSED;
            this._retire();
            if (!this._workerSpoke && this.onworkerdead) { this.onworkerdead(event); return; }
            if (this.onerror) this.onerror(event);
            if (this.onclose) this.onclose({ code: 1006, reason: '', wasClean: false });
        };
        this._worker.postMessage({ type: 'open', url });
    }

    send(data: string | ArrayBuffer | ArrayBufferView): void {
        if (this.readyState !== WebSocket.OPEN) return;
        if (typeof data === 'string') {
            this._worker.postMessage({ type: 'send', data });
            return;
        }
        // An ArrayBuffer is transferred rather than copied, so a caller must
        // not keep it; a view is copied.
        const buf = data instanceof ArrayBuffer ? data
            : new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice().buffer;
        this._worker.postMessage({ type: 'send', data: buf }, [buf]);
    }

    close(code?: number, reason?: string): void {
        this.readyState = WebSocket.CLOSING;
        try { this._worker.postMessage({ type: 'close', code, reason }); } catch (err) { /* already gone */ }
        this._retire();
    }

    // Transfers a native track-processor stream for the worker to read,
    // encode, and send: the whole microphone chain then skips the page.
    connectMicStream(readable: ReadableStream<VideoFrame | AudioData>): void {
        try { this._worker.postMessage({ type: 'micStream', readable }, [readable]); } catch (err) {}
    }

    // The capture worklet's line, for engines with no page processor.
    connectMicPort(port: MessagePort, sampleRate: number): void {
        try { this._worker.postMessage({ type: 'micPort', port, sampleRate }, [port]); } catch (err) {}
    }

    setMicActive(active: boolean): void {
        try { this._worker.postMessage({ type: 'micState', active }); } catch (err) {}
    }

    setMicId(idBytes: Uint8Array): void {
        try { this._worker.postMessage({ type: 'micState', id: idBytes }); } catch (err) {}
    }

    stopMic(): void {
        try { this._worker.postMessage({ type: 'micStop' }); } catch (err) {}
    }

    addEventListener(type: string, fn: (ev: unknown) => void): void {
        (this._listeners[type] || (this._listeners[type] = [])).push(fn);
    }

    removeEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this._listeners[type];
        if (!list) return;
        const at = list.indexOf(fn);
        if (at >= 0) list.splice(at, 1);
    }

    // Calls every listener for the type; one throwing does not stop the rest.
    private _emit(type: string, ev: unknown): void {
        const list = this._listeners[type];
        if (!list) return;
        for (const fn of list.slice()) {
            try { fn(ev); } catch (err) {}
        }
    }

    // Hands the worker a speaking tile's line into its playback worklet.
    connectAudio(publicId: string, port: MessagePort): void {
        try { this._worker.postMessage({ type: 'audioPort', publicId, port }, [port]); } catch (err) {}
    }

    setAudioActive(publicId: string, active: boolean): void {
        try { this._worker.postMessage({ type: 'audioState', publicId, active }); } catch (err) {}
    }

    closeAudio(publicId: string): void {
        try { this._worker.postMessage({ type: 'audioClose', publicId }); } catch (err) {}
    }

    // Ends the worker once, whichever side closed the socket.
    private _retire(): void {
        if (this._retiring) return;
        this._retiring = true;
        setTimeout(() => { try { this._worker.terminate(); } catch (err) {} }, 2000);
    }
}

/**
 * Put a language's strings into the elements under a scope that name one.
 * @param scope Where to look.
 * @param t The room's translator.
 */
function applyTranslations(scope: ParentNode, t: Translator): void {
  scope.querySelectorAll<HTMLElement>('[data-i18n]').forEach(el => {
    const key = el.getAttribute('data-i18n') ?? '';
    el.innerHTML = t(key);
  });
  scope.querySelectorAll<HTMLElement>('[data-i18n-placeholder]').forEach(el => {
    const key = el.getAttribute('data-i18n-placeholder') ?? '';
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) el.placeholder = t(key);
  });
  scope.querySelectorAll<HTMLElement>('[data-i18n-title]').forEach(el => {
    const key = el.getAttribute('data-i18n-title') ?? '';
    el.title = t(key);
  });
  scope.querySelectorAll<HTMLElement>('[data-i18n-aria-label]').forEach(el => {
    el.setAttribute('aria-label', t(el.getAttribute('data-i18n-aria-label') ?? ''));
  });
}

/** What the room's route tells the page of the visitor and of the room. */
interface CollabData {
    sessionId: string;
    /** `controller` or `viewer`. */
    userRole: string;
    userToken: string;
    /** `participant` or `readonly` for a viewer. */
    userPermission: string;
    rules: Fields;
    participantJoinUrl: string | undefined;
    readonlyJoinUrl: string | undefined;
}

/**
 * What the room's route put on the page, read field by field.
 * @param value `window.COLLAB_DATA`.
 * @returns The visitor and the room; a field that is no string reads as empty.
 */
function collabDataOf(value: unknown): CollabData {
    const data = fields(value);
    return {
        sessionId: stringOr(data.sessionId) ?? '',
        userRole: stringOr(data.userRole) ?? '',
        userToken: stringOr(data.userToken) ?? '',
        userPermission: stringOr(data.userPermission) ?? '',
        rules: fields(data.rules),
        participantJoinUrl: stringOr(data.participantJoinUrl),
        readonlyJoinUrl: stringOr(data.readonlyJoinUrl),
    };
}

/** A person in the room, as the server's state lists them. */
interface Viewer {
    token: string;
    username: string;
    /** `controller`, `participant`, or `readonly`. */
    permission: string;
    online: boolean;
    publicId: string | undefined;
    has_mk: boolean;
    /** The gamepad slot held, or a list of them for a participant with several controllers. */
    slot: unknown;
    camera: boolean;
    mic: boolean;
}

/**
 * A person of the server's state, read field by field.
 * @param value One entry of a state's `viewers`.
 * @returns The person.
 */
function viewerOf(value: Fields): Viewer {
    return {
        token: stringOr(value.token) ?? '',
        username: stringOr(value.username) ?? '',
        permission: stringOr(value.permission) ?? '',
        online: Boolean(value.online),
        publicId: stringOr(value.publicId),
        has_mk: Boolean(value.has_mk),
        slot: value.slot,
        camera: Boolean(value.camera),
        mic: Boolean(value.mic),
    };
}

/**
 * The gamepad slots a person holds.
 * @param slot A person's `slot`: one, a list, or none.
 * @returns The slots, in the order the person's controllers take them.
 */
function slotsOf(slot: unknown): unknown[] {
    return Array.isArray(slot) ? slot : (slot ? [slot] : []);
}

/** A chat message as the room's socket delivers it. */
interface ChatMessage {
    messageId: string;
    sender: string;
    message: string;
    replyTo: string | undefined;
    timestamp: unknown;
}

/**
 * A chat message of the room's socket, read field by field.
 * @param data The socket's message.
 * @returns The chat message; a field that is no string reads as its text.
 */
function chatMessageOf(data: Fields): ChatMessage {
    return {
        messageId: String(data.messageId),
        sender: String(data.sender),
        message: String(data.message),
        replyTo: stringOr(data.replyTo),
        timestamp: data.timestamp,
    };
}

/** An application of the session's start menu. */
interface App {
    id: string;
    name: string;
    logo: string | undefined;
    running: boolean;
    active: boolean;
}

/**
 * An application of an `app_list`, read field by field.
 * @param value One entry of its `apps`.
 * @returns The application.
 */
function appOf(value: Fields): App {
    return {
        id: String(value.id),
        name: String(value.name),
        logo: stringOr(value.logo) || undefined,
        running: Boolean(value.running),
        active: Boolean(value.active),
    };
}

/** A client's screen, as it reports it: device pixels and their scale. */
interface Resolution {
    width: unknown;
    height: unknown;
    scale: unknown;
}

/** A participant's tile: their camera's decoder and where it paints, and their voice's. */
interface RemoteStream {
    username: string;
    container: HTMLDivElement;
    canvas: HTMLCanvasElement;
    ctx: CanvasRenderingContext2D;
    video: HTMLVideoElement;
    publicId: string | undefined;
    videoMuted: boolean;
    audioMuted: boolean;
    hasReceivedKeyFrame: boolean;
    sink: VideoSink | null;
    sinkShown: boolean;
    sinkRevealed: boolean;
    sinkGeneration: number;
    videoDecoder: VideoDecoder;
    audioDecoder?: AudioDecoder;
    audioContext?: AudioContext;
    workletNode?: AudioWorkletNode;
    analyser?: AnalyserNode;
    speakingData?: Uint8Array<ArrayBuffer>;
}

/**
 * A canvas's 2D context.
 * @param canvas The canvas.
 * @param settings What the context is asked for.
 * @returns The context.
 * @throws Error Where the canvas gives none.
 */
function context2d(canvas: HTMLCanvasElement, settings: CanvasRenderingContext2DSettings): CanvasRenderingContext2D {
    const ctx = canvas.getContext('2d', settings);
    if (!ctx) throw new Error('No 2D context.');
    return ctx;
}

document.addEventListener('DOMContentLoaded', () => {
    const translator = getTranslator(navigator.language);
    const t = translator.t;
    markLanguage(translator.lang);
    document.title = t('pageTitle');

    if (!window.COLLAB_DATA) {
        console.error("Collaboration data not found.");
        return;
    }
    const COLLAB_DATA = collabDataOf(window.COLLAB_DATA);

    // The room's rules (collaboration profiles): what is off is left out here and refused by the server.
    const given = COLLAB_DATA.rules;
    const rule = (name: string): boolean => (Object.hasOwn(given, name) ? Boolean(given[name]) : true);
    const RULES = {
        chat: rule('chat'), webcams: rule('webcams'), microphones: rule('microphones'), app_switcher: rule('app_switcher'),
        gamepads: rule('gamepads'), input_handoff: rule('input_handoff'),
        resolution: Object.hasOwn(given, 'resolution') ? given.resolution : 'follow',
    };
    const FIXED_RESOLUTION = RULES.resolution === 'controller';
    const hideById = (id: string): void => document.getElementById(id)?.classList.add('hidden');
    if (!RULES.chat) document.body.classList.add('no-chat');
    if (!RULES.app_switcher) hideById('start-menu-btn');
    if (!RULES.gamepads) {
        hideById('gamepad-source-box');
        hideById('gaming-mode-btn');
    }
    if (!RULES.webcams) {
        hideById('toggle-video-btn');
        document.getElementById('video-input-select')?.closest('.settings-group')?.classList.add('hidden');
    }
    if (!RULES.microphones) {
        hideById('toggle-mic-btn');
        document.getElementById('audio-input-select')?.closest('.settings-group')?.classList.add('hidden');
    }
    if (!RULES.webcams && !RULES.microphones) hideById('settings-btn');

    if (COLLAB_DATA.userPermission === 'readonly') {
        const localContainer = document.getElementById('local-user-container');
        if (localContainer) {
            localContainer.style.display = 'none';
        }
    }

    if (COLLAB_DATA.userRole === 'viewer') {
        const sourceBox = document.getElementById('gamepad-source-box');
        if (sourceBox) {
            sourceBox.style.display = 'none';
        }
        const startBtn = document.getElementById('start-menu-btn');
        if (startBtn) {
            startBtn.style.display = 'none';
        }
    }


    let localStream: MediaStream | null = null;
    let audioEncoder: { readonly state: string; close(): void } | null = null;
    let videoEncoder: VideoEncoder | null = null;
    let audioProcessor: { close(): void } | null = null;
    let videoProcessor: TrackProcessor | null = null;
    const remoteStreams: Record<string, RemoteStream> = {};
    let mediaInitialized = false;
    let isInitializingMedia = false;
    let isMicOn = false;
    let isWebcamOn = false;
    // Why the last capture came without a camera.
    let cameraRefusal = '';
    // The camera's button pressed again while the camera was being opened for it.
    let cameraCalledOff = false;
    let preferredMicId = localStorage.getItem('collab_preferredMicId') || null;
    let preferredCamId = localStorage.getItem('collab_preferredCamId') || null;
    let localAudioAnalyser: AnalyserNode | null = null;
    let localAudioContext: AudioContext | null = null;
    let localSpeakingData: Uint8Array<ArrayBuffer> | null = null;
    let animationFrameId: number | null = null;
    const WEBCAM_WIDTH = 240;
    const WEBCAM_HEIGHT = 180;
    let lastKnownVolume = Number.parseFloat(localStorage.getItem('collab_iframe_volume') ?? '') || 1.0;
    let isIframeMuted = false;

    const sendVolumeToIframe = (): void => {
        const iframe = findById('session-frame', 'iframe');
        if (iframe && iframe.contentWindow) {
            const vol = isIframeMuted ? 0 : lastKnownVolume;
            iframe.contentWindow.postMessage({ type: 'setVolume', value: vol }, window.location.origin);
            if (isIframeMuted) iframe.contentWindow.postMessage({ type: 'setMute', value: true }, window.location.origin);
        }
    };

    const streamMuteBtn = $('stream-mute-btn');
    const streamVolumeSlider = $('stream-volume-slider', 'input');
    const syncStreamVolumeControls = (): void => {
        query(streamMuteBtn, 'i').className = isIframeMuted ? 'fas fa-volume-mute' : 'fas fa-volume-up';
        streamMuteBtn.classList.toggle('inactive', isIframeMuted);
        streamVolumeSlider.value = String(isIframeMuted ? 0 : lastKnownVolume);
    };
    syncStreamVolumeControls();
    streamVolumeSlider.addEventListener('input', () => {
        const value = Number.parseFloat(streamVolumeSlider.value);
        isIframeMuted = value === 0;
        if (!isIframeMuted) {
            lastKnownVolume = value;
            localStorage.setItem('collab_iframe_volume', String(lastKnownVolume));
        }
        syncStreamVolumeControls();
        sendVolumeToIframe();
    });
    streamMuteBtn.addEventListener('click', () => {
        isIframeMuted = !isIframeMuted;
        syncStreamVolumeControls();
        sendVolumeToIframe();
    });

    const handlePageInteraction = (): void => {
        setTimeout(sendVolumeToIframe, 500);
        ['click', 'keydown', 'touchstart'].forEach(e => document.removeEventListener(e, handlePageInteraction));
    };
    ['click', 'keydown', 'touchstart'].forEach(e => document.addEventListener(e, handlePageInteraction));
    window.addEventListener('blur', handlePageInteraction);

    let ws: RoomSocket | WebSocket | undefined;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectAttempts = 0;
    let sessionEnded = false;
    const MAX_RECONNECT_ATTEMPTS = 8;
    let username = localStorage.getItem('collab_username');
    let isChatOpen = false;
    const messageStore: Record<string, ChatMessage> = {};
    const MAX_STORED_MESSAGES = 200;
    let replyingTo: ChatMessage | null = null;
    const PEEK_LIFETIME_MS = 6000;
    const MAX_PEEK_BUBBLES = 3;
    const INVITE_FLASH_MS = 1200;
    let notificationAudioCtx: AudioContext | undefined;
    let gamepadIcons: Record<string, HTMLDivElement> = {};
    let mkIcon: HTMLDivElement | null = null;
    const GAMEPAD_COUNT = 4;
    let currentUserState: Viewer[] = [];
    let publicIdToTokenMap: Record<string, string> = {};
    let currentDesignatedSpeaker: string | null = null;
    let localPublicId: string | null = null;
    let localPublicIdBytes: Uint8Array<ArrayBuffer> | null = null;
    let availableAppsList: App[] = [];
    const pendingActions = new Set<string>();
    const textEncoder = new TextEncoder();
    const clientResolutions: Record<string, Resolution> = {};
    let isResolutionLocked = FIXED_RESOLUTION;
    let currentMkOwner: string | null = null;

    const frameResolution = (frame: HTMLElement): { width: number; height: number; scale: number } => {
        const scale = window.devicePixelRatio || 1;
        return {
            width: Math.round(frame.clientWidth * scale),
            height: Math.round(frame.clientHeight * scale),
            scale,
        };
    };

    const scaleDpi = (scale: number): number => Math.min(288, Math.max(96, Math.round(scale * 4) * 24));

    const resizeFrameTo = (frameWindow: Window, res: Resolution): void => {
        const origin = window.location.origin;
        frameWindow.postMessage({ type: 'setManualResolution', width: res.width, height: res.height }, origin);
        frameWindow.postMessage({ type: 'settings', settings: { scaling_dpi: scaleDpi(Number(res.scale) || 1) } }, origin);
    };

    const applyAutoResolution = (): void => {
        if (COLLAB_DATA.userRole !== 'controller') return;
        const targetToken = currentMkOwner || COLLAB_DATA.userToken;
        const iframe = findById('session-frame', 'iframe');
        if (!iframe || !iframe.contentWindow) return;

        if (isResolutionLocked) return;

        if (targetToken === COLLAB_DATA.userToken) {
            console.log("[Controller] MK owner is controller. Resetting resolution to window.");
            iframe.contentWindow.postMessage({ type: 'resetResolutionToWindow' }, window.location.origin);
        } else {
            const res = clientResolutions[targetToken];
            if (res) {
                console.log(`[Controller] Auto-syncing resolution to MK owner (${targetToken}): ${String(res.width)}x${String(res.height)}`);
                resizeFrameTo(iframe.contentWindow, res);
            }
        }
    };

    const videoToggleHandle = findById('video-toggle-handle');
    let isVideoGridVisible = true;
    const settingsModalOverlay = $('settings-modal-overlay');
    const settingsModalCloseBtn = $('settings-modal-close');
    const usernameModalOverlay = $('username-modal-overlay');
    const noticeModalOverlay = $('notice-modal-overlay');
    // What gives the focus back as each window over the room closes.
    const releases = new Map<HTMLElement, () => void>();
    const closeWindow = (overlay: HTMLElement): void => {
        overlay.classList.add('hidden');
        releases.get(overlay)?.();
        releases.delete(overlay);
    };
    const openWindow = (overlay: HTMLElement, dismiss?: () => void, first?: HTMLElement): void => {
        overlay.classList.remove('hidden');
        releases.get(overlay)?.();
        releases.set(overlay, holdFocus(overlay, dismiss, first));
    };
    /** Have a part of the page that is no button press as one from the keyboard. */
    const pressByKey = (part: HTMLElement): void => part.addEventListener('keydown', (e) => {
        if ((e.key !== 'Enter' && e.key !== ' ') || e.target !== part) return;
        e.preventDefault();
        part.click();
    });
    const showNotice = (message: string, title = t('alerts.errorTitle')): void => {
        $('notice-modal-title').textContent = title;
        $('notice-modal-message').textContent = message;
        openWindow(noticeModalOverlay, () => closeWindow(noticeModalOverlay), $('notice-modal-close'));
    };
    $('notice-modal-close').addEventListener('click', () => closeWindow(noticeModalOverlay));
    const audioInputSelect = $('audio-input-select', 'select');
    const videoInputSelect = $('video-input-select', 'select');
    const reloadStreamBtn = $('reload-stream-btn');
    const gamingModeBtn = $('gaming-mode-btn');
    const videoGrid = $('video-grid');
    const videoStrip = $('video-strip');
    const videoGridContent = $('video-grid-content');
    const localVideo = $('local-video', 'video');
    const localContainer = $('local-user-container');
    const toggleMicBtn = $('toggle-mic-btn');
    const toggleVideoBtn = $('toggle-video-btn');
    const settingsBtn = $('settings-btn');
    const chatForm = $('chat-form');
    const chatInput = $('chat-input', 'input');
    const chatDock = $('chat-dock');
    const chatTab = $('chat-tab');
    const chatScroll = $('chat-messages-scroll');
    const chatPeek = $('chat-peek');
    const inviteTile = $('invite-tile');
    const inviteBtn = $('invite-btn');

    localContainer.dataset.userToken = COLLAB_DATA.userToken;
    if (COLLAB_DATA.userRole !== 'controller' && RULES.gamepads) gamingModeBtn.classList.remove('hidden');

    const initNotificationAudio = (): void => {
        if (notificationAudioCtx) return;
        try {
            notificationAudioCtx = new (window.AudioContext || window.webkitAudioContext)();
            console.log('Notification AudioContext initialized.');
        } catch (e) {
            console.error("Web Audio API is not supported in this browser.", e);
        }
    };

    // Tile contexts start suspended until a gesture; any gesture wakes them.
    const unlockAllAudio = (): void => {
        Object.values(remoteStreams).forEach(stream => {
            if (stream.audioContext && !stream.audioMuted && stream.audioContext.state === 'suspended') {
                stream.audioContext.resume().catch(() => {});
            }
        });
    };
    document.addEventListener('pointerdown', unlockAllAudio, true);
    document.addEventListener('keydown', unlockAllAudio, true);


    const audioWorkletCode = `
      class AudioPlayerProcessor extends AudioWorkletProcessor {
        constructor() {
          super();
          this.audioBufferQueue = [];
          this.currentAudioData = null;
          this.currentDataOffset = 0;
          // Adaptive jitter depth. Output starts once target packets are
          // queued; each mid-stream underrun deepens the target by one, a
          // clean stretch decays it back, and standing depth above it is
          // trimmed a packet at a time -- so steady latency sits at the
          // smallest depth the delivery path has recently proven to hold.
          this.TARGET_MIN = 2;
          this.TARGET_MAX = 4;
          this.MAX_BUFFER_PACKETS = 5;
          this.target = this.TARGET_MIN;
          this.priming = true;
          this.overCount = 0;
          this.cleanCount = 0;
          // Packets left at the moment one is pulled, tracked at its minimum:
          // the slack that proves a shallower target safe.
          this.shiftSlackMin = Infinity;

          this.enqueue = (pcmData) => {
            if (this.audioBufferQueue.length >= this.MAX_BUFFER_PACKETS) {
                this.audioBufferQueue.shift(); // Drop the oldest packet to reduce latency
            }
            this.audioBufferQueue.push(pcmData);
          };
          this.port.onmessage = (event) => {
            const data = event.data;
            // The socket worker's own line in: packets then reach this
            // processor whatever the page's thread is doing.
            if (data && data.port) {
                data.port.onmessage = (m) => this.enqueue(m.data);
                return;
            }
            this.enqueue(data);
          };
        }

        process(inputs, outputs, parameters) {
            const outputChannel = outputs[0][0];
            if (!outputChannel) return true;

            if (this.priming) {
                if (this.audioBufferQueue.length < this.target) {
                    outputChannel.fill(0);
                    return true;
                }
                this.priming = false;
            }

            const samplesPerBuffer = outputChannel.length;
            let currentSampleIndex = 0;

            while (currentSampleIndex < samplesPerBuffer) {
                if (!this.currentAudioData || this.currentDataOffset >= this.currentAudioData.length) {
                    if (this.audioBufferQueue.length > 0) {
                        const slack = this.audioBufferQueue.length - 1;
                        if (slack < this.shiftSlackMin) this.shiftSlackMin = slack;
                        this.currentAudioData = this.audioBufferQueue.shift();
                        this.currentDataOffset = 0;
                    } else {
                        outputChannel.fill(0, currentSampleIndex);
                        this.priming = true;
                        this.target = Math.min(this.target + 1, this.TARGET_MAX);
                        this.overCount = 0;
                        this.cleanCount = 0;
                        this.shiftSlackMin = Infinity;
                        return true;
                    }
                }

                const samplesToCopy = Math.min(samplesPerBuffer - currentSampleIndex, this.currentAudioData.length - this.currentDataOffset);
                const chunkToCopy = this.currentAudioData.subarray(this.currentDataOffset, this.currentDataOffset + samplesToCopy);

                outputChannel.set(chunkToCopy, currentSampleIndex);

                this.currentDataOffset += samplesToCopy;
                currentSampleIndex += samplesToCopy;
            }

            // Reclaims latency: depth held above target is a standing delay,
            // dropped one packet per window; long clean runs shrink the target.
            if (this.audioBufferQueue.length > this.target) {
                if (++this.overCount >= 250) {
                    this.audioBufferQueue.shift();
                    this.overCount = 0;
                }
            } else {
                this.overCount = 0;
            }
            if (++this.cleanCount >= 2000) {
                this.cleanCount = 0;
                // Decay only over proven slack: a whole packet must have
                // stayed spare at every pull, else a shallower target is a
                // periodic audible probe rather than a reclaim.
                if (this.target > this.TARGET_MIN && this.shiftSlackMin >= 2) this.target--;
                this.shiftSlackMin = Infinity;
            }

            return true;
        }
      }
      registerProcessor('audio-player-processor', AudioPlayerProcessor);
    `;

    const closeLocalAudioContext = (): void => {
        if (!localAudioContext) return;
        if (localAudioContext.state !== 'closed') {
            localAudioContext.close().catch(err => console.warn('[Media] local analyser context close failed:', err));
        }
        localAudioContext = null;
    };

    // WebKit refuses audio capture under any other session type, and the
    // Selkies client in the frame sets 'playback' for its stream but leaves
    // 'play-and-record' alone.
    const claimRecordingAudioSession = (): void => {
        let frameNavigator = null;
        try {
            const iframe = findById('session-frame', 'iframe');
            frameNavigator = iframe && iframe.contentWindow ? iframe.contentWindow.navigator : null;
        } catch (err) {}
        [navigator, frameNavigator].forEach((nav) => {
            try {
                if (nav && nav.audioSession && nav.audioSession.type !== 'play-and-record') {
                    nav.audioSession.type = 'play-and-record';
                }
            } catch (err) {}
        });
    };

    const capture = async (audio: boolean, video: boolean): Promise<MediaStream> => {
        // A device chosen once may be unplugged by now: asked for strictly first, then as a wish.
        const chosen = (id: string | null, strict: boolean): ConstrainDOMString | undefined => (id ? (strict ? { exact: id } : { ideal: id }) : undefined);
        const audioConstraints = (strict: boolean): MediaTrackConstraints => ({
            deviceId: chosen(preferredMicId, strict),
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
            sampleRate: 48000,
            channelCount: 1,
        });

        const videoConstraints = (strict: boolean): MediaTrackConstraints => ({
            deviceId: chosen(preferredCamId, strict),
            width: WEBCAM_WIDTH,
            height: WEBCAM_HEIGHT,
            frameRate: 30
        });

        const asked = (strict: boolean): MediaStreamConstraints => ({
            audio: audio && audioConstraints(strict),
            video: video && videoConstraints(strict),
        });
        try {
            return await navigator.mediaDevices.getUserMedia(asked(true));
        } catch (err) {
            const gone = isRecord(err) && (err.name === 'OverconstrainedError' || err.name === 'NotFoundError');
            if (!gone || (!preferredMicId && !preferredCamId)) throw err;
            return navigator.mediaDevices.getUserMedia(asked(false));
        }
    };

    const showLocalVideo = (stream: MediaStream): void => {
        localVideo.srcObject = stream;
        localVideo.onloadedmetadata = () => {
            localVideo.play().catch(e => console.warn("Local video autoplay was blocked.", e));
        };
    };

    const mediaRefused = (err: unknown): false => {
        console.error("Error getting user media:", err);
        showNotice(t('alerts.mediaAccessError', { message: messageOf(err) }));
        return false;
    };

    // Opens the camera beside a microphone that goes on as it is.
    const startCamera = async (): Promise<boolean> => {
        try {
            const [track] = (await capture(false, true)).getVideoTracks();
            // The session may have ended meanwhile.
            if (!localStream) {
                track.stop();
                return false;
            }
            track.enabled = false;
            localStream.addTrack(track);
            showLocalVideo(localStream);
            await setupVideoEncoder();
            return true;
        } catch (err) {
            return mediaRefused(err);
        }
    };

    // `quiet` skips the error when the one device the rules allow is missing, as on joining.
    const startMedia = async (quiet = false): Promise<boolean> => {
        if (COLLAB_DATA.userPermission === 'readonly' || (!RULES.webcams && !RULES.microphones)) {
            return false;
        }
        if (mediaInitialized) {
            stopMedia();
        }

        claimRecordingAudioSession();

        try {
            const audio = RULES.microphones;
            cameraRefusal = '';
            let stream: MediaStream;
            try {
                stream = await capture(audio, RULES.webcams);
            } catch (err) {
                if (!audio && quiet) {
                    console.warn('[Media] no camera to join with:', err);
                    return false;
                }
                if (!audio || !RULES.webcams) throw err;
                cameraRefusal = messageOf(err) ?? String(err);
                stream = await capture(audio, false);
            }
            localStream = stream;
            const hasAudio = stream.getAudioTracks().length > 0;

            if (stream.getVideoTracks().length > 0) showLocalVideo(stream);

            closeLocalAudioContext();
            localSpeakingData = null;
            if (hasAudio) {
                const context = new AudioContext();
                localAudioContext = context;
                const source = context.createMediaStreamSource(stream);
                const analyser = context.createAnalyser();
                localAudioAnalyser = analyser;
                analyser.fftSize = 512;
                source.connect(analyser);
            }

            stream.getAudioTracks().forEach(t => t.enabled = isMicOn);
            stream.getVideoTracks().forEach(t => t.enabled = isWebcamOn);

            if (hasAudio) await setupAudioEncoder();

            if (localStream && localStream.getVideoTracks().length > 0) {
                await setupVideoEncoder();
            }

            mediaInitialized = true;
            return true;
        } catch (err) {
            mediaInitialized = false;
            return mediaRefused(err);
        }
    };

    const handleMediaToggle = async (type: 'mic' | 'video'): Promise<void> => {
        if (isInitializingMedia) {
            if (type === 'video') cameraCalledOff = !cameraCalledOff;
            console.warn("Media initialization is already in progress. Please wait.");
            return;
        }

        if (COLLAB_DATA.userPermission === 'readonly') return;
        if ((type === 'mic' && !RULES.microphones) || (type === 'video' && !RULES.webcams)) return;
        unlockAllAudio();

        // The camera was given back when it went off, or the room was joined with the microphone alone and it may be allowed or plugged in by now.
        const lacksCamera = type === 'video' && !localStream?.getVideoTracks().length;
        const opens = !mediaInitialized || lacksCamera;
        if (opens) {
            isInitializingMedia = true;
            cameraCalledOff = false;
            let ready: boolean;
            try {
                ready = await (mediaInitialized ? startCamera() : startMedia());
            } finally {
                isInitializingMedia = false;
            }
            if (!ready || (type === 'video' && cameraCalledOff)) {
                void giveCameraBack();
                return;
            }
        }

        if (type === 'mic') {
            isMicOn = !isMicOn;
            if (localStream) localStream.getAudioTracks().forEach(t => t.enabled = isMicOn);
            if (ws instanceof RoomSocket) ws.setMicActive(isMicOn);
            sendControlMessage('audio_state', isMicOn);
        } else if (type === 'video') {
            if (localStream && localStream.getVideoTracks().length > 0) {
                isWebcamOn = !isWebcamOn;
                localStream.getVideoTracks().forEach(t => t.enabled = isWebcamOn);
                sendControlMessage('video_state', isWebcamOn);
            } else {
                isWebcamOn = false;
                showNotice(t('alerts.mediaAccessError', { message: cameraRefusal }));
            }
        }

        updateMediaButtonUI();
        // A press for the microphone gives back only the camera it opened itself: on joining, the camera goes on a second later.
        if (!isWebcamOn && (opens || type === 'video')) void giveCameraBack();
    };

    const stopVideo = (): void => {
        // Unwinds whatever the processor owns beyond the track itself: the worker's
        // cloned track, or the shim's hidden <video>.
        if (videoProcessor) videoProcessor.close();
        videoProcessor = null;
        if (videoEncoder && videoEncoder.state !== 'closed') videoEncoder.close();
        videoEncoder = null;
    };

    // A disabled track still holds the camera, with its light on, so a camera that is off is given back.
    // Not where the browser would ask the user again the next time: there the track stays.
    const giveCameraBack = async (): Promise<void> => {
        const track = localStream?.getVideoTracks()[0];
        if (!track) return;
        try {
            if ((await navigator.permissions.query({ name: 'camera' })).state !== 'granted') return;
        } catch (err) {
            // Not every browser knows the name.
            return;
        }
        if (isWebcamOn || !localStream?.getVideoTracks().includes(track)) return;
        track.stop();
        localStream.removeTrack(track);
        stopVideo();
    };

    const stopMedia = (): void => {
        if (localStream) {
            localStream.getTracks().forEach(track => track.stop());
            localStream = null;
        }
        stopVideo();
        // The shim's AudioContext goes with its processor.
        if (audioProcessor) audioProcessor.close();
        audioProcessor = null;
        if (audioEncoder && audioEncoder.state !== 'closed') audioEncoder.close();
        audioEncoder = null;
        localAudioAnalyser = null;
        localSpeakingData = null;
        closeLocalAudioContext();
        mediaInitialized = false;
    };

    const restartMediaForDeviceChange = async (): Promise<void> => {
        if (!mediaInitialized) return;
        if (isInitializingMedia) {
            console.warn('[Media] device switch ignored: media initialization is already in progress.');
            return;
        }
        isInitializingMedia = true;
        try {
            await startMedia();
        } finally {
            isInitializingMedia = false;
        }
        if (!isWebcamOn) void giveCameraBack();
    };

    const composeCanvas = typeof OffscreenCanvas !== 'undefined'
        ? new OffscreenCanvas(WEBCAM_WIDTH, WEBCAM_HEIGHT)
        : Object.assign(document.createElement('canvas'), { width: WEBCAM_WIDTH, height: WEBCAM_HEIGHT });
    const composeCtx = composeCanvas.getContext('2d', { alpha: false, desynchronized: true });
    let composeFailed = false;

    const composeFrame = (frame: VideoFrame): VideoFrame => {
        if (!composeCtx) throw new Error('no 2D context');
        const dw = frame.displayWidth || frame.codedWidth;
        const dh = frame.displayHeight || frame.codedHeight;
        const turn = canDeriveOrientation() ? deriveRotation() : 0;
        const sideways = turn % 180 === 90;
        const uprightW = sideways ? dh : dw;
        const uprightH = sideways ? dw : dh;
        const scale = Math.min(WEBCAM_WIDTH / uprightW, WEBCAM_HEIGHT / uprightH);
        composeCtx.fillStyle = '#000';
        composeCtx.fillRect(0, 0, WEBCAM_WIDTH, WEBCAM_HEIGHT);
        composeCtx.save();
        composeCtx.translate(WEBCAM_WIDTH / 2, WEBCAM_HEIGHT / 2);
        if (turn) composeCtx.rotate((turn * Math.PI) / 180);
        composeCtx.drawImage(frame, (-dw * scale) / 2, (-dh * scale) / 2, dw * scale, dh * scale);
        composeCtx.restore();
        return new VideoFrame(composeCanvas, { timestamp: frame.timestamp });
    };

    const setupVideoEncoder = async (): Promise<void> => {
        // No VideoEncoder leaves the session audio-only; audio has a PCM floor.
        if (typeof VideoEncoder === 'undefined' || !localStream) return;
        const [videoTrack] = localStream.getVideoTracks();
        if (!videoTrack) return;

        const processor = await createTrackProcessor(videoTrack);
        // startMedia() may have been restarted while the processor was being set up.
        if (!localStream || localStream.getVideoTracks()[0] !== videoTrack) {
            processor.close();
            return;
        }
        videoProcessor = processor;
        const videoReader = processor.readable.getReader();

        let frameCounter = 0;

        const encoder = new VideoEncoder({
            output: (chunk, meta) => {
                if (!ws || ws.readyState !== WebSocket.OPEN || !localPublicIdBytes) return;

                if (meta && meta.decoderConfig && meta.decoderConfig.description) {
                    const description = meta.decoderConfig.description;
                    const message = new Uint8Array(8 + 1 + description.byteLength);
                    message.set(localPublicIdBytes, 0);
                    message[8] = MSG_TYPE.VIDEO_CONFIG;
                    message.set(ArrayBuffer.isView(description)
                        ? new Uint8Array(description.buffer, description.byteOffset, description.byteLength)
                        : new Uint8Array(description), 9);
                    ws.send(message.buffer);
                }

                if (chunk.byteLength === 0) return;

                const isKeyFrame = chunk.type === 'key';
                const chunkData = new Uint8Array(8 + chunk.byteLength + 2);
                chunkData.set(localPublicIdBytes, 0);
                chunkData[8] = MSG_TYPE.VIDEO_FRAME;
                chunkData[9] = isKeyFrame ? 0x01 : 0x00;
                chunk.copyTo(chunkData.subarray(10));
                ws.send(chunkData.buffer);
            },
            error: (e) => console.error('[Encoder] VideoEncoder error:', e),
        });
        videoEncoder = encoder;

        encoder.configure({
            codec: 'vp8',
            width: WEBCAM_WIDTH,
            height: WEBCAM_HEIGHT,
            bitrate: 1_000_000,
            framerate: 30,
            latencyMode: 'realtime',
        });

        const readFrame = (): void => {
            videoReader.read().then(({ done, value: frame }) => {
                if (done || !localStream) return;

                if (frame instanceof VideoFrame && encoder.state === 'configured' && isWebcamOn) {
                    const needsKeyFrame = (frameCounter % 120 === 0);
                    let upright = frame;
                    if (!composeFailed) {
                        try {
                            upright = composeFrame(frame);
                        } catch (e) {
                            composeFailed = true;
                            logMediaPath(`webcam compose: canvas path unavailable (${String(messageOf(e))}); encoding raw frames.`);
                        }
                    }
                    encoder.encode(upright, { keyFrame: needsKeyFrame });
                    if (upright !== frame) upright.close();
                    frameCounter++;
                }

                frame.close();
                readFrame();
            }).catch((e: unknown) => console.error("[Encoder] Video reader error", e));
        };
        readFrame();
    };

    // Encode in the socket worker, else on the page; a ScriptProcessorNode
    // sending raw PCM is the floor, taken only where WebCodecs audio is
    // missing altogether (older iOS Safari).
    const setupAudioEncoder = async (): Promise<void> => {
        const hasAudioCodec = (typeof AudioEncoder !== 'undefined' && typeof AudioData !== 'undefined');
        if (!localStream) return;

        if (!hasAudioCodec) {
            logMediaPath('audio capture: ScriptProcessorNode PCM (no WebCodecs audio).');
            const ctx = new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 16000 });
            const source = ctx.createMediaStreamSource(localStream);
            const processor = ctx.createScriptProcessor(1024, 1, 1);

            source.connect(processor);
            processor.connect(ctx.destination);

            processor.onaudioprocess = (e) => {
                if (!ws || ws.readyState !== WebSocket.OPEN || !isMicOn || !localPublicIdBytes) return;

                const inputData = e.inputBuffer.getChannelData(0);
                const pcm16 = new Int16Array(inputData.length);

                for (let i = 0; i < inputData.length; i++) {
                    const s = Math.max(-1, Math.min(1, inputData[i]));
                    pcm16[i] = s < 0 ? s * 0x8000 : s * 0x7FFF;
                }

                const chunkData = new Uint8Array(9 + pcm16.byteLength);
                chunkData.set(localPublicIdBytes, 0);
                chunkData[8] = MSG_TYPE.PCM_FRAME;
                chunkData.set(new Uint8Array(pcm16.buffer), 9);
                ws.send(chunkData.buffer);
            };

            audioEncoder = {
                state: 'configured',
                close: () => {
                    source.disconnect();
                    processor.disconnect();
                    void ctx.close();
                }
            };
        } else if (ws instanceof RoomSocket) {
            const socket = ws;
            const [audioTrack] = localStream.getAudioTracks();
            if (!audioTrack) return;
            socket.setMicActive(isMicOn);
            if (localPublicIdBytes) socket.setMicId(localPublicIdBytes);
            let wired = false;
            if (hasWindowTrackProcessor) {
                try {
                    const processor = new MediaStreamTrackProcessor({ track: audioTrack });
                    socket.connectMicStream(processor.readable);
                    logMediaPath('audio capture: MediaStreamTrackProcessor read in the socket worker.');
                    // The native readable ends with the track; the worker side is
                    // told to drop its encoder.
                    audioProcessor = { close: () => { try { socket.stopMic(); } catch (err) {} } };
                    wired = true;
                } catch (err) {
                    console.warn('[Media] mic stream transfer failed:', err);
                }
            }
            if (!wired) {
                const ctx = new (window.AudioContext || window.webkitAudioContext)();
                const workletURL = URL.createObjectURL(new Blob([SHIM_AUDIO_WORKLET_SRC], { type: 'application/javascript' }));
                try {
                    await ctx.audioWorklet.addModule(workletURL);
                } finally {
                    URL.revokeObjectURL(workletURL);
                }
                const source = ctx.createMediaStreamSource(new MediaStream([audioTrack]));
                const node = new AudioWorkletNode(ctx, 'mstp-shim');
                const line = new MessageChannel();
                node.port.postMessage({ port: line.port1 }, [line.port1]);
                socket.connectMicPort(line.port2, ctx.sampleRate);
                source.connect(node);
                logMediaPath('audio capture: worklet feeding the socket worker.');
                audioProcessor = { close: () => {
                    try { socket.stopMic(); } catch (err) {}
                    try { source.disconnect(); node.disconnect(); } catch (err) {}
                    if (ctx.state !== 'closed') ctx.close().catch(() => {});
                } };
            }
            audioEncoder = { state: 'configured', close: () => { try { socket.stopMic(); } catch (err) {} } };
        } else {
            const [audioTrack] = localStream.getAudioTracks();
            if (!audioTrack) return;

            const processor = await createTrackProcessor(audioTrack);
            // startMedia() may have been restarted while the processor was being set up.
            if (!localStream || localStream.getAudioTracks()[0] !== audioTrack) {
                processor.close();
                return;
            }
            audioProcessor = processor;
            const audioReader = processor.readable.getReader();

            const encoder = new AudioEncoder({
                output: (chunk) => {
                    if (ws && ws.readyState === WebSocket.OPEN && isMicOn && localPublicIdBytes) {
                        const chunkData = new Uint8Array(8 + chunk.byteLength + 2);
                        chunkData.set(localPublicIdBytes, 0);
                        chunkData[8] = MSG_TYPE.AUDIO_FRAME;
                        chunkData[9] = 0x00;
                        chunk.copyTo(chunkData.subarray(10));
                        ws.send(chunkData.buffer);
                    }
                },
                error: (e) => console.error('[Encoder] AudioEncoder error:', e),
            });
            audioEncoder = encoder;

            encoder.configure({
                codec: 'opus',
                sampleRate: 48000,
                numberOfChannels: 1,
                bitrate: 128000,
            });

            const readFrame = (): void => {
                audioReader.read().then(({ done, value: frame }) => {
                    if (done || !localStream) return;
                    if (frame instanceof AudioData && isMicOn && encoder.state === 'configured') {
                        encoder.encode(frame);
                    }
                    if (frame) frame.close();
                    readFrame();
                }).catch((e: unknown) => console.error("[Encoder] Audio reader error", e));
            };
            readFrame();
        }
    };

    const handleRemoteStream = (token: string, data: ArrayBuffer): void => {
        const stream = remoteStreams[token];
        if (!stream) return;

        const mediaType = new Uint8Array(data, 0, 1)[0];

        try {
            switch (mediaType) {
                case MSG_TYPE.VIDEO_CONFIG: {
                    const description = data.slice(1);
                    const config: VideoDecoderConfig = { codec: 'vp8', description: description };
                    if (stream.videoDecoder.state !== 'closed') {
                        stream.videoDecoder.configure(config);
                    }
                    break;
                }

                case MSG_TYPE.VIDEO_FRAME: {
                    if (stream.videoDecoder.state !== 'configured' || stream.videoMuted) return;

                    const frameType = new Uint8Array(data, 1, 1)[0];
                    const isKeyFrame = frameType === 0x01;

                    if (!stream.hasReceivedKeyFrame) {
                        if (isKeyFrame) {
                            stream.hasReceivedKeyFrame = true;
                        } else {
                            return;
                        }
                    }

                    const chunkData = data.slice(2);
                    const chunk = new EncodedVideoChunk({
                        type: isKeyFrame ? 'key' : 'delta',
                        timestamp: performance.now() * 1000,
                        data: chunkData,
                    });
                    stream.videoDecoder.decode(chunk);
                    break;
                }

                case MSG_TYPE.AUDIO_FRAME: {
                    if (!stream.audioDecoder || stream.audioDecoder.state !== 'configured' || stream.audioMuted) return;
                    const audioChunkData = data.slice(2);
                    const audioChunk = new EncodedAudioChunk({
                        type: 'key',
                        timestamp: performance.now() * 1000,
                        data: audioChunkData
                    });
                    stream.audioDecoder.decode(audioChunk);
                    break;
                }

                case MSG_TYPE.PCM_FRAME: {
                    if (stream.audioMuted || !stream.workletNode) return;

                    const rawBytes = data.slice(1);
                    const int16Data = new Int16Array(rawBytes);
                    const float32Data = new Float32Array(int16Data.length * 3);

                    for (let i = 0; i < int16Data.length; i++) {
                        const sample = int16Data[i] < 0 ? int16Data[i] / 0x8000 : int16Data[i] / 0x7FFF;
                        const idx = i * 3;
                        float32Data[idx] = sample;
                        float32Data[idx + 1] = sample;
                        float32Data[idx + 2] = sample;
                    }

                    stream.workletNode.port.postMessage(float32Data, [float32Data.buffer]);
                    break;
                }
            }
        } catch (e) {
            console.error(`[Decoder:${token}] Error handling remote stream data:`, e);
        }
    };

    // Decoded frames go to a track generator feeding a <video> element where the
    // browser has one, and to the tile's canvas otherwise. The canvas stays behind
    // the <video> as the fallback: it is what shows until the sink has actually
    // painted a frame, and what takes over again if the sink dies.
    const paintRemoteFrame = (stream: RemoteStream, frame: VideoFrame): void => {
        stream.ctx.drawImage(frame, 0, 0, stream.canvas.width, stream.canvas.height);
    };

    const revealRemoteSink = (stream: RemoteStream): void => {
        stream.sinkShown = true;
        stream.video.style.display = 'block';
        stream.video.play().catch(() => {});
        if (typeof stream.video.requestVideoFrameCallback === 'function') {
            // Hiding the canvas on the first write instead flashes black: the first
            // track frame can arrive well before the <video> starts rendering.
            const generation = ++stream.sinkGeneration;
            stream.video.requestVideoFrameCallback(() => {
                if (generation !== stream.sinkGeneration || !stream.sink) return;
                stream.sinkRevealed = true;
                stream.canvas.style.display = 'none';
            });
        } else {
            // Rendering can't be observed here; assume the frame was presented.
            stream.sinkRevealed = true;
            stream.canvas.style.display = 'none';
        }
    };

    const hideRemoteSink = (stream: RemoteStream): void => {
        stream.sinkShown = false;
        stream.sinkRevealed = false;
        stream.sinkGeneration++;
        stream.video.style.display = 'none';
        stream.canvas.style.display = 'block';
    };

    const detachRemoteSink = (stream: RemoteStream): void => {
        if (stream.sink) {
            stream.sink.close();
            stream.sink = null;
        }
        hideRemoteSink(stream);
        try { stream.video.srcObject = null; } catch (err) {}
    };

    const presentRemoteFrame = (stream: RemoteStream, frame: VideoFrame): void => {
        if (stream.sink) {
            if (stream.sink.alive) {
                if (!stream.sinkShown) revealRemoteSink(stream);
                if (!stream.sinkRevealed) paintRemoteFrame(stream, frame);
                if (stream.sink.write(frame)) return;
            }
            detachRemoteSink(stream);
        }
        paintRemoteFrame(stream, frame);
        frame.close();
    };

    const addRemoteStream = async (token: string, username: string, publicId: string | undefined): Promise<void> => {
        if (remoteStreams[token]) return;

        const container = document.createElement('div');
        container.className = 'video-container reorderable';
        container.id = `container-${token}`;
        container.dataset.userToken = token;

        const canvas = document.createElement('canvas');
        canvas.width = WEBCAM_WIDTH;
        canvas.height = WEBCAM_HEIGHT;
        const ctx = context2d(canvas, { desynchronized: true });
        ctx.fillStyle = '#222';
        ctx.fillRect(0, 0, WEBCAM_WIDTH, WEBCAM_HEIGHT);

        // Overlays the canvas, and is only shown once a track generator is feeding it.
        const video = document.createElement('video');
        video.className = 'remote-video';
        video.autoplay = true;
        video.muted = true;
        video.playsInline = true;
        video.disableRemotePlayback = true;
        video.style.display = 'none';

        let controls = '';
        if (COLLAB_DATA.userRole === 'controller' && !FIXED_RESOLUTION) {
            controls += `<button class="remote-control-btn resize-to-client" data-token="${token}" title="${t('tooltips.resizeClient')}"><i class="fas fa-desktop"></i></button>`;
        }
        if (COLLAB_DATA.userRole === 'controller' && RULES.microphones) {
            controls += `<button class="remote-control-btn designate-speaker" data-token="${token}" title="${t('tooltips.designateSpeaker')}"><i class="fas fa-star"></i></button>`;
        }
        if (RULES.microphones) {
            controls += `<button class="remote-control-btn mute-audio" data-token="${token}" title="${t('tooltips.toggleRemoteAudio')}"><i class="fas fa-microphone"></i></button>`;
        }
        if (RULES.webcams) {
            controls += `<button class="remote-control-btn mute-video" data-token="${token}" title="${t('tooltips.toggleRemoteVideo')}"><i class="fas fa-video"></i></button>`;
        }
        const overlay = document.createElement('div');
        overlay.className = 'video-overlay';
        overlay.innerHTML = `
            <span class="username">${escapeHTML(username)}</span>
            <div class="remote-controls">${controls}</div>
        `;
        // Stands in for the camera while it is off, so the participant stays in view.
        const avatar = document.createElement('div');
        avatar.className = 'tile-avatar';
        avatar.innerHTML = `<span>${escapeHTML(initialOf(username))}</span>`;
        container.classList.add('camera-off');

        container.appendChild(canvas);
        container.appendChild(video);
        container.appendChild(avatar);
        container.appendChild(overlay);
        videoGridContent.insertBefore(container, inviteTile);

        const videoDecoder = new VideoDecoder({
            output: (frame) => {
                if (remoteStreams[token] !== stream) {
                    frame.close();
                    return;
                }
                presentRemoteFrame(stream, frame);
            },
            error: (e) => console.error(`[Decoder:${token}] VideoDecoder error:`, e)
        });

        videoDecoder.configure({ codec: 'vp8' });

        const stream: RemoteStream = {
            username, container, canvas, ctx, video, publicId,
            videoMuted: false, audioMuted: false,
            hasReceivedKeyFrame: false,
            sink: null, sinkShown: false, sinkRevealed: false, sinkGeneration: 0,
            videoDecoder,
        };
        remoteStreams[token] = stream;

        let audioContext: AudioContext | undefined;
        let workletNode: AudioWorkletNode;
        let analyser: AnalyserNode;
        try {
            const context = new AudioContext({ sampleRate: 48000 });
            audioContext = context;
            if (context.state === 'suspended') context.resume().catch(() => {});

            const workletBlob = new Blob([audioWorkletCode], { type: 'application/javascript' });
            const workletURL = URL.createObjectURL(workletBlob);
            try {
                await context.audioWorklet.addModule(workletURL);
            } finally {
                URL.revokeObjectURL(workletURL);
            }
            workletNode = new AudioWorkletNode(context, 'audio-player-processor');

            analyser = context.createAnalyser();
            analyser.fftSize = 512;
            workletNode.connect(analyser);
            analyser.connect(context.destination);
        } catch (err) {
            console.error(`[Media] audio playback setup failed for ${token}:`, err);
            if (audioContext && audioContext.state !== 'closed') {
                audioContext.close().catch((e: unknown) => console.warn(`[Media] audio context close failed for ${token}:`, e));
            }
            if (remoteStreams[token] === stream) removeRemoteStream(token);
            return;
        }

        if (remoteStreams[token] !== stream) {
            workletNode.disconnect();
            if (audioContext.state !== 'closed') {
                audioContext.close().catch((e: unknown) => console.warn(`[Media] audio context close failed for ${token}:`, e));
            }
            return;
        }

        const audioDecoder = new AudioDecoder({
            output: (frame) => {
                const buffer = new Float32Array(frame.allocationSize({ planeIndex: 0, format: "f32" }) / 4);
                frame.copyTo(buffer, { planeIndex: 0, format: "f32" });
                workletNode.port.postMessage(buffer, [buffer.buffer]);
                frame.close();
            },
            error: (e) => console.error(`[Decoder:${token}] AudioDecoder error:`, e),
        });
        audioDecoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 });

        Object.assign(stream, { audioDecoder, audioContext, workletNode, analyser });

        // The socket worker decodes this speaker and feeds the worklet down its
        // own line; the in-page decoder above is the path for a page-owned socket.
        if (publicId && ws instanceof RoomSocket) {
            const line = new MessageChannel();
            workletNode.port.postMessage({ port: line.port1 }, [line.port1]);
            ws.connectAudio(publicId, line.port2);
        }

        // The handshake can involve a worker round-trip, so the canvas renders until
        // it lands -- and again from wherever the sink gives out.
        void createVideoSink(() => {
            if (remoteStreams[token] === stream) detachRemoteSink(stream);
        }).then((sink) => {
            if (!sink) return;
            // Removed, or the sink already gave out, while the handshake was in flight.
            if (remoteStreams[token] !== stream || !sink.alive) {
                sink.close();
                return;
            }
            try {
                video.srcObject = new MediaStream([sink.track]);
            } catch (err) {
                console.warn(`[Media] video sink attach failed for ${token}:`, err);
                sink.close();
                return;
            }
            stream.sink = sink;
        });
    };

    const removeRemoteStream = (token: string): void => {
        const stream = remoteStreams[token];
        if (stream && stream.publicId && ws instanceof RoomSocket) ws.closeAudio(stream.publicId);
        if (stream) {
            if (stream.sink) {
                stream.sink.close();
                stream.sink = null;
            }

            if (stream.videoDecoder && stream.videoDecoder.state !== 'closed') {
                stream.videoDecoder.close();
            }

            if (stream.audioDecoder && stream.audioDecoder.state !== 'closed') {
                stream.audioDecoder.close();
            }

            if (stream.audioContext) {
                if (stream.audioContext.state !== 'closed') {
                    void stream.audioContext.close();
                }
            }
            if (stream.workletNode) {
                stream.workletNode.disconnect();
            }

            if (stream.container) {
                stream.container.remove();
            }

            delete remoteStreams[token];
        }
    };

    const populateDeviceLists = async (): Promise<void> => {
        try {
            // Asked for the devices' names alone: left running, it would hold the camera and microphone on.
            const asked = await navigator.mediaDevices.getUserMedia({ audio: RULES.microphones, video: RULES.webcams });
            asked.getTracks().forEach(track => track.stop());
        } catch (err) {
            console.warn("Could not get media stream for device enumeration:", messageOf(err));
        }

        try {
            const devices = await navigator.mediaDevices.enumerateDevices();
            audioInputSelect.innerHTML = '';
            videoInputSelect.innerHTML = '';
            devices.forEach(device => {
                if(device.deviceId === 'default' || device.deviceId === '' || device.kind === 'audiooutput') return;
                const option = document.createElement('option');
                option.value = device.deviceId;
                option.textContent = device.label || t('devices.unlabeledDevice', { kind: device.kind, number: (device.kind === 'audioinput' ? audioInputSelect.length : videoInputSelect.length) + 1 });
                if (device.kind === 'audioinput') {
                    audioInputSelect.appendChild(option);
                } else if (device.kind === 'videoinput') {
                    videoInputSelect.appendChild(option);
                }
            });

            if (preferredMicId && audioInputSelect.querySelector(`option[value="${preferredMicId}"]`)) {
                audioInputSelect.value = preferredMicId;
            }
            if (preferredCamId && videoInputSelect.querySelector(`option[value="${preferredCamId}"]`)) {
                videoInputSelect.value = preferredCamId;
            }

        } catch (err) {
            console.error("Could not enumerate devices:", err);
        }
    };

    const updateSpeakingIndicators = (): void => {
        if (sessionEnded) {
            animationFrameId = null;
            return;
        }
        const speakingThreshold = 5;
        let isAnyoneSpeaking = false;

        if (localAudioAnalyser && isMicOn) {
            if (!localSpeakingData || localSpeakingData.length !== localAudioAnalyser.frequencyBinCount) {
                localSpeakingData = new Uint8Array(localAudioAnalyser.frequencyBinCount);
            }
            const dataArray = localSpeakingData;
            localAudioAnalyser.getByteFrequencyData(dataArray);
            const avg = dataArray.reduce((a, b) => a + b, 0) / dataArray.length;
            localContainer.classList.toggle('speaking', avg > speakingThreshold);
            if (avg > speakingThreshold) isAnyoneSpeaking = true;
        } else {
            localContainer.classList.remove('speaking');
        }

        Object.values(remoteStreams).forEach(stream => {
            if (stream.analyser && !stream.audioMuted && stream.container) {
                if (!stream.speakingData || stream.speakingData.length !== stream.analyser.frequencyBinCount) {
                    stream.speakingData = new Uint8Array(stream.analyser.frequencyBinCount);
                }
                const dataArray = stream.speakingData;
                stream.analyser.getByteFrequencyData(dataArray);
                const avg = dataArray.reduce((a, b) => a + b, 0) / dataArray.length;
                stream.container.classList.toggle('speaking', avg > speakingThreshold);
                if (avg > speakingThreshold) isAnyoneSpeaking = true;
            } else if (stream.container) {
                stream.container.classList.remove('speaking');
            }
        });

        if (videoToggleHandle) {
            videoToggleHandle.classList.toggle('speaking-glow', isAnyoneSpeaking);
        }

        animationFrameId = requestAnimationFrame(updateSpeakingIndicators);
    };

    const toggleVideoGrid = (): void => {
        isVideoGridVisible = !isVideoGridVisible;

        if (isVideoGridVisible) {
            videoGrid.classList.remove('hidden');
        } else {
            videoGrid.classList.add('hidden');
        }
    };

    const updateGestureOverlay = (): void => {
        const gestureOverlay = document.getElementById('gesture-overlay');
        if (!gestureOverlay) return;

        if (COLLAB_DATA.userRole === 'controller') {
            gestureOverlay.classList.add('hidden');
            return;
        }

        const self = currentUserState.find(u => u.token === COLLAB_DATA.userToken);
        const hasInput = self && (self.slot || self.has_mk);

        if (hasInput) {
            gestureOverlay.classList.add('hidden');
        } else {
            gestureOverlay.classList.remove('hidden');
        }
    };

    const initGestures = (): void => {
        let vbTouchStartX = 0;
        let vbTouchStartY = 0;

        videoStrip.addEventListener('touchstart', (e) => {
            vbTouchStartX = e.changedTouches[0].screenX;
            vbTouchStartY = e.changedTouches[0].screenY;
        }, { passive: true });

        videoStrip.addEventListener('touchend', (e) => {
            const vbTouchEndX = e.changedTouches[0].screenX;
            const vbTouchEndY = e.changedTouches[0].screenY;

            const deltaY = vbTouchEndY - vbTouchStartY;
            const deltaX = Math.abs(vbTouchEndX - vbTouchStartX);

            if (deltaY > 50 && deltaX < 50) {
                if (isVideoGridVisible) toggleVideoGrid();
            }
        }, { passive: true });

        const gestureOverlay = document.getElementById('gesture-overlay');
        if (gestureOverlay) {
            let lastTapTime = 0;
            gestureOverlay.addEventListener('touchstart', (e) => {
                const currentTime = new Date().getTime();
                const tapLength = currentTime - lastTapTime;
                if (tapLength < 300 && tapLength > 0) {
                    e.preventDefault();
                    toggleVideoGrid();
                }
                lastTapTime = currentTime;
            });
        }
    };

    const adoptSocketWorker = async (): Promise<void> => {
        if (!ws) return;
        if (ws instanceof RoomSocket) {
            for (const stream of Object.values(remoteStreams)) {
                if (!stream.publicId || !stream.workletNode) continue;
                const line = new MessageChannel();
                stream.workletNode.port.postMessage({ port: line.port1 }, [line.port1]);
                ws.connectAudio(stream.publicId, line.port2);
                ws.setAudioActive(stream.publicId, !stream.audioMuted);
            }
        }
        if (!mediaInitialized) return;
        if (audioProcessor) {
            try { audioProcessor.close(); } catch (err) { console.warn('[Media] mic teardown failed:', err); }
            audioProcessor = null;
        }
        if (audioEncoder && audioEncoder.state !== 'closed') {
            try { audioEncoder.close(); } catch (err) { console.warn('[Media] mic encoder teardown failed:', err); }
        }
        audioEncoder = null;
        await setupAudioEncoder();
    };

    const connectWebSocket = (): void => {
        const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        const url = `${proto}//${window.location.host}/ws/room/${COLLAB_DATA.sessionId}?token=${encodeURIComponent(COLLAB_DATA.userToken)}`;
        // No worker to be had (a policy forbidding blob workers, say -- reported
        // as a throw or as the worker dying unspoken, depending on the engine).
        // The socket then runs here and audio takes the in-page decode path.
        const usePageSocket = (): void => {
            console.warn('[WS] socket worker unavailable, reading on the page.');
            const socket = new WebSocket(url);
            ws = socket;
            socket.binaryType = 'arraybuffer';
            attachSocketHandlers(socket);
        };
        try {
            const socket = new RoomSocket(url);
            ws = socket;
            socket.onworkerdead = usePageSocket;
            attachSocketHandlers(socket);
        } catch (err) {
            console.warn('[WS] socket worker could not start:', err);
            usePageSocket();
        }
        function attachSocketHandlers(socket: RoomSocket | WebSocket): void {

            socket.onopen = () => {
                console.log('[WS] Collaboration WebSocket connected.');
                reconnectAttempts = 0;
                void adoptSocketWorker();
                // To the room this is a new connection, with camera and microphone off until it is told.
                if (isMicOn) sendControlMessage('audio_state', true);
                if (isWebcamOn) sendControlMessage('video_state', true);
                if (COLLAB_DATA.userRole === 'controller') {
                    ws?.send(JSON.stringify({ action: 'get_apps' }));
                    ws?.send(JSON.stringify({ action: 'request_resolutions' }));
                }
                const iframe = findById('session-frame', 'iframe');
                if (iframe) {
                    const res = frameResolution(iframe);
                    ws?.send(JSON.stringify({ action: 'client_resolution', ...res }));
                    if (COLLAB_DATA.userRole === 'controller') {
                        clientResolutions[COLLAB_DATA.userToken] = res;
                    }
                }
            };

            const dispatchSocketMessage = (event: { data: unknown }): void => {
                if (event.data instanceof ArrayBuffer) {
                    const publicId = new TextDecoder().decode(event.data.slice(0, 8));
                    const token = publicIdToTokenMap[publicId];
                    if (!token) return;
                    const payload = event.data.slice(8);
                    handleRemoteStream(token, payload);
                    return;
                }

                let parsed: unknown;
                try {
                    parsed = JSON.parse(String(event.data));
                } catch (err) {
                    console.error('[WS] dropping an unparseable frame:', err);
                    return;
                }
                if (!isRecord(parsed)) {
                    console.warn('[WS] dropping a frame that is not a JSON object.');
                    return;
                }
                const data = parsed;
                switch (data.type) {
                    case 'session_ended':
                        handleControllerDisconnect();
                        break;
                    case 'room_full':
                        $('disconnection-title').textContent = t('roomFull.title');
                        $('disconnection-text').textContent = t('roomFull.message');
                        break;
                    case 'request_resolutions': {
                        const reqIframe = findById('session-frame', 'iframe');
                        if (reqIframe && ws && ws.readyState === WebSocket.OPEN) {
                            ws.send(JSON.stringify({ action: 'client_resolution', ...frameResolution(reqIframe) }));
                        }
                        break;
                    }
                    case 'resolution_update':
                        clientResolutions[String(data.token)] = { width: data.width, height: data.height, scale: data.scale };
                        if (COLLAB_DATA.userRole === 'controller' && !isResolutionLocked && currentMkOwner === data.token) {
                            applyAutoResolution();
                        }
                        break;
                    case 'state_update': {
                        if (!Array.isArray(data.viewers)) {
                            console.warn('[WS] dropping a state_update with no viewers list.');
                            break;
                        }
                        const hasJoined = sessionStorage.getItem('collab_hasJoined_' + COLLAB_DATA.sessionId);
                        if (COLLAB_DATA.userRole === 'viewer' && !hasJoined) {
                            return;
                        }
                        const viewers = recordsOf(data.viewers).map(viewerOf);
                        currentUserState = viewers;
                        const controllerUser = viewers.find(u => u.permission === 'controller');
                        const waitingOverlay = document.getElementById('waiting-overlay');
                        const iframe = findById('session-frame', 'iframe');
                        if (controllerUser && controllerUser.online) {
                            if (iframe && iframe.getAttribute('src') === 'about:blank' && iframe.dataset.src) {
                                iframe.src = iframe.dataset.src;
                            }
                            if (waitingOverlay && COLLAB_DATA.userRole === 'viewer') {
                                waitingOverlay.classList.add('hidden');
                            }
                        } else {
                            if (waitingOverlay && COLLAB_DATA.userRole === 'viewer') {
                                waitingOverlay.classList.remove('hidden');
                            }
                        }

                        currentDesignatedSpeaker = stringOr(data.designated_speaker) ?? null;

                        const self = viewers.find(u => u.token === COLLAB_DATA.userToken);
                        // The name as the server took it: one somebody else has gets a number.
                        if (self && COLLAB_DATA.userRole === 'viewer' && self.username !== username) {
                            username = self.username;
                            query(localContainer, '.username').textContent = username;
                        }
                        if (self && self.publicId && self.publicId !== localPublicId) {
                            localPublicId = self.publicId;
                            localPublicIdBytes = textEncoder.encode(localPublicId);
                            if (ws instanceof RoomSocket) ws.setMicId(localPublicIdBytes);
                        }

                        publicIdToTokenMap = {};
                        viewers.forEach(user => {
                            if (user.publicId) publicIdToTokenMap[user.publicId] = user.token;
                        });

                        document.querySelectorAll('.video-container').forEach(el => el.classList.remove('designated-speaker'));
                        document.querySelectorAll('.designate-speaker').forEach(el => el.classList.remove('active'));
                        if (currentDesignatedSpeaker) {
                            const speakerContainer = document.querySelector(`[data-user-token="${currentDesignatedSpeaker}"]`);
                            if (speakerContainer) {
                                speakerContainer.classList.add('designated-speaker');
                                const speakerButton = speakerContainer.querySelector('.designate-speaker');
                                if (speakerButton) speakerButton.classList.add('active');
                            }
                        }

                        updateGestureOverlay();

                        const mkOwnerUser = viewers.find(u => u.has_mk);
                        const newMkOwner = mkOwnerUser ? mkOwnerUser.token : COLLAB_DATA.userToken;

                        const iHaveMk = (mkOwnerUser && mkOwnerUser.token === COLLAB_DATA.userToken)
                            || (!mkOwnerUser && COLLAB_DATA.userRole === 'controller');
                        gamingModeBtn.classList.toggle('hidden', !RULES.gamepads || (COLLAB_DATA.userRole === 'controller' && !iHaveMk));

                        if (COLLAB_DATA.userRole === 'controller' && currentMkOwner !== newMkOwner) {
                            currentMkOwner = newMkOwner;
                            if (!isResolutionLocked) {
                                applyAutoResolution();
                            }
                        }

                        const participantsToShow = viewers.filter(u =>
                            u.permission !== 'readonly' &&
                            u.online &&
                            u.token !== COLLAB_DATA.userToken
                        );
                        const serverTokens = new Set(participantsToShow.map(u => u.token));
                        const clientTokens = new Set(Object.keys(remoteStreams));

                        for (const token of clientTokens) {
                            if (!serverTokens.has(token)) {
                                removeRemoteStream(token);
                            }
                        }

                        for (const user of participantsToShow) {
                            const stream = remoteStreams[user.token];
                            if (!stream) {
                                void addRemoteStream(user.token, user.username, user.publicId);
                            } else if (stream.username !== user.username) {
                                stream.username = user.username;
                                const usernameEl = stream.container.querySelector('.username');
                                if (usernameEl) {
                                    usernameEl.textContent = user.username;
                                }
                                query(stream.container, '.tile-avatar span').textContent = initialOf(user.username);
                            }
                            remoteStreams[user.token]?.container.classList.toggle('camera-off', !(RULES.webcams && user.camera));
                        }

                        renderPeople();

                        updateGamepadIcons(viewers);
                        break;
                    }
                    case 'chat_message': {
                        const message = chatMessageOf(data);
                        messageStore[message.messageId] = message;
                        while (Object.keys(messageStore).length > MAX_STORED_MESSAGES) {
                            delete messageStore[Object.keys(messageStore)[0]];
                        }
                        appendChatMessage({ type: 'chat', data: message });
                        break;
                    }
                    case 'user_joined':
                    case 'user_left':
                    case 'username_changed':
                    case 'gamepad_change':
                    case 'mk_change':
                        appendChatMessage({ type: 'system', data });
                        break;
                    case 'control':
                        handleControlMessage(fields(data.payload));
                        break;
                    case 'app_list': {
                        availableAppsList = recordsOf(data.apps).map(appOf);
                        const startMenu = document.getElementById('start-menu-modal');
                        if (startMenu && !startMenu.classList.contains('hidden')) {
                            renderStartMenu();
                        }
                        const activeApp = availableAppsList.find(app => app.active);
                        if (activeApp) {
                            document.title = activeApp.name;
                        }
                        break;
                    }
                    case 'app_swapped': {
                        pendingActions.clear();
                        const swapIframe = findById('session-frame', 'iframe');
                        if (!swapIframe) break;
                        let urlStr = swapIframe.src;
                        const isBlank = swapIframe.getAttribute('src') === 'about:blank';

                        if (isBlank && swapIframe.dataset.src) {
                            urlStr = swapIframe.dataset.src;
                        }
                        if (urlStr && urlStr !== 'about:blank') {
                            try {
                                const currentSrc = new URL(urlStr, window.location.href);
                                currentSrc.searchParams.set('t', String(Date.now()));

                                if (isBlank) {
                                    swapIframe.dataset.src = currentSrc.toString();
                                } else {
                                    swapIframe.src = currentSrc.toString();
                                }
                            } catch (e) {
                                console.warn("Could not reload iframe on swap:", e);
                            }
                        }
                        document.title = String(data.app_name);
                        ws?.send(JSON.stringify({ action: 'get_apps' }));
                        showChatPeek({ sender: t('systemMessages.systemSender'), message: t('systemMessages.swappedApp', { app_name: data.app_name }) });
                        break;
                    }
                    case 'error':
                        pendingActions.clear();
                        if (document.getElementById('start-menu-modal')) renderStartMenu();
                        showNotice(String(data.message));
                        break;
                }
            };

            socket.onmessage = (event: { data: unknown }) => {
                try {
                    dispatchSocketMessage(event);
                } catch (err) {
                    console.error('[WS] dropping a frame the handler could not process:', err);
                }
            };

            socket.onclose = (event: { code?: unknown }) => {
                console.log('[WS] WebSocket closed.', event ? event.code : undefined);
                if (sessionEnded || (event && event.code === 1008) || reconnectAttempts >= MAX_RECONNECT_ATTEMPTS) {
                    handleControllerDisconnect();
                    return;
                }
                // Without a network there is no telling whether the session is over: the attempts start with its return.
                if (!navigator.onLine) {
                    window.addEventListener('online', connectWebSocket, { once: true });
                    return;
                }
                reconnectAttempts += 1;
                const delay = Math.min(1000 * 2 ** (reconnectAttempts - 1), 10000);
                reconnectTimer = setTimeout(connectWebSocket, delay);
            };
            socket.onerror = (err: unknown) => console.error('[WS] WebSocket error:', err);
        }
    };

    const handleControllerDisconnect = (): void => {
        sessionEnded = true;
        if (reconnectTimer) {
            clearTimeout(reconnectTimer);
            reconnectTimer = null;
        }
        if (animationFrameId !== null) {
            cancelAnimationFrame(animationFrameId);
            animationFrameId = null;
        }
        $('disconnection-overlay').classList.remove('hidden');
        const iframe = document.getElementById('session-frame');
        if (iframe) iframe.remove();
        if (ws && ws.readyState !== WebSocket.CLOSED) ws.close();
        stopMedia();
    };

    const handleControlMessage = (payload: Fields): void => {
        const { action, sender_token, state } = payload;

        if (action === 'force_cursor_render') {
            if (COLLAB_DATA.userRole === 'controller') {
                const iframe = findById('session-frame', 'iframe');
                if (iframe && iframe.contentWindow && iframe.contentWindow.webrtcInput) {
                    iframe.contentWindow.webrtcInput.send(`SET_NATIVE_CURSOR_RENDERING,${String(state)}`);
                }
            }
            return;
        }

        const stream = remoteStreams[String(sender_token)];
        if (!stream) return;

        if (action === 'video_state') {
            stream.container.classList.toggle('camera-off', !(RULES.webcams && state));
        }
    };

    const sendControlMessage = (action: string, state: boolean): void => {
        if (ws && ws.readyState === WebSocket.OPEN) {
            ws.send(JSON.stringify({ action, state }));
        }
    };

    const renderRoom = (): void => {
        const hasJoined = sessionStorage.getItem('collab_hasJoined_' + COLLAB_DATA.sessionId);
        if (COLLAB_DATA.userRole === 'viewer' && !hasJoined) {
            showUsernamePrompt();
        } else {
            renderMainRoom();
        }
    };

    const showUsernamePrompt = (): void => {
        const usernameInput = $('username-input', 'input');
        if (username) {
            usernameInput.value = username;
        }
        openWindow(usernameModalOverlay, undefined, usernameInput);
    };

    const renderMainRoom = (): void => {
        closeWindow(usernameModalOverlay);
        const isController = COLLAB_DATA.userRole === 'controller';
        const isParticipant = COLLAB_DATA.userRole === 'viewer' && COLLAB_DATA.userPermission === 'participant';

        let localControls = '';
        if (isController) {
            if (!FIXED_RESOLUTION) {
                localControls += `
                <button class="remote-control-btn toggle-resolution-lock" title="${t('tooltips.lockResolution')}"><i class="fas fa-lock-open"></i></button>
                <button class="remote-control-btn resize-to-client" data-token="${COLLAB_DATA.userToken}" title="${t('tooltips.resizeClient')}"><i class="fas fa-desktop"></i></button>`;
            }
            if (RULES.microphones) {
                localControls += `
                <button class="remote-control-btn designate-speaker" data-token="${COLLAB_DATA.userToken}" title="${t('tooltips.designateSpeaker')}"><i class="fas fa-star"></i></button>`;
            }
        }
        const localName = isController ? t('people.controller') : (username || t('localUsername'));
        query(localContainer, '.video-overlay').innerHTML = `
            <span class="username">${escapeHTML(localName)}</span>
            <div class="remote-controls">${localControls}</div>`;
        query(localContainer, '.tile-avatar span').textContent = initialOf(localName);

        if (isController || isParticipant) {
            initGamepadControls();
        }
        const canInviteParticipant = isController && Boolean(COLLAB_DATA.participantJoinUrl);
        const canInviteReadonly = (isController || isParticipant) && Boolean(COLLAB_DATA.readonlyJoinUrl);
        query(inviteTile, '[data-permission="participant"]').classList.toggle('hidden', !canInviteParticipant);
        query(inviteTile, '[data-permission="readonly"]').classList.toggle('hidden', !canInviteReadonly);
        inviteTile.classList.toggle('hidden', !canInviteParticipant && !canInviteReadonly);
        updateMediaButtonUI();
    };

    const scrollChatToBottom = (): void => {
        chatScroll.scrollTop = chatScroll.scrollHeight;
    };

    const openChat = (): void => {
        if (isChatOpen) return;
        isChatOpen = true;
        chatTab.classList.remove('unread');
        chatDock.classList.add('open');
        chatDock.addEventListener('transitionend', scrollChatToBottom, { once: true });
        scrollChatToBottom();
    };

    const closeChat = (): void => {
        if (!isChatOpen) return;
        isChatOpen = false;
        chatDock.classList.remove('open');
        chatDock.addEventListener('transitionend', scrollChatToBottom, { once: true });
        if (document.activeElement === chatInput) chatInput.blur();
    };

    const isInviteOpen = (): boolean => inviteTile.classList.contains('open');
    const openInvite = (): void => inviteTile.classList.add('open');
    const closeInvite = (): void => inviteTile.classList.remove('open');

    const initInviteControls = (): void => {
        inviteBtn.addEventListener('click', openInvite);
        const absolute = (url: string | undefined): string | undefined => (url ? new URL(url, window.location.href).href : url);
        const inviteUrls: Record<string, string | undefined> = {
            participant: absolute(COLLAB_DATA.participantJoinUrl),
            readonly: absolute(COLLAB_DATA.readonlyJoinUrl),
        };
        inviteTile.querySelectorAll<HTMLElement>('.invite-copy').forEach((button) => {
            let resetTimer: ReturnType<typeof setTimeout> | undefined;
            const label = button.textContent;
            const flash = (text: string): void => {
                button.textContent = text;
                clearTimeout(resetTimer);
                resetTimer = setTimeout(() => {
                    button.textContent = label;
                }, INVITE_FLASH_MS);
            };
            button.addEventListener('click', async () => {
                const url = inviteUrls[button.dataset.permission ?? ''];
                if (!url) return;
                try {
                    await navigator.clipboard.writeText(url);
                    flash(t('inviteLinks.copied'));
                    setTimeout(closeInvite, INVITE_FLASH_MS);
                } catch (err) {
                    console.error('[Invite] copy failed:', err);
                    flash(t('inviteLinks.failed'));
                }
            });
        });
    };

    const initDock = (): void => {
        toggleMicBtn.addEventListener('click', () => { void handleMediaToggle('mic'); });
        toggleVideoBtn.addEventListener('click', () => { void handleMediaToggle('video'); });
        settingsBtn.addEventListener('click', () => {
            unlockAllAudio();
            void populateDeviceLists();
            openWindow(settingsModalOverlay, closeModal);
        });
        localContainer.addEventListener('click', (e) => {
            if (closestTo(e, 'button, .gamepad-icon')) return;
            localContainer.classList.toggle('controls-shown');
        });

        chatForm.addEventListener('submit', handleChatSubmit);
        chatInput.addEventListener('focus', openChat);
        chatInput.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') closeChat();
        });
        chatScroll.addEventListener('click', handleChatAreaClick);
        $('username-form').addEventListener('submit', (e) => { void handleUsernameSubmit(e); });

        initInviteControls();
        if (COLLAB_DATA.userRole === 'controller' && RULES.app_switcher) initStartMenu();

        reloadStreamBtn.addEventListener('click', () => {
            const iframe = findById('session-frame', 'iframe');
            if (iframe) {
                if (iframe.getAttribute('src') === 'about:blank' && iframe.dataset.src) {
                    iframe.src = iframe.dataset.src;
                } else {
                    const currentSrc = new URL(iframe.src);
                    currentSrc.searchParams.set('t', String(Date.now()));
                    iframe.src = currentSrc.toString();
                }
            }
        });

        gamingModeBtn.addEventListener('click', () => gamingMode.toggle());

        document.addEventListener('pointerdown', (e) => {
            if (isChatOpen && !closestTo(e, '#chat-dock')) closeChat();
            if (isInviteOpen() && !closestTo(e, '#invite-tile')) closeInvite();
            if (!closestTo(e, '#local-user-container')) localContainer.classList.remove('controls-shown');
        }, true);
        const updateBarLayout = (): void => {
            document.documentElement.style.setProperty('--bar-height', `${videoGrid.offsetHeight}px`);
            const styles = getComputedStyle(videoGrid);
            const gap = Number.parseFloat(styles.columnGap) || 0;
            const padding = (Number.parseFloat(styles.paddingLeft) || 0) + (Number.parseFloat(styles.paddingRight) || 0);
            const fullDock = Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--chat-dock-width')) || 0;
            const needed = videoGridContent.scrollWidth + gap + fullDock + padding;
            document.body.classList.toggle('chat-crowded', needed > videoGrid.clientWidth);
        };
        const barObserver = new ResizeObserver(updateBarLayout);
        barObserver.observe(videoGrid);
        barObserver.observe(videoGridContent);
        chatTab.addEventListener('click', () => {
            openChat();
            chatInput.focus();
        });
        window.addEventListener('blur', () => {
            closeChat();
            closeInvite();
        });
    };

    const escapeHTML = (str: string): string => str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#039;');
    const initialOf = (name: string | null): string => (String(name || '').trim()[0] || '?').toUpperCase();

    // Everyone in the room, read-only viewers and those with their camera off included.
    const peopleBtn = $('people-btn');
    const peoplePanel = $('people-panel');
    const peopleList = $('people-list');
    const ROLE_ORDER = { controller: 0, participant: 1, readonly: 2 };
    const roleOf = (user: Viewer): keyof typeof ROLE_ORDER => (user.permission === 'controller' || user.permission === 'readonly' ? user.permission : 'participant');

    const personHTML = (user: Viewer): string => {
        const role = roleOf(user);
        const isSelf = user.token === COLLAB_DATA.userToken;
        const name = role === 'controller' ? t('people.controller') : user.username;
        const status = [];
        if (role !== 'readonly' && RULES.microphones) {
            status.push(`<i class="fas fa-microphone${user.mic ? '' : '-slash off'}" title="${t(user.mic ? 'people.micOn' : 'people.micOff')}"></i>`);
        }
        if (role !== 'readonly' && RULES.webcams) {
            status.push(`<i class="fas fa-video${user.camera ? '' : '-slash off'}" title="${t(user.camera ? 'people.cameraOn' : 'people.cameraOff')}"></i>`);
        }
        if (RULES.input_handoff && user.has_mk) {
            status.push(`<i class="fas fa-keyboard held" title="${t('people.hasInput')}"></i>`);
        }
        if (RULES.gamepads) {
            slotsOf(user.slot).forEach(slot => status.push(`<span class="people-slot" title="${t('people.gamepad', { number: slot })}"><i class="fas fa-gamepad"></i>${String(slot)}</span>`));
        }
        let action = '';
        if (COLLAB_DATA.userRole === 'controller' && RULES.input_handoff && role === 'participant' && user.online) {
            const target = user.has_mk ? COLLAB_DATA.userToken : user.token;
            action = `<button type="button" class="people-action${user.has_mk ? ' active' : ''}" data-token="${escapeHTML(target)}" title="${t(user.has_mk ? 'people.takeInput' : 'people.giveInput')}"><i class="fas fa-keyboard"></i></button>`;
        }
        const roleText = role === 'controller' && !user.online ? t('people.away') : t(`people.roles.${role}`);
        return `
            <div class="people-row${user.online ? '' : ' offline'}">
                <span class="people-avatar">${escapeHTML(initialOf(name))}</span>
                <div class="people-info">
                    <span class="people-name">${escapeHTML(name)}${isSelf ? ` <em>${t('people.you')}</em>` : ''}</span>
                    <span class="people-role">${escapeHTML(roleText)}</span>
                </div>
                <div class="people-status">${status.join('')}</div>
                ${action}
            </div>`;
    };

    const renderPeople = (): void => {
        const present = currentUserState
            .filter(u => u.online || u.permission === 'controller')
            .sort((a, b) => ROLE_ORDER[roleOf(a)] - ROLE_ORDER[roleOf(b)]);
        const online = String(present.filter(u => u.online).length);
        $('people-count').textContent = online;
        $('people-panel-count').textContent = online;
        peopleList.innerHTML = present.map(personHTML).join('');
    };

    const togglePeople = (open = peoplePanel.classList.contains('hidden')): void => {
        peoplePanel.classList.toggle('hidden', !open);
        peopleBtn.classList.toggle('open', open);
    };
    peopleBtn.addEventListener('click', (e) => {
        e.stopPropagation();
        togglePeople();
    });
    document.addEventListener('click', (e) => {
        const target = e.target instanceof Node ? e.target : null;
        if (!peoplePanel.contains(target) && !peopleBtn.contains(target)) togglePeople(false);
    });
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') togglePeople(false);
    });
    peopleList.addEventListener('click', (e) => {
        const button = closestTo(e, '.people-action');
        if (button && ws && ws.readyState === WebSocket.OPEN) {
            ws.send(JSON.stringify({ action: 'assign_mk', token: button.dataset.token }));
        }
    });

    const linkify = (text: string): string => {
        const urlRegex = /(\b(https?|ftp|file):\/\/[-A-Z0-9+&@#/%?=~_|!:,.;]*[-A-Z0-9+&@#/%=~_|])/ig;
        return text.replace(urlRegex, (url) => `<a href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
    };

    const isOwnChatMessage = (data: ChatMessage): boolean =>
        data.sender === username || (COLLAB_DATA.userRole === 'controller' && data.sender === 'Controller');

    const createMessageHTML = (data: ChatMessage): string => {
        const isSelf = isOwnChatMessage(data);
        const senderName = isSelf ? t('chat.selfUsername') : escapeHTML(data.sender);

        let replyHTML = '';
        if (data.replyTo && messageStore[data.replyTo]) {
            const originalMessage = messageStore[data.replyTo];
            const originalSender = escapeHTML(originalMessage.sender);
            const originalMessageSnippet = escapeHTML(originalMessage.message.substring(0, 70)) + (originalMessage.message.length > 70 ? '...' : '');
            replyHTML = `
                <div class="reply-quote">
                    <span class="reply-sender">${originalSender}</span>
                    <span class="reply-content">${originalMessageSnippet}</span>
                </div>
            `;
        }

        const sanitizedMessage = escapeHTML(data.message);
        const linkedMessage = linkify(sanitizedMessage);
        const timestamp = new Date(typeof data.timestamp === 'number' || typeof data.timestamp === 'string' ? data.timestamp : Number.NaN).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

        return `
            <div class="chat-message" data-message-id="${data.messageId}">
                <div class="message-content">
                    ${replyHTML}
                    <div class="sender-info">
                        <span class="sender">${senderName}</span>
                        <span class="timestamp">${timestamp}</span>
                    </div>
                    <div class="bubble">${linkedMessage}</div>
                    <div class="message-actions">
                        <button class="reply-btn" title="${t('tooltips.reply')}"><i class="fas fa-reply"></i></button>
                    </div>
                </div>
            </div>
        `;
    };

    const appendChatMessage = (posted: { type: 'chat'; data: ChatMessage } | { type: 'system'; data: Fields }): void => {
        const messagesContainer = document.getElementById('chat-messages');
        if (!messagesContainer || !RULES.chat) return;

        const isScrolledToBottom = chatScroll.scrollHeight - chatScroll.clientHeight <= chatScroll.scrollTop + 50;

        const msgEl = document.createElement('div');
        let isOwnMessage = false;

        if (posted.type === 'chat') {
            isOwnMessage = isOwnChatMessage(posted.data);
            msgEl.innerHTML = createMessageHTML(posted.data);
        } else {
            const data = posted.data;
            let content = '';
            switch (data.type) {
                case 'user_joined': content = t('systemMessages.userJoined', { username: escapeHTML(String(data.username)) }); break;
                case 'user_left': content = t('systemMessages.userLeft', { username: escapeHTML(String(data.username)) }); break;
                case 'username_changed': content = t('systemMessages.usernameChanged', { old_username: escapeHTML(String(data.old_username)), new_username: escapeHTML(String(data.new_username)) }); break;
                case 'gamepad_change': content = escapeHTML(String(data.message)); break;
                case 'mk_change': content = escapeHTML(String(data.message)); break;
            }
            msgEl.className = 'system-message';
            msgEl.innerHTML = `<span>${content}</span>`;
        }

        messagesContainer.appendChild(msgEl);
        while (messagesContainer.firstChild && messagesContainer.children.length > MAX_STORED_MESSAGES) {
            messagesContainer.removeChild(messagesContainer.firstChild);
        }

        if (isScrolledToBottom) {
            scrollChatToBottom();
        }

        if (posted.type === 'chat' && !isOwnMessage) {
            playNotificationSound();
            if (!isChatOpen) {
                showChatPeek(posted.data);
            }
        }
    };

    const handleUsernameSubmit = async (e: Event): Promise<void> => {
        e.preventDefault();
        const input = $('username-input', 'input');
        const newUsername = input.value.trim();
        if (newUsername) {
            unlockAllAudio();
            username = newUsername;
            localStorage.setItem('collab_username', username);
            sessionStorage.setItem('collab_hasJoined_' + COLLAB_DATA.sessionId, 'true');
            ws?.send(JSON.stringify({ action: 'set_username', username: username }));
            renderRoom();

            if (!mediaInitialized) {
                await startMedia(true);
            }

            if (!localStream) return;
            if (localStream.getAudioTracks().length > 0) {
                isMicOn = true;
                localStream.getAudioTracks().forEach(t => t.enabled = true);
                if (ws instanceof RoomSocket) ws.setMicActive(true);
                sendControlMessage('audio_state', true);
                updateMediaButtonUI();
                await new Promise(r => setTimeout(r, 1000));
            }

            if (localStream && localStream.getVideoTracks().length > 0) {
                isWebcamOn = true;
                localStream.getVideoTracks().forEach(t => t.enabled = true);
                localContainer.style.display = 'flex';
                sendControlMessage('video_state', true);
            }
            updateMediaButtonUI();
        }
    };

    const handleChatSubmit = (e: Event): void => {
        e.preventDefault();
        const message = chatInput.value.trim();
        if (!message) return;
        if (!ws || ws.readyState !== WebSocket.OPEN) {
            console.warn('[Chat] message not sent: the room socket is not open.');
            chatForm.classList.remove('send-failed');
            requestAnimationFrame(() => chatForm.classList.add('send-failed'));
            return;
        }
        const payload: { action: string; message: string; replyTo?: string } = {
            action: 'send_chat_message',
            message
        };
        if (replyingTo) {
            payload.replyTo = replyingTo.messageId;
        }
        ws.send(JSON.stringify(payload));
        chatInput.value = '';
        cancelReply();
    };

    const handleChatAreaClick = (e: Event): void => {
        const replyBtn = closestTo(e, '.reply-btn');
        if (replyBtn) {
            const messageEl = closestTo(e, '.chat-message');
            const messageId = messageEl?.dataset.messageId ?? '';
            if (messageStore[messageId]) {
                replyingTo = messageStore[messageId];
                renderReplyBanner();
                chatInput.focus();
            }
        }
    };

    const renderReplyBanner = (): void => {
        const banner = document.getElementById('chat-reply-banner');
        if (!banner) return;
        if (replyingTo) {
            banner.style.display = 'flex';
            banner.innerHTML = `
                <span class="reply-target-text">${t('chat.replyingTo', { sender: escapeHTML(replyingTo.sender) })}</span>
                <button id="cancel-reply-btn" title="${t('tooltips.cancelReply')}">&times;</button>
            `;
            $('cancel-reply-btn').addEventListener('click', cancelReply);
        } else {
            banner.style.display = 'none';
            banner.innerHTML = '';
        }
    };

    const cancelReply = (): void => {
        replyingTo = null;
        renderReplyBanner();
    };

    const closeModal = (): void => closeWindow(settingsModalOverlay);

    const updateMediaButtonUI = (): void => {
        toggleMicBtn.classList.toggle('inactive', !isMicOn);
        toggleMicBtn.setAttribute('aria-pressed', String(isMicOn));
        query(toggleMicBtn, 'i').className = isMicOn ? 'fas fa-microphone' : 'fas fa-microphone-slash';

        toggleVideoBtn.classList.toggle('inactive', !isWebcamOn);
        toggleVideoBtn.setAttribute('aria-pressed', String(isWebcamOn));
        query(toggleVideoBtn, 'i').className = isWebcamOn ? 'fas fa-video' : 'fas fa-video-slash';
        localContainer.classList.toggle('camera-off', !isWebcamOn);
    };

    const playNotificationSound = (): void => {
        if (!notificationAudioCtx || notificationAudioCtx.state !== 'running') return;
        const oscillator = notificationAudioCtx.createOscillator();
        const gainNode = notificationAudioCtx.createGain();
        oscillator.connect(gainNode);
        gainNode.connect(notificationAudioCtx.destination);

        oscillator.type = 'sine';
        oscillator.frequency.setValueAtTime(880, notificationAudioCtx.currentTime);
        gainNode.gain.setValueAtTime(0.1, notificationAudioCtx.currentTime);

        gainNode.gain.exponentialRampToValueAtTime(0.00001, notificationAudioCtx.currentTime + 0.1);
        oscillator.start(notificationAudioCtx.currentTime);
        oscillator.stop(notificationAudioCtx.currentTime + 0.1);
    };

    const showChatPeek = (data: { sender: string; message: string }): void => {
        const bubble = document.createElement('div');
        bubble.className = 'chat-peek-bubble';
        bubble.innerHTML = `
            <div class="chat-peek-sender">${escapeHTML(data.sender)}</div>
            <div class="chat-peek-message">${linkify(escapeHTML(data.message))}</div>
        `;
        bubble.addEventListener('click', () => {
            openChat();
            chatInput.focus();
        });
        chatTab.classList.add('unread');
        chatPeek.appendChild(bubble);
        while (chatPeek.firstChild && chatPeek.children.length > MAX_PEEK_BUBBLES) {
            chatPeek.removeChild(chatPeek.firstChild);
        }

        setTimeout(() => {
            bubble.classList.add('closing');
            bubble.addEventListener('animationend', () => bubble.remove());
        }, PEEK_LIFETIME_MS);
    };

    const initStartMenu = (): void => {
        const btn = document.getElementById('start-menu-btn');
        const modal = document.getElementById('start-menu-modal');
        if(!btn || !modal) return;
        pressByKey(btn);
        new MutationObserver(() => btn.setAttribute('aria-expanded', String(!modal.classList.contains('hidden')))).observe(modal, { attributes: true, attributeFilter: ['class'] });
        // The button keeps the focus when it opens the menu.
        for (const part of [btn, modal]) {
            part.addEventListener('keydown', (e) => {
                if (e.key !== 'Escape') return;
                modal.classList.add('hidden');
                btn.focus();
            });
        }

        btn.addEventListener('click', (e) => {
            e.stopPropagation();
            if (modal.classList.contains('hidden')) {
                modal.classList.remove('hidden');
                ws?.send(JSON.stringify({ action: 'get_apps' }));
            } else {
                modal.classList.add('hidden');
            }
        });

        document.addEventListener('click', (e) => {
            const target = e.target instanceof Node ? e.target : null;
            if (!modal.classList.contains('hidden') && !modal.contains(target) && !btn.contains(target)) {
                modal.classList.add('hidden');
            }
        });

        const tabs = modal.querySelectorAll<HTMLElement>('.sm-tab-btn');
        tabs.forEach(tab => {
            tab.addEventListener('click', () => {
                tabs.forEach(t => t.classList.remove('active'));
                tab.classList.add('active');
                modal.querySelectorAll('.sm-view').forEach(v => v.classList.remove('active'));
                $(`sm-view-${String(tab.dataset.tab)}`).classList.add('active');
            });
        });

        const search = $('sm-app-search', 'input');
        search.addEventListener('input', () => {
            renderStartMenu(search.value);
        });
    };

    const renderStartMenu = (filter = ''): void => {
        const searchInput = findById('sm-app-search', 'input');
        const currentFilter = filter || (searchInput ? searchInput.value : '');
        const launchGrid = document.getElementById('sm-app-grid');
        const activeList = document.getElementById('sm-active-list');

        if (launchGrid) launchGrid.innerHTML = '';
        if (activeList) activeList.innerHTML = '';

        const filteredApps = availableAppsList.filter(app => app.name.toLowerCase().includes(currentFilter.toLowerCase()));

        filteredApps.forEach(app => {
            const card = document.createElement('div');
            card.className = 'sm-app-card';

            if (app.running) card.classList.add('running');
            if (app.active) card.classList.add('active');

            if (pendingActions.has(`swap_${app.id}`)) {
                card.classList.add('pending');
                card.innerHTML = `<div class="spinner"></div><span>${t('startMenu.loading')}</span>`;
            } else {
                const showOverlay = app.running && !app.active;
                const overlay = showOverlay ? `<div class="running-overlay"><i class="fas fa-exchange-alt"></i></div>` : '';

                const iconHtml = app.logo ? `<img src="${escapeHTML(app.logo)}" alt="${escapeHTML(app.name)}">` : `<div class="app-icon-fallback"><i class="fas fa-image"></i></div>`;

                card.innerHTML = `${overlay}${iconHtml}<span>${escapeHTML(app.name)}</span>`;
                if (!app.active) {
                    card.tabIndex = 0;
                    card.setAttribute('role', 'button');
                    pressByKey(card);
                    card.onclick = (e) => {
                        e.stopPropagation();
                        pendingActions.add(`swap_${app.id}`);
                        renderStartMenu(currentFilter);
                        ws?.send(JSON.stringify({ action: 'swap_app', app_id: app.id, timezone: browserTimezone() }));
                    };
                }
            }
            if (launchGrid) launchGrid.appendChild(card);
        });

        const runningApps = availableAppsList.filter(app => app.running);
        runningApps.forEach(app => {
            const item = document.createElement('div');
            item.className = 'sm-session-item';

            const stopBtn = app.active
                ? `<button class="sm-btn-action sm-btn-stop" disabled title="${t('tooltips.cannotStopActive')}"><i class="fas fa-ban"></i></button>`
                : `<button class="sm-btn-action sm-btn-stop" data-action="stop" data-id="${escapeHTML(app.id)}" title="${t('tooltips.stopApp')}"><i class="fas fa-stop"></i></button>`;

            const swapBtn = !app.active
                ? `<button class="sm-btn-action sm-btn-swap" data-action="swap" data-id="${escapeHTML(app.id)}" title="${t('tooltips.swapApp')}"><i class="fas fa-exchange-alt"></i></button>`
                : '';

            let actionButtons: string;
            if (pendingActions.has(`app_${app.id}`)) {
                actionButtons = `<div class="spinner"></div>`;
            } else {
                actionButtons = `${swapBtn} <button class="sm-btn-action sm-btn-restart" data-action="restart" data-id="${escapeHTML(app.id)}" title="${t('tooltips.restartApp')}"><i class="fas fa-redo"></i></button> ${stopBtn}`;
            }

            const iconHtml = app.logo ? `<img src="${escapeHTML(app.logo)}">` : `<div class="app-icon-fallback"><i class="fas fa-image"></i></div>`;
            item.innerHTML = `
                ${iconHtml}
                <div class="sm-session-info">
                    <div class="sm-session-name">${escapeHTML(app.name)}</div>
                    <div class="sm-session-status">${app.active ? t('startMenu.activeVisible') : t('startMenu.runningBackground')}</div>
                </div>
                <div class="sm-session-actions">
                    ${actionButtons}
                </div>
            `;
            item.querySelectorAll('button').forEach(b => b.onclick = (e) => {
                e.stopPropagation();
                handleSessionAction(b.dataset.action, app.id);
            });
            if (activeList) activeList.appendChild(item);
        });
    };

    const handleSessionAction = (action: string | undefined, appId: string): void => {
        if (action === 'swap') {
            pendingActions.add(`swap_${appId}`);
            renderStartMenu();
            ws?.send(JSON.stringify({ action: 'swap_app', app_id: appId, timezone: browserTimezone() }));
        } else if (action === 'stop') {
            pendingActions.add(`app_${appId}`);
            renderStartMenu();
            ws?.send(JSON.stringify({ action: 'stop_app', app_id: appId }));
        } else if (action === 'restart') {
            pendingActions.add(`app_${appId}`);
            renderStartMenu();
            ws?.send(JSON.stringify({ action: 'restart_app', app_id: appId, timezone: browserTimezone() }));
        }
    };

    const initGamepadControls = (): void => {
        const sourceBox = document.getElementById('gamepad-source-box');
        if (!sourceBox) return;

        sourceBox.innerHTML = '';
        gamepadIcons = {};
        mkIcon = null;

        if (RULES.input_handoff) {
            mkIcon = document.createElement('div');
            mkIcon.id = 'mk-icon';
            mkIcon.className = 'gamepad-icon mk-icon';
            if (COLLAB_DATA.userRole === 'controller') {
                mkIcon.classList.add('draggable');
            }
            mkIcon.innerHTML = `<i class="fas fa-keyboard"></i><i class="fas fa-mouse" style="margin-inline-start: 3px; font-size: 0.8em;"></i>`;
            (COLLAB_DATA.userRole === 'controller' ? localContainer : sourceBox).appendChild(mkIcon);
        }

        if (!RULES.gamepads) return;
        for (let i = 1; i <= GAMEPAD_COUNT; i++) {
            const icon = document.createElement('div');
            icon.id = `gamepad-icon-${i}`;
            icon.className = 'gamepad-icon';
            if (COLLAB_DATA.userRole === 'controller') {
                icon.classList.add('draggable');
            }
            icon.dataset.gamepadId = String(i);
            icon.innerHTML = `<i class="fas fa-gamepad"></i><span class="gamepad-number">${i}</span>`;
            gamepadIcons[i] = icon;
            sourceBox.appendChild(icon);
        }
    };

    const updateGamepadIcons = (users: Viewer[]): void => {
        const sourceBox = document.getElementById('gamepad-source-box');
        if (!sourceBox || (!mkIcon && Object.keys(gamepadIcons).length === 0)) return;

        const assignedGamepadIds = new Set<unknown>();
        let mkAssigned = false;
        users.forEach(user => {
            // One slot, or a list for a participant with several controllers.
            const slots = slotsOf(user.slot);
            const slotContainer = user.token === COLLAB_DATA.userToken
                ? document.getElementById('local-user-container')
                : document.getElementById(`container-${user.token}`);
            slots.forEach((slot, position) => {
                assignedGamepadIds.add(slot);
                const icon = gamepadIcons[String(slot)];
                if (!icon || !slotContainer) return;
                // Side by side in the order the participant's controllers take them.
                icon.style.setProperty('--slot-position', String(position));
                if (icon.parentElement !== slotContainer) {
                    slotContainer.appendChild(icon);
                }
            });

            if (user.has_mk) {
                mkAssigned = true;
                const container = user.token === COLLAB_DATA.userToken
                    ? document.getElementById('local-user-container')
                    : document.getElementById(`container-${user.token}`);

                if (mkIcon && container && mkIcon.parentElement !== container) {
                    container.appendChild(mkIcon);
                }
            }
        });

        for (let i = 1; i <= GAMEPAD_COUNT; i++) {
            if (!assignedGamepadIds.has(i)) {
                const icon = gamepadIcons[i];
                if (icon && icon.parentElement !== sourceBox) {
                    icon.style.removeProperty('--slot-position');
                    sourceBox.appendChild(icon);
                }
            }
        }

        if (!mkAssigned && mkIcon && mkIcon.parentElement !== sourceBox) {
            if (COLLAB_DATA.userRole === 'controller') {
                const localContainer = document.getElementById('local-user-container');
                if (localContainer) localContainer.appendChild(mkIcon);
            } else {
                sourceBox.appendChild(mkIcon);
            }
        }
    };

    const DRAG_START_PX = 5;

    /** A press on a gamepad, the input icon, or a tile, until it moves far enough to drag. */
    interface PendingDrag {
        source: HTMLElement;
        kind: 'mk' | 'gamepad' | 'stream';
        pointerId: number;
        startX: number;
        startY: number;
    }

    /** A drag under way, its ghost under the pointer. */
    interface Drag extends PendingDrag {
        ghost: HTMLElement;
        offsetX: number;
        offsetY: number;
        over: HTMLElement | null;
    }

    let drag: Drag | null = null;

    const dragTargets = (): HTMLElement[] => Array.from(document.querySelectorAll<HTMLElement>('.video-container')).filter((container) => {
        const user = currentUserState.find(u => u.token === container.dataset.userToken);
        return container.id === 'gamepad-source-box' || user;
    });

    const beginDrag = (pending: PendingDrag): Drag => {
        const { source, pointerId } = pending;
        const ghost = source.cloneNode(true);
        if (!(ghost instanceof HTMLElement)) throw new Error('An element cloned to no element.');
        ghost.classList.add('drag-ghost');
        ghost.removeAttribute('id');
        const rect = source.getBoundingClientRect();
        ghost.style.width = `${rect.width}px`;
        ghost.style.height = `${rect.height}px`;
        document.body.appendChild(ghost);

        const started: Drag = { ...pending, ghost, offsetX: pending.startX - rect.left, offsetY: pending.startY - rect.top, over: null };
        drag = started;
        source.setPointerCapture(pointerId);

        if (started.kind === 'stream') {
            document.body.classList.add('dragging-stream');
            source.classList.add('reordering');
        } else {
            document.body.classList.add(started.kind === 'mk' ? 'dragging-mk' : 'dragging-gamepad');
            source.classList.add('dragging');
            dragTargets().forEach(c => c.classList.add('can-drop-gamepad'));
        }
        return started;
    };

    const moveGhost = (current: Drag, e: PointerEvent): void => {
        current.ghost.style.transform = `translate(${e.clientX - current.offsetX}px, ${e.clientY - current.offsetY}px)`;
    };

    const containerUnder = (e: PointerEvent): HTMLElement | null => {
        const el = document.elementFromPoint(e.clientX, e.clientY);
        const found = el ? el.closest('.video-container') : null;
        return found instanceof HTMLElement ? found : null;
    };

    const endDrag = (dropped: boolean): void => {
        if (!drag) return;
        const { source, kind, ghost, over } = drag;
        drag = null;
        ghost.remove();
        document.body.classList.remove('dragging-gamepad', 'dragging-mk', 'dragging-stream');
        source.classList.remove('dragging', 'reordering');
        document.querySelectorAll('.can-drop-gamepad, .drop-target').forEach(el => el.classList.remove('can-drop-gamepad', 'drop-target'));
        if (!dropped || kind === 'stream' || !over) return;

        if (kind === 'mk') {
            const tokenToAssign = (over.id === 'gamepad-source-box') ? COLLAB_DATA.userToken : over.dataset.userToken;
            ws?.send(JSON.stringify({ action: 'assign_mk', token: tokenToAssign }));
            return;
        }
        const gamepadId = Number.parseInt(source.dataset.gamepadId ?? '', 10);
        if (over.id === 'gamepad-source-box') {
            const parentContainer = source.parentElement;
            if (parentContainer && parentContainer.id !== 'gamepad-source-box') {
                // Only this slot: its holder keeps any others.
                ws?.send(JSON.stringify({ action: 'release_slot', slot: gamepadId }));
            }
        } else {
            const userToken = over.dataset.userToken;
            if (userToken) ws?.send(JSON.stringify({ action: 'assign_slot', viewer_token: userToken, slot: gamepadId }));
        }
    };

    videoStrip.addEventListener('pointerdown', (e) => {
        if (e.button !== 0 || drag) return;
        const icon = closestTo(e, '.gamepad-icon.draggable');
        const tile = closestTo(e, '.video-container.reorderable');
        let source: HTMLElement, kind: PendingDrag['kind'];
        if (icon) {
            source = icon;
            kind = icon.classList.contains('mk-icon') ? 'mk' : 'gamepad';
        } else if (tile && e.pointerType === 'mouse' && !closestTo(e, 'button')) {
            source = tile;
            kind = 'stream';
        } else {
            return;
        }
        const pending: PendingDrag = { source, kind, pointerId: e.pointerId, startX: e.clientX, startY: e.clientY };
        const onMove = (ev: PointerEvent): void => {
            if (ev.pointerId !== pending.pointerId) return;
            let current = drag;
            if (!current) {
                if (Math.hypot(ev.clientX - pending.startX, ev.clientY - pending.startY) < DRAG_START_PX) return;
                current = beginDrag(pending);
            }
            moveGhost(current, ev);
            const over = containerUnder(ev);
            if (current.kind === 'stream') {
                if (over && !over.classList.contains('pinned') && over !== current.source) {
                    const rect = over.getBoundingClientRect();
                    const before = ev.clientX - rect.left < rect.width / 2;
                    over.parentNode?.insertBefore(current.source, before ? over : over.nextSibling);
                }
                return;
            }
            const target = over && over.classList.contains('can-drop-gamepad') ? over : null;
            if (target !== current.over) {
                current.over?.classList.remove('drop-target');
                target?.classList.add('drop-target');
                current.over = target;
            }
        };
        const onEnd = (ev: PointerEvent): void => {
            if (ev.pointerId !== pending.pointerId) return;
            source.removeEventListener('pointermove', onMove);
            source.removeEventListener('pointerup', onEnd);
            source.removeEventListener('pointercancel', onEnd);
            endDrag(ev.type === 'pointerup');
        };
        source.addEventListener('pointermove', onMove);
        source.addEventListener('pointerup', onEnd);
        source.addEventListener('pointercancel', onEnd);
    });

    let isBouncing = false;
    videoStrip.addEventListener('wheel', e => {
        if (videoStrip.scrollWidth > videoStrip.clientWidth) {
            e.preventDefault();
            videoStrip.scrollLeft += e.deltaY;
        } else {
            if (isBouncing || Math.abs(e.deltaY) < 5) return;
            e.preventDefault();
            const bounceAmount = 20;
            const direction = e.deltaY > 0 ? -1 : 1;

            isBouncing = true;
            videoGridContent.style.transform = `translateX(${bounceAmount * direction}px)`;

            setTimeout(() => {
                videoGridContent.style.transform = 'translateX(0)';
                setTimeout(() => { isBouncing = false; }, 150);
            }, 150);
        }
    });

    if (videoToggleHandle) {
        videoToggleHandle.addEventListener('click', toggleVideoGrid);
        pressByKey(videoToggleHandle);
    }

    initGestures();

    settingsModalCloseBtn.addEventListener('click', closeModal);
    settingsModalOverlay.addEventListener('click', (e) => {
        if (e.target === settingsModalOverlay) closeModal();
    });

    audioInputSelect.addEventListener('change', () => {
        const chosen = audioInputSelect.value;
        preferredMicId = chosen;
        localStorage.setItem('collab_preferredMicId', chosen);
        restartMediaForDeviceChange().catch((err: unknown) => console.error('[Media] microphone switch failed:', err));
    });
    videoInputSelect.addEventListener('change', () => {
        const chosen = videoInputSelect.value;
        preferredCamId = chosen;
        localStorage.setItem('collab_preferredCamId', chosen);
        restartMediaForDeviceChange().catch((err: unknown) => console.error('[Media] webcam switch failed:', err));
    });

    videoStrip.addEventListener('click', (e) => {
        const btn = closestTo(e, '.remote-control-btn');
        if (!btn) return;

        unlockAllAudio();
        const token = btn.dataset.token ?? '';
        const stream = Object.hasOwn(remoteStreams, token) ? remoteStreams[token] : undefined;

        if (btn.classList.contains('mute-audio')) {
            if (!stream) return;
            stream.audioMuted = !stream.audioMuted;
            if (stream.publicId && ws instanceof RoomSocket) ws.setAudioActive(stream.publicId, !stream.audioMuted);
            if (stream.audioContext) {
                if (stream.audioMuted && stream.audioContext.state === 'running') {
                    void stream.audioContext.suspend();
                } else if (!stream.audioMuted && stream.audioContext.state === 'suspended') {
                    void stream.audioContext.resume();
                }
            }
            btn.classList.toggle('inactive', stream.audioMuted);
            query(btn, 'i').className = stream.audioMuted ? 'fas fa-microphone-slash' : 'fas fa-microphone';
        } else if (btn.classList.contains('mute-video')) {
            if (!stream) return;
            stream.videoMuted = !stream.videoMuted;
            btn.classList.toggle('inactive', stream.videoMuted);
            query(btn, 'i').className = stream.videoMuted ? 'fas fa-video-slash' : 'fas fa-video';

            if (stream.videoMuted) {
                // No further frames are decoded while muted, so the <video> would
                // otherwise sit frozen on the last one: hide it and blank the canvas.
                // The next frame after unmuting reveals the sink again.
                hideRemoteSink(stream);
                stream.ctx.fillStyle = '#222';
                stream.ctx.fillRect(0, 0, stream.canvas.width, stream.canvas.height);
            } else {
                stream.hasReceivedKeyFrame = false;
            }
        } else if (btn.classList.contains('resize-to-client')) {
            const res = clientResolutions[token];
            if (!res) {
                console.warn(`[Controller] No resolution data available for client ${token}`);
                return;
            }
            console.log(`[Controller] Manually resizing to client ${token}: ${String(res.width)}x${String(res.height)}`);
            const iframe = findById('session-frame', 'iframe');
            if (iframe && iframe.contentWindow) {
                resizeFrameTo(iframe.contentWindow, res);
            }
        } else if (btn.classList.contains('toggle-resolution-lock')) {
            isResolutionLocked = !isResolutionLocked;
            query(btn, 'i').className = isResolutionLocked ? 'fas fa-lock' : 'fas fa-lock-open';
            console.log(`[Controller] Resolution Lock is now ${isResolutionLocked}`);
            if (!isResolutionLocked) {
                applyAutoResolution();
            }
        } else if (btn.classList.contains('designate-speaker')) {
            const tokenToSet = (currentDesignatedSpeaker === token) ? null : token;
            ws?.send(JSON.stringify({ action: 'set_designated_speaker', token: tokenToSet }));
        }
    });

    applyTranslations(document.body, t);
    initDock();
    renderRoom();
    connectWebSocket();
    updateSpeakingIndicators();

    document.body.addEventListener('click', initNotificationAudio, { once: true });
    document.body.addEventListener('keydown', initNotificationAudio, { once: true });

    if (window.history.replaceState) {
        const url = new URL(window.location.href);
        url.searchParams.delete('access_token');
        window.history.replaceState({ path: url.href }, '', url.href);
    }

    const iframeEl = findById('session-frame', 'iframe');
    if (iframeEl) {
        const RESIZE_SETTLE_MS = 250;
        let resizeTimer: ReturnType<typeof setTimeout> | null = null;
        const reportResolution = (): void => {
            resizeTimer = null;
            if (ws && ws.readyState === WebSocket.OPEN) {
                const res = frameResolution(iframeEl);
                if (!FIXED_RESOLUTION) ws.send(JSON.stringify({ action: 'client_resolution', ...res }));
                if (COLLAB_DATA.userRole === 'controller') {
                    clientResolutions[COLLAB_DATA.userToken] = res;
                    if (!isResolutionLocked && currentMkOwner === COLLAB_DATA.userToken) {
                        applyAutoResolution();
                    }
                }
            }
        };
        const scheduleReport = (): void => {
            if (resizeTimer) clearTimeout(resizeTimer);
            resizeTimer = setTimeout(reportResolution, RESIZE_SETTLE_MS);
        };
        const resizeObserver = new ResizeObserver(scheduleReport);
        resizeObserver.observe(iframeEl);
        // A scale change keeps the CSS size, so the observer misses it.
        const watchScale = (): void => {
            window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`)
                .addEventListener('change', () => {
                    scheduleReport();
                    watchScale();
                }, { once: true });
        };
        watchScale();
        iframeEl.addEventListener('load', sendVolumeToIframe);
    }

    // Replicates selkies gaming mode from the top-level page: fullscreen the
    // frame, pointer lock the core's overlay inside it, keyboard lock from here.
    // Avoids the permission click-through of activating it in the child frame.
    const gamingMode = (() => {
        const LOCKED_KEYS = ['AltLeft', 'AltRight', 'Tab', 'Escape', 'MetaLeft', 'MetaRight', 'ContextMenu'];
        const LOCK_RETRY_MS = 60;
        const LOCK_RETRIES = 5;
        const ESCAPE_PRESSES = 3;
        const ESCAPE_WINDOW_MS = 1000;
        let boundDoc: Document | null = null;
        let active = false;
        let escapePresses = 0;
        let lastEscapeAt = 0;

        const frame = (): HTMLIFrameElement | null => findById('session-frame', 'iframe');
        const isFullscreen = (): boolean => {
            const el = frame();
            return !!el && document.fullscreenElement === el;
        };
        const frameDoc = (): Document | null => {
            const el = frame();
            try { return el ? el.contentDocument : null; } catch (err) { return null; }
        };
        const lockTarget = (): Element | null => {
            const el = frame();
            const doc = frameDoc();
            if (!el || !doc) return null;
            const input = el.contentWindow && el.contentWindow.webrtcInput;
            return (input && input.element) || doc.getElementById('overlayInput');
        };

        const requestLock = (attempt = 0): void => {
            if (!isFullscreen()) return;
            const doc = frameDoc();
            const target = lockTarget();
            if (!doc || !target || typeof target.requestPointerLock !== 'function') return;
            if (doc.pointerLockElement === target) return;
            // The frame's promise, or nothing where an older engine locks without one.
            const lock = (): Promise<void> | undefined => target.requestPointerLock();
            let request: Promise<void>;
            try {
                request = Promise.resolve(lock());
            } catch (err) {
                request = Promise.reject(err);
            }
            request.catch((err: unknown) => {
                // Chrome refuses a lock while fullscreen is still settling.
                if (attempt < LOCK_RETRIES) {
                    setTimeout(() => requestLock(attempt + 1), LOCK_RETRY_MS);
                } else {
                    console.warn('[Gaming] Pointer lock refused:', err);
                }
            });
        };
        const releaseLock = (): void => {
            const doc = frameDoc();
            if (doc && doc.pointerLockElement && typeof doc.exitPointerLock === 'function') doc.exitPointerLock();
        };
        const lockKeyboard = (): void => {
            if (navigator.keyboard && typeof navigator.keyboard.lock === 'function') {
                navigator.keyboard.lock(LOCKED_KEYS).catch((err: unknown) => console.warn('[Gaming] Keyboard lock refused:', err));
            }
        };
        const unlockKeyboard = (): void => {
            if (navigator.keyboard && typeof navigator.keyboard.unlock === 'function') {
                try { navigator.keyboard.unlock(); } catch (err) { /* nothing was locked */ }
            }
        };

        // Clicks in the stream wake audio and re-lock after an Escape release.
        const onFrameMouseDown = (e: MouseEvent): void => {
            unlockAllAudio();
            if (e.button === 0) requestLock();
        };
        // Selkies escape hatch: three quick Escapes exit, third press swallowed.
        // Bound at frame load so it runs before the core's keydown listener.
        const onFrameKeyDown = (e: KeyboardEvent): void => {
            if (!isFullscreen() || e.repeat) return;
            const now = performance.now();
            if (e.code !== 'Escape' || now - lastEscapeAt > ESCAPE_WINDOW_MS) escapePresses = 0;
            lastEscapeAt = now;
            if (e.code !== 'Escape') return;
            escapePresses += 1;
            if (escapePresses < ESCAPE_PRESSES) return;
            escapePresses = 0;
            e.preventDefault();
            e.stopImmediatePropagation();
            leave();
        };
        // Keyed by document; the window proxy survives a reload, listeners do not.
        const unbindFrame = (): void => {
            if (!boundDoc) return;
            try {
                const win = boundDoc.defaultView;
                if (win) win.removeEventListener('keydown', onFrameKeyDown, true);
                boundDoc.removeEventListener('mousedown', onFrameMouseDown, true);
            } catch (err) { /* frame gone */ }
            boundDoc = null;
        };
        const bindFrame = (): void => {
            const doc = frameDoc();
            if (!doc || doc === boundDoc) return;
            unbindFrame();
            const win = doc.defaultView;
            if (!win) return;
            win.addEventListener('keydown', onFrameKeyDown, true);
            doc.addEventListener('mousedown', onFrameMouseDown, true);
            boundDoc = doc;
        };

        const setActive = (next: boolean): void => {
            if (active === next) return;
            active = next;
            if (COLLAB_DATA.userRole !== 'controller' && ws && ws.readyState === WebSocket.OPEN) {
                ws.send(JSON.stringify({ action: 'force_cursor_render', state: next ? 1 : 0 }));
            }
        };

        const enter = (): void => {
            const el = frame();
            if (!el || typeof el.requestFullscreen !== 'function') return;
            // Locks are taken on fullscreenchange; the transition cancels an earlier lock.
            el.requestFullscreen().catch((err: unknown) => console.error('[Gaming] Fullscreen refused:', err));
            el.focus();
        };
        const leave = (): void => {
            if (document.fullscreenElement && document.exitFullscreen) {
                document.exitFullscreen().catch((err: unknown) => console.error(err));
            }
        };

        document.addEventListener('fullscreenchange', () => {
            if (isFullscreen()) {
                bindFrame();
                requestLock();
                lockKeyboard();
                setActive(true);
            } else {
                unlockKeyboard();
                releaseLock();
                setActive(false);
            }
        });
        // Bind every frame document as it loads; handlers idle outside gaming mode.
        const el = frame();
        if (el) {
            el.addEventListener('load', bindFrame);
            bindFrame();
        }

        return { toggle: () => (document.fullscreenElement ? leave() : enter()) };
    })();
});

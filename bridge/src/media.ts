/**
 * The desktop side of a call: FFmpeg captures the microphone and camera and plays
 * the other side's audio; the other side's video is decoded to JPEG frames for
 * the app. baileys-voip carries all of it inside the call (PCM, yuv420p, H.264).
 *
 * FFmpeg and FFplay are separate programs. The app ships them and passes their
 * places in FFMPEG_PATH and FFPLAY_PATH; without those they are taken from PATH. FFplay is used for playback because FFmpeg has no portable
 * "play to the default output device" muxer.
 */
import { execFile, spawn } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import { existsSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { PassThrough, Readable } from 'node:stream';
import {
  StreamType, VideoResource, VideoStreamType,
  createAudioPlayer, createAudioResource, createVideoPlayer, createVideoResource,
  type AudioPlayer, type AudioResource, type Call as VoipCall, type ReceivedVideoFrame, type VideoPlayer,
} from 'baileys-voip';
import { log } from './log.ts';

export const CALL_RATE = 16_000;
export const VIDEO_W = 640;
export const VIDEO_H = 360;
export const VIDEO_FPS = 15;
const VIDEO_BITRATE = 600_000;
/** Longest side of a remote preview frame. The other side keeps its own aspect ratio. */
const REMOTE_MAX = 480;
const REMOTE_FPS_GAP_MS = 70;
const PREVIEW_W = 320;
const PREVIEW_H = 180;
const PREVIEW_EVERY = 3;
const PREVIEW_GAP_MS = 110;
export const FRAME_BYTES = VIDEO_W * VIDEO_H * 3 / 2;
const DEVICE_TTL_MS = 30_000;
/** A camera that opened but gives no picture by now is blocked or in use. */
const CAMERA_WAIT_MS = 10_000;
/** Windows cameras can drop out with an I/O error when first woken, and work right after. */
const CAMERA_TRIES = 3;
const CAMERA_RETRY_MS = 500;

export interface InputSpec {
  /** FFmpeg input format: dshow, avfoundation, pulse, alsa or v4l2. */
  format: 'dshow' | 'avfoundation' | 'pulse' | 'alsa' | 'v4l2';
  /** The part after `-i`. */
  input: string;
}

export interface MediaPlan {
  ffmpeg: string;
  ffplay: string;
  audio: InputSpec;
  /** Present when the call may send video. */
  video?: InputSpec;
  /** The FFmpeg encoder for our video. Absent when this FFmpeg has none we can use. */
  encoder?: CallEncoder;
}

/**
 * Encoders that give one picture out for each one in, which baileys-voip relies on
 * (h264_mf holds frames back and stalls it). The FFmpeg we ship has only libopenh264.
 */
type CallEncoder = 'libx264' | 'libopenh264';

/** What to check when the camera does not work, in the words of this system's settings. */
export function cameraHint(platform: NodeJS.Platform = process.platform): string {
  if (platform === 'win32') return "Close other apps using the camera and turn video on again. If it keeps failing, check that Windows Settings > Privacy & security > Camera has 'Let desktop apps access your camera' on.";
  if (platform === 'darwin') return 'Close other apps using the camera and turn video on again. If it keeps failing, allow whats-rs in System Settings > Privacy & Security > Camera.';
  return 'Close other apps using the camera and turn video on again. If it keeps failing, check that your user may open /dev/video0 (often the "video" group).';
}

/** Why FFmpeg lost the camera, fit for the log: its own words, without the device's name or address. */
export function cameraFailure(stderr: string, code: number | null, input: string): string {
  const name = input.replace(/^video=/, '');
  const lines = stderr.split(/\r?\n/).map(line => line.replaceAll(input, 'camera').replaceAll(name, 'camera').replace(/^\[[^\]]*\]\s*/, '').trim());
  return `FFmpeg exit ${code}${lines.filter(Boolean).slice(-4).map(line => `; ${line}`).join('')}`;
}

const noCamera = () => new Error(`No camera was found for video calls. ${cameraHint()}`);
const noEncoder = () => new Error('This FFmpeg cannot send camera video. Use the one included with whats-rs, or one with libx264 or libopenh264.');

interface ToolPaths { ffmpeg: string; ffplay: string; encoder?: CallEncoder }
let toolsCache: Promise<ToolPaths> | undefined;
let deviceCache: { ffmpeg: string; at: number; audio: InputSpec[]; video: InputSpec[] } | undefined;

/** For tests: forget probes and enumerated devices. */
export function resetMediaCache() {
  toolsCache = undefined;
  deviceCache = undefined;
}

export function parseDshowDevices(text: string): { audio: string[]; video: string[] } {
  const out = { audio: [] as string[], video: [] as string[] };
  for (const line of text.split(/\r?\n/)) {
    const m = /"([^"]+)"\s+\((audio|video)\)\s*$/.exec(line);
    if (m) out[m[2] as 'audio' | 'video'].push(m[1]!);
  }
  return out;
}

export function parseAvfoundationDevices(text: string): { audio: string[]; video: string[] } {
  const out = { audio: [] as string[], video: [] as string[] };
  let section: 'audio' | 'video' | undefined;
  for (const line of text.split(/\r?\n/)) {
    if (/AVFoundation video devices/i.test(line)) { section = 'video'; continue; }
    if (/AVFoundation audio devices/i.test(line)) { section = 'audio'; continue; }
    if (!section) continue;
    const m = /\[(\d+)\]\s+(.*)$/.exec(line);
    if (m) out[section].push(m[1]!);
  }
  return out;
}

/** Splits a concatenated MJPEG stream into whole JPEG pictures. */
export class JpegSplitter {
  #buffer: Buffer = Buffer.alloc(0);
  #max: number;
  constructor(max = 4 * 1024 * 1024) { this.#max = max; }

  push(chunk: Buffer): Buffer[] {
    this.#buffer = this.#buffer.length ? Buffer.concat([this.#buffer, chunk]) : chunk;
    const out: Buffer[] = [];
    for (;;) {
      const start = this.#buffer.indexOf(JPEG_START);
      if (start < 0) {
        if (this.#buffer.length > 1) this.#buffer = this.#buffer.subarray(this.#buffer.length - 1);
        break;
      }
      if (start > 0) this.#buffer = this.#buffer.subarray(start);
      const end = this.#buffer.indexOf(JPEG_END, 2);
      if (end < 0) {
        if (this.#buffer.length > this.#max) this.#buffer = Buffer.alloc(0);
        break;
      }
      out.push(this.#buffer.subarray(0, end + JPEG_END.length));
      this.#buffer = this.#buffer.subarray(end + JPEG_END.length);
    }
    return out;
  }
}
const JPEG_START = Buffer.from([0xff, 0xd8]);
const JPEG_END = Buffer.from([0xff, 0xd9]);

interface RunResult { code: number | null; stdout: string; stderr: string }

function run(cmd: string, args: string[], timeoutMs = 5_000): Promise<RunResult> {
  return new Promise((resolve, reject) => {
    const child = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
    let stdout = '';
    let stderr = '';
    let settled = false;
    const finish = (result: RunResult) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(result);
    };
    const timer = setTimeout(() => { try { child.kill(); } catch {} finish({ code: child.exitCode, stdout, stderr }); }, timeoutMs);
    child.stdout!.on('data', d => { stdout = (stdout + String(d)).slice(-64_000); });
    child.stderr!.on('data', d => { stderr = (stderr + String(d)).slice(-64_000); });
    child.once('error', error => { if (settled) return; settled = true; clearTimeout(timer); reject(error); });
    child.once('close', (code, signal) => finish({ code: code ?? (signal ? -1 : 0), stdout, stderr }));
  });
}

function commandEnv(name: string): string | undefined {
  const value = process.env[name]?.trim();
  return value || undefined;
}

/** Resolves the external media tools, checking they start. */
export function resolveTools(): Promise<ToolPaths> {
  toolsCache ??= (async () => {
    const ffmpeg = commandEnv('FFMPEG_PATH') ?? 'ffmpeg';
    let ffplay = commandEnv('FFPLAY_PATH');
    if (!ffplay) {
      const override = commandEnv('FFMPEG_PATH');
      if (override) {
        const guess = join(dirname(override), basename(override).replace(/ffmpeg/i, 'ffplay'));
        ffplay = guess !== override && existsSync(guess) ? guess : 'ffplay';
      } else {
        ffplay = 'ffplay';
      }
    }
    try {
      await run(ffmpeg, ['-hide_banner', '-version']);
    } catch {
      throw new Error('Calls need FFmpeg, which could not be started. Reinstall whats-rs, or set FFMPEG_PATH.');
    }
    try {
      await run(ffplay, ['-hide_banner', '-version']);
    } catch {
      throw new Error('Calls need FFplay, which could not be started. Reinstall whats-rs, or set FFPLAY_PATH.');
    }
    const listed = await run(ffmpeg, ['-hide_banner', '-encoders']).catch(() => undefined);
    const encoder = (['libx264', 'libopenh264'] as const).find(name => listed?.stdout.includes(` ${name} `));
    return { ffmpeg, ffplay, ...(encoder ? { encoder } : {}) };
  })();
  toolsCache.catch(() => { toolsCache = undefined; });
  return toolsCache;
}

/** Runs FFmpeg on a local file and returns what it wrote to stdout. */
function convert(args: string[], timeout: number): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    execFile(commandEnv('FFMPEG_PATH') ?? 'ffmpeg', ['-nostdin', '-v', 'error', '-protocol_whitelist', 'file,pipe', ...args],
      { timeout, windowsHide: true, encoding: 'buffer', maxBuffer: 32 * 1024 * 1024 }, (error, stdout) => error ? reject(error) : resolve(stdout));
  });
}

/** H.264 encoders, best first. The FFmpeg we ship has the last two. */
const ENCODERS = [['libx264'], ['h264_mf', '-b:v', '1500k'], ['libopenh264', '-b:v', '1500k']];

/** WhatsApp sends GIFs as silent videos of at most 30 seconds. */
export async function gifToMp4(path: string, output: string) {
  for (const encoder of ENCODERS) {
    try {
      await convert(['-y', '-f', 'gif', '-ignore_loop', '1', '-i', path, '-t', '30',
        '-vf', 'fps=20,scale=640:640:force_original_aspect_ratio=decrease:force_divisible_by=2',
        '-an', '-c:v', ...encoder, '-pix_fmt', 'yuv420p', '-movflags', '+faststart', output], 60_000);
      return;
    } catch (e) { log('warn', `gif: ${encoder[0]} failed`, e) }
  }
  throw new Error('Could not convert this GIF');
}

/** The loudness of a recording in 64 steps from 0 to 100, as WhatsApp draws it. */
export async function waveform(path: string): Promise<Uint8Array> {
  const pcm = await convert(['-i', path, '-vn', '-ac', '1', '-ar', '8000', '-f', 's16le', 'pipe:1'], 30_000);
  const samples = Math.floor(pcm.length / 2);
  if (samples < 64) throw new Error('recording too short');
  const steps = Array.from({ length: 64 }, (_, i) => {
    const [from, to] = [Math.floor(i * samples / 64), Math.floor((i + 1) * samples / 64)];
    let sum = 0;
    for (let n = from; n < to; n++) sum += Math.abs(pcm.readInt16LE(n * 2));
    return sum / Math.max(1, to - from);
  });
  const top = Math.max(...steps, 1);
  return Uint8Array.from(steps, s => Math.round(s / top * 100));
}

async function findDevices(ffmpeg: string): Promise<{ audio: InputSpec[]; video: InputSpec[] }> {
  const now = Date.now();
  if (deviceCache && deviceCache.ffmpeg === ffmpeg && now - deviceCache.at < DEVICE_TTL_MS) {
    return { audio: deviceCache.audio, video: deviceCache.video };
  }
  let audio: InputSpec[] = [];
  let video: InputSpec[] = [];
  if (process.platform === 'win32') {
    const listed = await run(ffmpeg, ['-hide_banner', '-list_devices', 'true', '-f', 'dshow', '-i', 'dummy'], 8_000).catch(() => undefined);
    const devices = parseDshowDevices(`${listed?.stdout ?? ''}\n${listed?.stderr ?? ''}`);
    audio = devices.audio.map(name => ({ format: 'dshow', input: `audio=${name}` }));
    video = devices.video.map(name => ({ format: 'dshow', input: `video=${name}` }));
  } else if (process.platform === 'darwin') {
    const listed = await run(ffmpeg, ['-hide_banner', '-f', 'avfoundation', '-list_devices', 'true', '-i', ''], 8_000).catch(() => undefined);
    const devices = parseAvfoundationDevices(`${listed?.stdout ?? ''}\n${listed?.stderr ?? ''}`);
    audio = devices.audio.map(index => ({ format: 'avfoundation', input: `:${index}` }));
    video = devices.video.map(index => ({ format: 'avfoundation', input: `${index}:none` }));
  } else {
    const listed = await run(ffmpeg, ['-hide_banner', '-devices'], 5_000).catch(() => undefined);
    const text = `${listed?.stdout ?? ''}\n${listed?.stderr ?? ''}`;
    if (/\bpulse\b/.test(text)) audio = [{ format: 'pulse', input: 'default' }];
    else if (/\balsa\b/.test(text)) audio = [{ format: 'alsa', input: 'default' }];
    if (existsSync('/dev/video0')) video = [{ format: 'v4l2', input: '/dev/video0' }];
  }
  deviceCache = { ffmpeg, at: now, audio, video };
  return { audio, video };
}

/** Checks tools and picks the default input devices before a call is placed or answered. */
export async function planMedia(wantsVideo: boolean): Promise<MediaPlan> {
  const { ffmpeg, ffplay, encoder } = await resolveTools();
  const devices = await findDevices(ffmpeg);
  const audio = devices.audio[0];
  if (!audio) throw new Error('No microphone was found for calls.');
  if (wantsVideo && !devices.video[0]) throw noCamera();
  if (wantsVideo && !encoder) throw noEncoder();
  // Keep the camera in a voice call's plan too: the call can be upgraded to video later.
  return { ffmpeg, ffplay, audio, ...(devices.video[0] ? { video: devices.video[0] } : {}), ...(encoder ? { encoder } : {}) };
}

export function audioCaptureArgs(plan: MediaPlan): string[] {
  return [
    '-hide_banner', '-loglevel', 'error',
    '-f', plan.audio.format, '-i', plan.audio.input,
    '-vn', '-ac', '1', '-ar', String(CALL_RATE), '-f', 's16le', '-acodec', 'pcm_s16le', 'pipe:1',
  ];
}

export function videoCaptureArgs(plan: MediaPlan): string[] {
  if (!plan.video) throw noCamera();
  const filter = `scale=${VIDEO_W}:${VIDEO_H}:force_original_aspect_ratio=decrease,pad=${VIDEO_W}:${VIDEO_H}:(ow-iw)/2:(oh-ih)/2,fps=${VIDEO_FPS},format=yuv420p`;
  return [
    '-hide_banner', '-loglevel', 'error',
    '-f', plan.video.format, '-i', plan.video.input,
    '-an', '-vf', filter, '-pix_fmt', 'yuv420p', '-f', 'rawvideo', 'pipe:1',
  ];
}

/** baileys-voip's own encoder arguments need libx264; these do the same with libopenh264. */
export function openh264Args(): string[] {
  return [
    '-hide_banner', '-loglevel', 'error',
    '-f', 'rawvideo', '-pix_fmt', 'yuv420p', '-s', `${VIDEO_W}x${VIDEO_H}`, '-r', String(VIDEO_FPS), '-i', 'pipe:0',
    '-an', '-c:v', 'libopenh264', '-profile:v', 'constrained_baseline', '-rc_mode', 'bitrate', '-allow_skip_frames', '0',
    '-g', String(VIDEO_FPS * 2), '-b:v', String(VIDEO_BITRATE), '-maxrate', String(VIDEO_BITRATE),
    '-bsf:v', 'h264_metadata=aud=insert', '-fps_mode', 'passthrough', '-f', 'h264', 'pipe:1',
  ];
}

/** Turns raw camera frames into the H.264 a call sends. */
export function cameraResource(stream: Readable, encoder: CallEncoder): VideoResource {
  const size = { width: VIDEO_W, height: VIDEO_H, fps: VIDEO_FPS };
  return encoder === 'libx264'
    ? createVideoResource(stream, { ...size, inputType: VideoStreamType.Raw, bitrate: VIDEO_BITRATE })
    : new VideoResource(stream, { ...size, metadata: undefined, encoderArgs: openh264Args() });
}

export function playbackArgs(): string[] {
  // FFplay 8 no longer takes -ac; -ch_layout works there and in FFmpeg 6+ builds.
  return ['-hide_banner', '-loglevel', 'error', '-nodisp', '-autoexit', '-fflags', 'nobuffer', '-f', 's16le', '-ar', String(CALL_RATE), '-ch_layout', 'mono', '-i', 'pipe:0'];
}

/** Encodes sampled raw camera frames to small JPEGs for the in-app self-view. */
export function previewEncodeArgs(): string[] {
  const filter = `scale=${PREVIEW_W}:${PREVIEW_H},format=yuvj420p`;
  return [
    '-hide_banner', '-loglevel', 'error',
    '-f', 'rawvideo', '-pix_fmt', 'yuv420p', '-s', `${VIDEO_W}x${VIDEO_H}`, '-r', String(VIDEO_FPS), '-i', 'pipe:0',
    '-an', '-vf', filter, '-f', 'image2pipe', '-vcodec', 'mjpeg', '-q:v', '6', 'pipe:1',
  ];
}

/** Normalizes a sender's reported orientation to 0, 90, 180 or 270 degrees clockwise. */
export function orientationDegrees(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return (((Math.round(value / 90) % 4) + 4) % 4) * 90;
}

/**
 * What WhatsApp Web's renderer does with a received H.264 frame: turn it by the
 * rotation its sender reported (a phone held in portrait sends landscape-coded
 * frames with a 90/270 degree hint), swap its displayed width and height for a
 * quarter turn, and keep that displayed aspect ratio. No padding to 16:9.
 */
export function remoteVideoArgs(plan: MediaPlan, orientation = 0): string[] {
  const turn = orientationDegrees(orientation);
  const rotate = turn === 90 ? 'transpose=1,' : turn === 270 ? 'transpose=2,' : turn === 180 ? 'hflip,vflip,' : '';
  const filter = `${rotate}scale=${REMOTE_MAX}:${REMOTE_MAX}:force_original_aspect_ratio=decrease:force_divisible_by=2,format=yuvj420p`;
  // No `-fflags nobuffer` here: it drops the H.264 access units that carry the SPS/PPS.
  return [
    '-hide_banner', '-loglevel', 'error', '-flags', 'low_delay',
    '-f', 'h264', '-i', 'pipe:0', '-an', '-vf', filter,
    '-f', 'image2pipe', '-vcodec', 'mjpeg', '-q:v', '5', 'pipe:1',
  ];
}

export type FrameSource = 'remote' | 'local';

interface MediaSessionOptions {
  call: VoipCall;
  plan: MediaPlan;
  onFrame?: (jpeg: Buffer, source: FrameSource) => void;
  /** `camera` and `video` (its encoder) mean our video stopped. */
  onProblem?: (what: string, error?: unknown) => void;
}

/** Moves audio and video between one call and the desktop's devices. */
export class MediaSession {
  #call: VoipCall;
  #plan: MediaPlan;
  #onFrame?: (jpeg: Buffer, source: FrameSource) => void;
  #onProblem: (what: string, error?: unknown) => void;
  #destroyed = false;
  #procs = new Set<ChildProcess>();
  #mic?: ChildProcess;
  #micStream?: PassThrough;
  #player?: AudioPlayer;
  #audioResource?: AudioResource;
  #audioSub?: { unsubscribe(): void };
  #incoming?: Readable;
  #speaker?: ChildProcess;
  #cam?: ChildProcess;
  #camTimer?: NodeJS.Timeout;
  #camStream?: PassThrough;
  #videoPlayer?: VideoPlayer;
  #videoResource?: VideoResource;
  #videoSub?: { unsubscribe(): void };
  #h264?: Readable;
  #decoder?: ChildProcess;
  #remote = false;
  /** Rotation the remote decoder was built with (0, 90, 180 or 270 degrees). */
  #remoteOrientation: number | undefined;
  #remoteListener?: (frame: ReceivedVideoFrame) => void;
  #lastFrame = 0;
  #preview?: ChildProcess;
  #previewPending: Buffer = Buffer.alloc(0);
  #previewFrames = 0;
  #lastPreview = 0;
  #previewSplitter = new JpegSplitter();

  constructor(options: MediaSessionOptions) {
    this.#call = options.call;
    this.#plan = options.plan;
    this.#onFrame = options.onFrame;
    this.#onProblem = options.onProblem ?? ((what, error) => log('warn', `call ${what}`, error));
  }

  get destroyed() { return this.#destroyed; }
  get videoActive() { return Boolean(this.#videoPlayer); }
  get remoteActive() { return this.#remote; }

  #spawn(cmd: string, args: string[], stdio: ('ignore' | 'pipe')[]): ChildProcess {
    const child = spawn(cmd, args, { stdio: stdio as never, windowsHide: true });
    this.#procs.add(child);
    child.once('close', () => { this.#procs.delete(child); });
    return child;
  }

  #kill(child: ChildProcess | undefined) {
    if (!child) return;
    if (child.exitCode === null) {
      try { child.kill(); } catch {}
    }
  }

  #problem(what: string, error?: unknown) {
    if (!this.#destroyed) this.#onProblem(what, error);
  }

  startAudio() {
    if (this.#destroyed || this.#player) return;
    // Microphone -> PCM -> AudioPlayer -> call.
    const mic = this.#spawn(this.#plan.ffmpeg, audioCaptureArgs(this.#plan), ['ignore', 'pipe', 'pipe']);
    this.#mic = mic;
    const micStream = new PassThrough();
    this.#micStream = micStream;
    let micErr = '';
    mic.stderr!.on('data', d => { micErr = (micErr + String(d)).slice(-2_000); });
    mic.stdout!.pipe(micStream);
    mic.once('error', error => {
      if (this.#mic !== mic) return;
      this.#problem('microphone', error);
      micStream.destroy(error);
    });
    mic.once('close', code => {
      if (this.#mic !== mic) return;
      if (code && code !== 0) this.#problem('microphone', new Error(micErr.trim() || `FFmpeg exited with ${code}`));
      micStream.end();
    });
    try {
      const resource = createAudioResource(micStream, { inputType: StreamType.Raw });
      const player = createAudioPlayer({ behaviors: { noSubscriber: 'pause' } });
      player.on('error', error => this.#problem('audio', error));
      this.#audioResource = resource;
      this.#player = player;
      this.#audioSub = this.#call.subscribe(player);
      player.play(resource);
    } catch (error) {
      this.#problem('microphone', error);
      this.#kill(mic);
      this.#mic = undefined;
      micStream.destroy();
    }

    // Call -> PCM -> FFplay -> default output device.
    const incoming = this.#call.receiver.subscribe();
    this.#incoming = incoming;
    const speaker = this.#spawn(this.#plan.ffplay, playbackArgs(), ['pipe', 'ignore', 'pipe']);
    this.#speaker = speaker;
    let speakerErr = '';
    speaker.stderr!.on('data', d => { speakerErr = (speakerErr + String(d)).slice(-2_000); });
    speaker.stdin!.on('error', () => {});
    speaker.once('error', error => { if (this.#speaker === speaker) this.#problem('audio playback', error); });
    speaker.once('close', code => {
      if (this.#speaker === speaker && code && code !== 0) this.#problem('audio playback', new Error(speakerErr.trim() || `FFplay exited with ${code}`));
    });
    incoming.on('error', error => this.#problem('audio', error));
    incoming.pipe(speaker.stdin!);
  }

  /** Feeds the camera to `stream`, reopening it when it drops out before its first picture. */
  #openCamera(stream: PassThrough, tries: number) {
    log('info', 'call camera: opening');
    const input = this.#plan.video!.input;
    const asked = performance.now();
    const cam = this.#spawn(this.#plan.ffmpeg, videoCaptureArgs(this.#plan), ['ignore', 'pipe', 'pipe']);
    this.#cam = cam;
    let gavePicture = false;
    let camErr = '';
    cam.stderr!.on('data', d => { camErr = (camErr + String(d)).slice(-2_000); });
    cam.stdout!.once('data', () => {
      gavePicture = true;
      clearTimeout(this.#camTimer);
      log('info', `call camera: opened, first picture after ${Math.round(performance.now() - asked)} ms`);
    });
    cam.stdout!.pipe(stream, { end: false });
    cam.once('error', error => {
      if (this.#cam !== cam) return;
      this.#problem('camera', error);
      stream.destroy(error);
    });
    cam.once('close', code => {
      if (this.#cam !== cam || stream.destroyed) return;
      log('warn', `call camera: stopped after ${Math.round(performance.now() - asked)} ms; ${cameraFailure(camErr, code, input)}`);
      if (!gavePicture && tries > 1) {
        setTimeout(() => { if (this.#cam === cam && !stream.destroyed) this.#openCamera(stream, tries - 1); }, CAMERA_RETRY_MS);
        return;
      }
      this.#problem('camera', new Error(camErr.trim() || `FFmpeg exited with ${code}`));
      stream.end();
    });
  }

  /** Starts the camera and feeds it to the call. Throws when there is no camera. */
  enableVideo() {
    if (this.#destroyed || this.#videoPlayer) return;
    if (!this.#plan.video) throw noCamera();
    if (!this.#plan.encoder) throw noEncoder();
    const stream = new PassThrough();
    this.#camStream = stream;
    this.#camTimer = setTimeout(() => {
      log('warn', `call camera: no picture after ${CAMERA_WAIT_MS / 1000} s`);
      this.#problem('camera', new Error('no picture'));
    }, CAMERA_WAIT_MS);
    this.#openCamera(stream, CAMERA_TRIES);
    const resource = cameraResource(stream, this.#plan.encoder);
    // A second, lighter FFmpeg turns sampled raw frames into a small self-view.
    const preview = this.#spawn(this.#plan.ffmpeg, previewEncodeArgs(), ['pipe', 'pipe', 'pipe']);
    this.#preview = preview;
    this.#previewPending = Buffer.alloc(0);
    this.#previewFrames = 0;
    this.#lastPreview = 0;
    this.#previewSplitter = new JpegSplitter();
    let previewErr = '';
    preview.stderr!.on('data', d => { previewErr = (previewErr + String(d)).slice(-2_000); });
    preview.stdin!.on('error', () => {});
    preview.once('error', error => { if (this.#preview === preview) this.#problem('self view', error); });
    preview.once('close', code => {
      if (this.#preview === preview && code && code !== 0) this.#problem('self view', new Error(previewErr.trim() || `FFmpeg exited with ${code}`));
    });
    preview.stdout!.on('data', (chunk: Buffer) => {
      for (const jpeg of this.#previewSplitter.push(chunk)) {
        const now = performance.now();
        if (now - this.#lastPreview < PREVIEW_GAP_MS) continue;
        this.#lastPreview = now;
        try { this.#onFrame?.(jpeg, 'local'); } catch (error) { this.#problem('self view', error); }
      }
    });
    // Every raw frame also goes to the preview encoder at a low sampling rate.
    stream.on('data', (chunk: Buffer) => {
      const encoder = this.#preview;
      if (!encoder || encoder.exitCode !== null) return;
      this.#previewPending = this.#previewPending.length ? Buffer.concat([this.#previewPending, chunk]) : chunk;
      while (this.#previewPending.length >= FRAME_BYTES) {
        const frame = this.#previewPending.subarray(0, FRAME_BYTES);
        this.#previewPending = this.#previewPending.subarray(FRAME_BYTES);
        if (this.#previewFrames++ % PREVIEW_EVERY === 0 && !encoder.stdin!.writableNeedDrain) {
          try { encoder.stdin!.write(frame); } catch {}
        }
      }
      if (this.#previewPending.length > FRAME_BYTES * 2) {
        // Drop only whole frames so the remainder stays aligned with the next raw frame.
        this.#previewPending = this.#previewPending.subarray(this.#previewPending.length - (this.#previewPending.length % FRAME_BYTES));
      }
    });
    const player = createVideoPlayer({ behaviors: { noSubscriber: 'pause' } });
    player.on('error', error => { if (this.#videoPlayer === player) this.#problem('video', error); });
    this.#videoResource = resource;
    this.#videoPlayer = player;
    this.#videoSub = this.#call.subscribe(player);
    player.play(resource);
  }

  #stopPreview() {
    const preview = this.#preview;
    this.#preview = undefined;
    this.#previewPending = Buffer.alloc(0);
    try { preview?.stdin?.destroy(); } catch {}
    this.#kill(preview);
  }

  disableVideo() {
    clearTimeout(this.#camTimer);
    try { this.#videoPlayer?.stop(); } catch {}
    try { this.#videoSub?.unsubscribe(); } catch {}
    this.#videoSub = undefined;
    this.#videoPlayer = undefined;
    this.#videoResource = undefined;
    this.#stopPreview();
    const cam = this.#cam;
    this.#cam = undefined;
    this.#kill(cam);
    this.#camStream?.destroy();
    this.#camStream = undefined;
  }

  /** Starts a fresh remote subscription and decoder with the given rotation. */
  #startRemoteDecoder(orientation: number) {
    if (this.#destroyed || !this.#remote) return;
    this.#remoteOrientation = orientation;
    const oldStream = this.#h264;
    this.#h264 = undefined;
    try { oldStream?.unpipe(); } catch {}
    try { oldStream?.destroy(); } catch {}
    const oldDecoder = this.#decoder;
    this.#decoder = undefined;
    if (oldDecoder) {
      try { oldDecoder.stdin?.destroy(); } catch {}
      this.#kill(oldDecoder);
    }
    // A fresh subscription waits for a keyframe and asks the sender for one, so
    // a rotation never feeds the new decoder the tail of the old picture.
    const stream = this.#call.receiver.video();
    this.#h264 = stream;
    const decoder = this.#spawn(this.#plan.ffmpeg, remoteVideoArgs(this.#plan, orientation), ['pipe', 'pipe', 'pipe']);
    this.#decoder = decoder;
    let err = '';
    decoder.stderr!.on('data', d => { err = (err + String(d)).slice(-2_000); });
    decoder.stdin!.on('error', () => {});
    decoder.once('error', error => { if (this.#decoder === decoder) this.#problem('remote video', error); });
    decoder.once('close', code => {
      if (this.#decoder === decoder && code && code !== 0) this.#problem('remote video', new Error(err.trim() || `FFmpeg exited with ${code}`));
    });
    stream.on('error', error => { if (this.#h264 === stream) this.#problem('remote video', error); });
    stream.pipe(decoder.stdin!);
    const splitter = new JpegSplitter();
    decoder.stdout!.on('data', (chunk: Buffer) => {
      if (this.#decoder !== decoder) return;
      for (const jpeg of splitter.push(chunk)) {
        const now = performance.now();
        if (now - this.#lastFrame < REMOTE_FPS_GAP_MS) continue;
        this.#lastFrame = now;
        try { this.#onFrame?.(jpeg, 'remote'); } catch (error) { this.#problem('remote video', error); }
      }
    });
  }

  /**
   * Decodes the other side's H.264 stream into JPEG frames for the app. Like
   * WhatsApp Web's renderer, follows the rotation the sender reports and keeps
   * the rotated aspect ratio, so a portrait phone arrives as a portrait picture.
   */
  watchRemoteVideo() {
    if (this.#destroyed || this.#remote || this.#call.isGroup) return;
    this.#remote = true;
    const receiver = this.#call.videoReceiver;
    if (receiver && typeof receiver.on === 'function') {
      this.#remoteListener = (frame: ReceivedVideoFrame) => {
        const orientation = orientationDegrees(frame.orientation);
        if (orientation !== this.#remoteOrientation) this.#startRemoteDecoder(orientation);
      };
      receiver.on('frame', this.#remoteListener);
    }
    this.#startRemoteDecoder(0);
  }

  destroy() {
    if (this.#destroyed) return;
    this.#destroyed = true;
    clearTimeout(this.#camTimer);
    try { this.#player?.stop(); } catch {}
    try { this.#audioSub?.unsubscribe(); } catch {}
    this.#player = undefined;
    this.#audioSub = undefined;
    this.#audioResource = undefined;
    const mic = this.#mic;
    this.#mic = undefined;
    this.#kill(mic);
    this.#micStream?.destroy();
    this.#micStream = undefined;

    try { this.#incoming?.destroy(); } catch {}
    try { (this.#incoming as Readable & { unpipe?: (dest: unknown) => void } | undefined)?.unpipe?.(this.#speaker?.stdin); } catch {}
    this.#incoming = undefined;
    const speaker = this.#speaker;
    this.#speaker = undefined;
    try { speaker?.stdin?.destroy(); } catch {}
    this.#kill(speaker);

    try { this.#videoPlayer?.stop(); } catch {}
    try { this.#videoSub?.unsubscribe(); } catch {}
    this.#videoPlayer = undefined;
    this.#videoSub = undefined;
    this.#videoResource = undefined;
    this.#stopPreview();
    const cam = this.#cam;
    this.#cam = undefined;
    this.#kill(cam);
    this.#camStream?.destroy();
    this.#camStream = undefined;

    if (this.#remoteListener) {
      try { this.#call.videoReceiver?.off('frame', this.#remoteListener); } catch {}
      this.#remoteListener = undefined;
    }
    this.#remote = false;
    this.#remoteOrientation = undefined;
    try { this.#h264?.destroy(); } catch {}
    this.#h264 = undefined;
    const decoder = this.#decoder;
    this.#decoder = undefined;
    try { decoder?.stdin?.destroy(); } catch {}
    this.#kill(decoder);

    for (const proc of this.#procs) this.#kill(proc);
  }
}

import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough, Readable } from 'node:stream';
import { test } from 'node:test';
import { createCallManager } from 'baileys-voip';
import type { WASocket } from 'baileys';
import { CallCenter } from '../src/calls.ts';
import type { CallManagerLike, MediaLike } from '../src/calls.ts';
import {
  FRAME_BYTES, JpegSplitter, MediaSession, audioCaptureArgs, cameraFailure, cameraHint, cameraResource, parseAvfoundationDevices, parseDshowDevices, playbackArgs, previewEncodeArgs, remoteVideoArgs, videoCaptureArgs,
} from '../src/media.ts';
import type { MediaPlan } from '../src/media.ts';

const PN = '919800000001@s.whatsapp.net';
const LID = '12345@lid';
const GROUP = '120363000000000001@g.us';

const PLAN: MediaPlan = {
  ffmpeg: 'ffmpeg', ffplay: 'ffplay',
  audio: { format: 'dshow', input: 'audio=Microphone Array (AMD Audio Device)' },
  video: { format: 'dshow', input: 'video=HP Camera' },
};

class FakeCall extends EventEmitter {
  id: string;
  isGroup: boolean;
  videoEnabled = false;
  muted = false;
  status = 'offering';
  state: any = { status: 'offering' };
  peer = 'device@s.whatsapp.net';
  hangupCalls = 0;
  videoCalls: string[] = [];
  receiver = {
    subscribe: () => new Readable({ read() {} }),
    video: () => new Readable({ read() {} }),
  };
  constructor(id = 'C1', group = false) { super(); this.id = id; this.isGroup = group; }
  async setMuted(muted: boolean) { this.muted = muted; }
  async startVideo() { this.videoCalls.push('start'); this.videoEnabled = true; }
  async acceptVideo() { this.videoCalls.push('accept'); this.videoEnabled = true; }
  async resumeVideo() { this.videoCalls.push('resume'); this.videoEnabled = true; }
  async stopVideo() { this.videoCalls.push('stop'); this.videoEnabled = false; }
  async hangup() { this.hangupCalls++; this.setStatus('ended', { by: 'local' }); }
  setStatus(status: string, endReason?: any) {
    this.status = status;
    this.state = endReason ? { status, endReason } : { status };
    this.emit('stateChange', {}, this.state);
  }
}

class FakeOffer {
  id: string;
  from = `${PN.split('@')[0]}:2@s.whatsapp.net`;
  caller = LID;
  callerPn = PN;
  name?: string = 'Meera';
  isVideo = false;
  isGroup = false;
  groupJid?: string;
  call: FakeCall;
  accepted: any[] = [];
  rejected = 0;
  fail: Error | undefined;
  constructor(id = 'C1', call = new FakeCall(id)) { this.id = id; this.call = call; }
  async accept(options: { video?: boolean } = {}) {
    if (this.fail) throw this.fail;
    this.accepted.push(options);
    this.call.status = 'connecting';
    this.call.state = { status: 'connecting' };
    return this.call;
  }
  async reject() { this.rejected++ }
}

class FakeManager extends EventEmitter {
  places: { jid: string; options: any }[] = [];
  groups: { targets: string[] | string; options: any }[] = [];
  joins: { link: string; options: any }[] = [];
  destroyed = false;
  call = new FakeCall('C1');
  joinCall = new FakeCall('L1', true);
  async place(jid: string, options: any = {}) { this.places.push({ jid, options }); return this.call; }
  async placeGroupCall(targets: string[] | string, options: any = {}) { this.groups.push({ targets, options }); return this.call; }
  async joinCallLink(link: string, options: any = {}) { this.joins.push({ link, options }); return this.joinCall; }
  async destroy() { this.destroyed = true; }
}

class FakeMedia implements MediaLike {
  audio = 0;
  video = 0;
  disabled = 0;
  remote = 0;
  destroyed = false;
  frames: Buffer[] = [];
  onFrame?: (jpeg: Buffer, source: 'remote' | 'local') => void;
  onProblem?: (what: string, error?: unknown) => void;
  callId?: string;
  startAudio() { this.audio++ }
  enableVideo() { this.video++; if (this.failVideo) throw this.failVideo; }
  failVideo: Error | undefined;
  disableVideo() { this.disabled++ }
  watchRemoteVideo() { this.remote++ }
  destroy() { this.destroyed = true }
}

function setup(prepare?: (video: boolean) => Promise<MediaPlan>) {
  const manager = new FakeManager();
  const live: any[] = [];
  const media: FakeMedia[] = [];
  const prepareCalls: boolean[] = [];
  let prepareError: Error | undefined;
  const center = new CallCenter(manager as unknown as CallManagerLike, {
    emit: e => live.push(e),
    id: jid => jid === LID ? PN : jid,
    prepare: async video => { prepareCalls.push(video); if (prepareError) throw prepareError; return prepare ? prepare(video) : PLAN; },
    media: (call, _plan, onFrame, onProblem) => {
      const m = new FakeMedia();
      media.push(m);
      m.frames = [];
      m.onFrame = onFrame;
      m.onProblem = onProblem;
      m.callId = call.id;
      return m;
    },
    now: () => 1000,
  });
  return {
    manager, center, live, media,
    get prepares() { return prepareCalls },
    setPrepareError(e?: Error) { prepareError = e },
  };
}

const callEvents = (live: any[]) => live.filter(e => e.event === 'call').map(e => e.call);
const lastCall = (live: any[]) => callEvents(live).at(-1);

test('places a direct call, starts media, mutes, and ends through call events', async () => {
  const { manager, center, live, media, prepares } = setup();
  const result = await center.place({ chat: PN, video: false });
  assert.deepEqual(result, { id: 'C1' });
  assert.deepEqual(manager.places, [{ jid: PN, options: { video: false } }]);
  assert.deepEqual(prepares, [false]);
  let c = lastCall(live);
  assert.equal(c.phase, 'offering');
  assert.equal(c.direction, 'outgoing');
  assert.equal(c.chat, PN);
  assert.equal(media[0]!.audio, 1, 'microphone and speaker start before the call is answered');
  assert.equal(media[0]!.video, 0);

  manager.call.setStatus('ringing');
  assert.equal(lastCall(live).phase, 'ringing');
  manager.call.setStatus('active');
  c = lastCall(live);
  assert.equal(c.phase, 'active');
  assert.equal(c.since, 1000);

  await center.mute({ id: 'C1', muted: true });
  assert.equal(manager.call.muted, true);
  assert.equal(lastCall(live).muted, true);

  await center.hangup({ id: 'C1' });
  c = lastCall(live);
  assert.equal(c.phase, 'ended');
  assert.equal(c.reason, 'local');
  assert.equal(manager.call.hangupCalls, 1);
  assert.equal(media[0]!.destroyed, true);
  await assert.rejects(center.hangup({ id: 'C1' }), /already ended/);
});

test('a group chat rings the whole group through placeGroupCall', async () => {
  const { manager, center, live } = setup();
  manager.call = new FakeCall('G1', true);
  await center.place({ chat: GROUP, video: true });
  assert.deepEqual(manager.groups, [{ targets: GROUP, options: { video: true } }]);
  assert.deepEqual(manager.places, []);
  const c = lastCall(live);
  assert.equal(c.group, true);
  assert.equal(c.video, true);
  assert.equal(c.videoOn, false);
});

test('joins a video call link without turning the camera on, and reports the waiting room', async () => {
  const { manager, center, live, media } = setup();
  manager.joinCall.status = 'waiting';
  manager.joinCall.state = { status: 'waiting' };
  const result = await center.joinLink({ link: 'https://call.whatsapp.com/video/ABC123', video: false });
  assert.deepEqual(result, { id: 'L1' });
  assert.deepEqual(manager.joins, [{ link: 'https://call.whatsapp.com/video/ABC123', options: { video: false } }]);
  let c = lastCall(live);
  assert.equal(c.phase, 'waiting');
  assert.equal(c.group, true);
  assert.equal(c.video, true, 'a video link stays a video call even when we join without our camera');
  assert.equal(c.name, 'Call link');
  assert.equal(c.videoOn, false);
  assert.equal(media[0]!.audio, 1);
  assert.equal(media[0]!.video, 0);

  manager.joinCall.setStatus('active');
  c = lastCall(live);
  assert.equal(c.phase, 'active');
  assert.equal(c.since, 1000);

  manager.joinCall.emit('videoUpgradeRequest', 'peer');
  await center.mute({ id: 'L1', muted: true });
  await center.video({ id: 'L1', on: true });
  assert.equal(lastCall(live).videoOn, true);
  assert.equal(media[0]!.video, 1);
  assert.equal(media[0]!.remote, 0, 'group/link calls do not decode a single peer video stream');

  await center.hangup({ id: 'L1' });
  assert.equal(lastCall(live).phase, 'ended');
});

test('local self-view frames and remote frames are both labelled on callVideo events', async () => {
  const { manager, center, live, media } = setup();
  manager.call = new FakeCall('C1');
  await center.place({ chat: PN, video: true });
  const m = media[0]!;
  m.onFrame?.(Buffer.from([1, 2]), 'local');
  m.onFrame?.(Buffer.from([3, 4]), 'remote');
  const frames = live.filter(e => e.event === 'callVideo');
  assert.deepEqual(frames.map(f => [f.stream, Buffer.from(f.jpeg, 'base64')]), [['local', Buffer.from([1, 2])], ['remote', Buffer.from([3, 4])]]);
});

test('only one call at a time; a second offer or placement is refused', async () => {
  const { manager, center, live } = setup();
  const offer = new FakeOffer('C1');
  manager.emit('incoming', offer);
  assert.equal(lastCall(live).phase, 'ringing');
  const second = new FakeOffer('C2');
  manager.emit('incoming', second);
  assert.equal(second.rejected, 1, 'the second caller is declined');
  assert.equal(callEvents(live).length, 1);
  await assert.rejects(center.place({ chat: PN, video: false }), /already in a call/);
  assert.equal(manager.places.length, 0);
});

test('answers an incoming call with video and reports active/mute/upgrade/video controls', async () => {
  const { manager, center, live, media } = setup();
  const call = new FakeCall('C1');
  const offer = new FakeOffer('C1', call);
  offer.isVideo = true;
  manager.emit('incoming', offer);
  let c = lastCall(live);
  assert.equal(c.phase, 'ringing');
  assert.equal(c.direction, 'incoming');
  assert.equal(c.chat, PN, 'the phone-number id is canonical, not the private id');
  assert.equal(c.video, true);
  assert.equal(c.name, 'Meera');

  await center.answer({ id: 'C1', video: true });
  assert.deepEqual(offer.accepted, [{ video: true }]);
  c = lastCall(live);
  assert.equal(c.phase, 'connecting');
  assert.equal(media[0]!.audio, 1);
  assert.equal(media[0]!.video, 1);
  assert.equal(media[0]!.remote, 1);

  call.setStatus('active');
  c = lastCall(live);
  assert.equal(c.phase, 'active');
  assert.equal(c.since, 1000);

  await center.video({ id: 'C1', on: false });
  assert.deepEqual(call.videoCalls, ['stop']);
  assert.equal(lastCall(live).videoOn, false);
  assert.equal(media[0]!.disabled, 1);

  call.emit('videoUpgradeRequest', call.peer);
  c = lastCall(live);
  assert.equal(c.upgrade, true);
  await center.video({ id: 'C1', on: true });
  assert.deepEqual(call.videoCalls, ['stop', 'accept']);
  c = lastCall(live);
  assert.equal(c.videoOn, true);
  assert.equal(c.upgrade, false);
  assert.equal(media[0]!.video, 2);
});

test('a voice call answers without video and can be upgraded later', async () => {
  const { manager, center, live, media } = setup();
  const call = new FakeCall('C1');
  const offer = new FakeOffer('C1', call);
  manager.emit('incoming', offer);
  await center.answer({ id: 'C1', video: true });
  assert.deepEqual(offer.accepted, [{ video: false }], 'voice calls never accept video');
  call.setStatus('active');
  await center.video({ id: 'C1', on: true });
  assert.deepEqual(call.videoCalls, ['start']);
  assert.equal(lastCall(live).video, true);
  assert.equal(lastCall(live).videoOn, true);
  assert.equal(media[0]!.remote, 1);
  await center.video({ id: 'C1', on: false });
  await center.video({ id: 'C1', on: true });
  assert.deepEqual(call.videoCalls, ['start', 'stop', 'resume']);
});

test('the other side declining a video upgrade turns our camera back off', async () => {
  const { manager, center, live, media } = setup();
  const call = new FakeCall('C1');
  const offer = new FakeOffer('C1', call);
  manager.emit('incoming', offer);
  await center.answer({ id: 'C1', video: false });
  call.setStatus('active');
  await center.video({ id: 'C1', on: true });
  assert.equal(lastCall(live).videoOn, true);
  call.emit('peerVideo', 'disabled');
  assert.equal(lastCall(live).videoOn, true, 'the peer camera being off is not a refusal of our request');
  call.emit('peerVideo', 'upgradeReject');
  assert.equal(lastCall(live).videoOn, false);
  assert.equal(lastCall(live).upgrade, false);
  assert.ok(call.videoCalls.includes('stop'));
  assert.equal(media[0]!.disabled, 1);

  // An incoming request that the caller withdraws stops being offered too.
  const h = setup();
  const other = new FakeCall('C2');
  const offer2 = new FakeOffer('C2', other);
  h.manager.emit('incoming', offer2);
  await h.center.answer({ id: 'C2', video: false });
  other.setStatus('active');
  other.emit('videoUpgradeRequest', 'peer');
  assert.equal(lastCall(h.live).upgrade, true);
  other.emit('peerVideo', 'upgradeCancel');
  assert.equal(lastCall(h.live).upgrade, false);
  assert.equal(lastCall(h.live).videoOn, false);
});

test('declining, a caller giving up, and another device answering all end the ringing screen', async () => {
  const { manager, center, live } = setup();
  const offer = new FakeOffer('C1');
  manager.emit('incoming', offer);
  await center.decline({ id: 'C1' });
  assert.equal(offer.rejected, 1);
  let c = lastCall(live);
  assert.equal(c.phase, 'ended');
  assert.equal(c.reason, 'declined');

  const offer2 = new FakeOffer('C2');
  manager.emit('incoming', offer2);
  manager.emit('missed', 'C2', 'remote', { from: PN });
  c = lastCall(live);
  assert.equal(c.id, 'C2');
  assert.equal(c.reason, 'missed');

  const offer3 = new FakeOffer('C3');
  manager.emit('incoming', offer3);
  manager.emit('endedElsewhere', 'C3', 'accepted', {});
  c = lastCall(live);
  assert.equal(c.reason, 'answered_elsewhere');
  await assert.rejects(center.answer({ id: 'C3', video: false }), /no longer ringing/);
});

test('a call offered while offline becomes a missed-call notice with its chat id', () => {
  const { manager, live } = setup();
  manager.emit('missed', 'C9', 'offline', { from: LID });
  const c = lastCall(live);
  assert.equal(c.id, 'C9');
  assert.equal(c.phase, 'ended');
  assert.equal(c.reason, 'missed');
  assert.equal(c.chat, PN);
  assert.equal(c.detail, 'Missed while offline');
});

test('media failures end the call with a media reason and detail', async () => {
  const { manager, center, live } = setup();
  await center.place({ chat: PN, video: false });
  manager.call.setStatus('ended', { by: 'media', reason: 'ice', detail: 'no route' });
  const c = lastCall(live);
  assert.equal(c.phase, 'ended');
  assert.equal(c.reason, 'media');
  assert.equal(c.detail, 'ice: no route');
});

test('preflight errors do not place a call and leave an incoming offer ringing', async () => {
  const h = setup();
  h.setPrepareError(new Error('Calls need FFmpeg installed and on PATH, or FFMPEG_PATH set.'));
  await assert.rejects(h.center.place({ chat: PN, video: false }), /FFmpeg/);
  assert.equal(h.manager.places.length, 0, 'no offer goes out without working media tools');

  const offer = new FakeOffer('C1');
  h.manager.emit('incoming', offer);
  const before = callEvents(h.live).length;
  await assert.rejects(h.center.answer({ id: 'C1', video: false }), /FFmpeg/);
  const after = callEvents(h.live).slice(before);
  assert.equal(after.at(-1).phase, 'ringing', 'the ring returns so the app does not hang on Connecting');
  assert.equal(offer.accepted.length, 0);

  h.setPrepareError(undefined);
  await h.center.answer({ id: 'C1', video: false });
  assert.equal(offer.accepted.length, 1);
  await h.center.destroy();
  assert.equal(h.manager.destroyed, true);
  assert.equal(h.media[0]!.destroyed, true);
});

test('a failed camera turn-on is reported and leaves the voice call running', async () => {
  const { manager, center, live, media } = setup();
  const call = new FakeCall('C1');
  const offer = new FakeOffer('C1', call);
  manager.emit('incoming', offer);
  await center.answer({ id: 'C1', video: false });
  call.setStatus('active');
  media[0]!.failVideo = new Error('No camera was found for video calls.');
  await assert.rejects(center.video({ id: 'C1', on: true }), /camera|video/i);
  assert.equal(lastCall(live).phase, 'active');
  assert.equal(lastCall(live).videoOn, false);
  assert.equal(call.videoCalls.length, 0);
});

test('a camera failing during a call tells the user what to check and stops our video for the other side', async () => {
  const { manager, center, live, media } = setup();
  await center.place({ chat: PN, video: true });
  manager.call.videoEnabled = true;
  manager.call.setStatus('active');
  assert.equal(lastCall(live).videoOn, true);
  media[0]!.onProblem!('self view', new Error('x'));
  assert.equal(live.filter(e => e.event === 'callProblem').length, 0, 'only a lost camera is worth a notice');
  media[0]!.onProblem!('camera', new Error('denied'));
  assert.equal(lastCall(live).videoOn, false);
  assert.equal(lastCall(live).phase, 'active', 'the call goes on without video');
  assert.equal(media[0]!.disabled, 1);
  assert.deepEqual(manager.call.videoCalls, ['stop']);
  const problems = live.filter(e => e.event === 'callProblem');
  assert.equal(problems.length, 1);
  assert.ok(problems[0].text.includes(cameraHint()));
  await center.video({ id: 'C1', on: true });
  assert.deepEqual(manager.call.videoCalls, ['stop', 'resume'], 'video can be tried again');

  const h = setup();
  await h.center.place({ chat: PN, video: false });
  h.manager.call.startVideo = async () => { h.media[0]!.onProblem!('camera', new Error('denied')); };
  await h.center.video({ id: 'C1', on: true });
  assert.equal(lastCall(h.live).videoOn, false, 'a camera failing while the other side is asked stays off');
});

test('the log says why the camera was lost, without naming the device', () => {
  const why = cameraFailure('[dshow @ 0001] Could not run graph (sometimes caused by a device already in use by other application)\r\nError opening input file video=HP Camera.\r\n', 1, 'video=HP Camera');
  assert.equal(why, 'FFmpeg exit 1; Could not run graph (sometimes caused by a device already in use by other application); Error opening input file camera.');
});

test('the camera hint names the settings of each system', () => {
  assert.match(cameraHint('win32'), /turn video on again.*Windows Settings.*desktop apps/);
  assert.match(cameraHint('darwin'), /System Settings/);
  assert.match(cameraHint('linux'), /\/dev\/video0/);
});

const encoders = spawnSync(process.env.FFMPEG_PATH ?? 'ffmpeg', ['-hide_banner', '-encoders'], { encoding: 'utf8' }).stdout ?? '';
for (const encoder of ['libx264', 'libopenh264'] as const) {
  test(`camera frames become H.264 with ${encoder}, with a keyframe when asked`, { skip: !encoders.includes(` ${encoder} `) && 'not in this FFmpeg' }, async () => {
    const stream = new PassThrough();
    const resource = cameraResource(stream, encoder);
    const keys: boolean[] = [];
    try {
      const end = Date.now() + 20_000;
      while (keys.length < 20) {
        assert.ok(Date.now() < end && !resource.error, `stalled after ${keys.length} pictures: ${resource.error?.message ?? 'no error'}`);
        if (stream.readableLength + stream.writableLength < FRAME_BYTES) stream.write(Buffer.alloc(FRAME_BYTES, 100 + keys.length));
        const frame = resource.read();
        if (frame) { keys.push(frame.keyframe); if (keys.length === 5) resource.requestKeyframe(); }
        await new Promise(resolve => setTimeout(resolve, 10));
      }
    } finally { resource.destroy(); }
    assert.equal(keys[0], true);
    assert.ok(keys.slice(5, 14).includes(true), 'a requested keyframe comes soon');
  });
}

test('a camera that drops out before its first picture is reopened, and reported only if it keeps failing', { skip: !encoders.includes(' libopenh264 ') && !encoders.includes(' libx264 ') && 'no usable FFmpeg' }, async () => {
  const dir = mkdtempSync(join(tmpdir(), 'dak-camera-'));
  // Stands in for a camera: opening it fails until the file exists.
  const input = join(dir, 'camera.y4m');
  const ffmpeg = process.env.FFMPEG_PATH ?? 'ffmpeg';
  const sessions: MediaSession[] = [];
  // A connected call, which keeps taking pictures.
  const sink = { ready: () => true, writeVideoFrame() {} };
  const session = (events: string[]) => {
    const made = new MediaSession({
      call: Object.assign(new FakeCall(), { subscribe: (player: any) => { player.subscribe(sink); return { unsubscribe: () => player.unsubscribe(sink) }; } }) as any,
      plan: { ...PLAN, ffmpeg, video: { format: 'yuv4mpegpipe' as any, input }, encoder: encoders.includes(' libx264 ') ? 'libx264' : 'libopenh264' },
      onFrame: (_jpeg, source) => events.push(source),
      onProblem: what => events.push(`problem: ${what}`),
    });
    sessions.push(made);
    return made;
  };
  const first = async (events: string[]) => {
    for (const end = Date.now() + 9_000; !events.length && Date.now() < end;) await new Promise(resolve => setTimeout(resolve, 20));
    return events[0];
  };
  try {
    const failing: string[] = [];
    const broken = session(failing);
    broken.enableVideo();
    assert.equal(await first(failing), 'problem: camera');
    assert.ok(!existsSync(input));

    const events: string[] = [];
    const media = session(events);
    media.enableVideo();
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.equal(spawnSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc=s=320x180:r=15:d=4', '-pix_fmt', 'yuv420p', '-f', 'yuv4mpegpipe', input]).status, 0);
    assert.equal(await first(events), 'local', 'a second try gives the self-view without a notice');
  } finally {
    for (const made of sessions) made.destroy();
    await new Promise(resolve => setTimeout(resolve, 200));
    rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
});

test('hanging up while an answer is still being set up hangs the call up instead of starting media', async () => {
  const { manager, center, live, media } = setup();
  const call = new FakeCall('C1');
  const offer = new FakeOffer('C1', call);
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  offer.accept = async (options: { video?: boolean } = {}) => {
    offer.accepted.push(options);
    await gate;
    call.status = 'connecting';
    call.state = { status: 'connecting' };
    return call;
  };
  manager.emit('incoming', offer);
  const answering = center.answer({ id: 'C1', video: false });
  for (let i = 0; i < 5 && offer.accepted.length === 0; i++) await new Promise(resolve => setImmediate(resolve));
  assert.equal(offer.accepted.length, 1, 'the engine is now accepting');
  await center.hangup({ id: 'C1' });
  release();
  await answering;
  assert.equal(call.hangupCalls, 1);
  const ended = lastCall(live);
  assert.equal(ended.phase, 'ended');
  assert.equal(ended.reason, 'local');
  assert.equal(media.length, 0, 'no microphone or camera is opened for a call that was already hung up');
  await assert.rejects(center.answer({ id: 'C1', video: false }), /no longer ringing/);
});

test('the call manager loads its WASM engine and hooks call stanzas', async () => {
  class Socket extends EventEmitter {
    ev = this;
    logger = { level: 'warn', child() { return this }, trace() {}, debug() {}, info() {}, warn() {}, error() {} };
    authState = { creds: { me: { id: PN } } };
    signalRepository = { lidMapping: {} };
    ws = { isOpen: false };
    handler: unknown;
    getStatus() { return 'open' }
    generateMessageTag() { return '1' }
    setCallStanzaHandler(handler: unknown) { this.handler = handler }
    getUSyncDevices() { return [] }
    assertSessions() {}
    sendNode() {}
    onUnexpectedError() {}
  }
  const sock = new Socket();
  const manager = createCallManager(sock as unknown as WASocket);
  assert.equal(typeof sock.handler, 'function');
  await (manager as unknown as { ready: Promise<unknown> }).ready;
  await manager.destroy();
  assert.equal(sock.handler, undefined, 'destroying unhooks the call stanza handler');
});

test('concurrent place calls share the in-flight slot and only one starts', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center } = setup(async () => { await gate; return PLAN; });
  const first = center.place({ chat: PN, video: false });
  const second = center.place({ chat: PN, video: false });
  await assert.rejects(second, /already in a call/);
  release();
  assert.deepEqual(await first, { id: 'C1' });
  assert.equal(manager.places.length, 1);
});

test('concurrent place and joinLink cannot both start', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center } = setup(async () => { await gate; return PLAN; });
  const placing = center.place({ chat: PN, video: false });
  const joining = center.joinLink({ link: 'https://call.whatsapp.com/video/ABC123', video: false });
  await assert.rejects(joining, /already in a call/);
  release();
  assert.deepEqual(await placing, { id: 'C1' });
  assert.equal(manager.places.length, 1);
  assert.equal(manager.joins.length, 0);
});

test('concurrent joinLink calls share the in-flight slot', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center } = setup(async () => { await gate; return PLAN; });
  const first = center.joinLink({ link: 'https://call.whatsapp.com/video/ABC123', video: false });
  const second = center.joinLink({ link: 'https://call.whatsapp.com/video/DEF456', video: false });
  await assert.rejects(second, /already in a call/);
  release();
  assert.deepEqual(await first, { id: 'L1' });
  assert.equal(manager.joins.length, 1);
});

test('destroy while place is preparing rejects without starting a call', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center, media } = setup(async () => { await gate; return PLAN; });
  const placing = center.place({ chat: PN, video: false });
  await center.destroy();
  release();
  await assert.rejects(placing, /not available/);
  assert.equal(manager.places.length, 0);
  assert.equal(media.length, 0);
  assert.equal(manager.destroyed, true);
});

test('destroy while the manager is placing hangs up the returned call', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center, media } = setup();
  const call = new FakeCall('C9');
  manager.place = async (jid: string, options: any = {}) => {
    manager.places.push({ jid, options });
    await gate;
    return call;
  };
  const placing = center.place({ chat: PN, video: false });
  for (let i = 0; i < 5 && manager.places.length === 0; i++) await new Promise(resolve => setImmediate(resolve));
  await center.destroy();
  release();
  await assert.rejects(placing, /not available/);
  assert.equal(call.hangupCalls, 1);
  assert.equal(media.length, 0);
});

test('destroy while joining a call link hangs up the returned call', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const { manager, center, media } = setup();
  const call = new FakeCall('L9', true);
  manager.joinCallLink = async (link: string, options: any = {}) => {
    manager.joins.push({ link, options });
    await gate;
    return call;
  };
  const joining = center.joinLink({ link: 'https://call.whatsapp.com/video/ABC123', video: false });
  for (let i = 0; i < 5 && manager.joins.length === 0; i++) await new Promise(resolve => setImmediate(resolve));
  await center.destroy();
  release();
  await assert.rejects(joining, /not available/);
  assert.equal(call.hangupCalls, 1);
  assert.equal(media.length, 0);
});

test('destroy hangs up active calls and tolerates hangup failures', async () => {
  const { manager, center, media } = setup();
  await center.place({ chat: PN, video: false });
  await center.destroy();
  assert.equal(manager.call.hangupCalls, 1);
  assert.equal(media[0]!.destroyed, true);

  const h = setup();
  await h.center.place({ chat: PN, video: false });
  h.manager.call.hangup = async () => { throw new Error('network gone'); };
  await h.center.destroy();
  assert.equal(h.manager.destroyed, true);
  assert.equal(h.media[0]!.destroyed, true);
});

test('device parsing and media arguments target the chosen inputs', () => {
  const listed = [
    '[dshow @ 000] "HP True Vision FHD Camera" (video)',
    '[dshow @ 000]   Alternative name "@device_pnp_\\\\?\\usb#vid_05c8"',
    '[dshow @ 000] "OBS Virtual Camera" (video)',
    '[dshow @ 000] "Microphone Array (AMD Audio Device)" (audio)',
  ].join('\r\n');
  assert.deepEqual(parseDshowDevices(listed), {
    video: ['HP True Vision FHD Camera', 'OBS Virtual Camera'],
    audio: ['Microphone Array (AMD Audio Device)'],
  });
  const av = [
    'AVFoundation video devices:',
    '[0] FaceTime HD Camera',
    '[1] Capture screen 0',
    'AVFoundation audio devices:',
    '[0] MacBook Pro Microphone',
  ].join('\n');
  assert.deepEqual(parseAvfoundationDevices(av), { video: ['0', '1'], audio: ['0'] });

  assert.ok(audioCaptureArgs(PLAN).includes('audio=Microphone Array (AMD Audio Device)'));
  assert.ok(videoCaptureArgs(PLAN).includes('video=HP Camera'));
  assert.ok(videoCaptureArgs(PLAN).includes('pipe:1'));
  assert.ok(playbackArgs().includes('-nodisp') && playbackArgs().includes('mono'));
  assert.ok(remoteVideoArgs(PLAN).includes('mjpeg') && !remoteVideoArgs(PLAN).includes('nobuffer'));
  assert.ok(previewEncodeArgs().includes('rawvideo') && previewEncodeArgs().includes('mjpeg'));
  assert.throws(() => videoCaptureArgs({ ...PLAN, video: undefined }), /camera/);
});

test('remote video follows the sender orientation and keeps its rotated aspect ratio', () => {
  const args = (orientation: number) => remoteVideoArgs(PLAN, orientation).join(' ');
  const upright = args(0);
  assert.match(upright, /scale=480:480:force_original_aspect_ratio=decrease:force_divisible_by=2/);
  assert.ok(!upright.includes('pad='), 'portrait video must not be padded into a landscape canvas');
  assert.ok(!upright.includes('transpose'));
  assert.match(args(90), /transpose=1,scale=/);
  assert.match(args(180), /hflip,vflip,scale=/);
  assert.match(args(270), /transpose=2,scale=/);
  assert.match(args(-90), /transpose=2,scale=/, 'negative quarter turns wrap around');
  assert.match(args(450), /transpose=1,scale=/, 'whole turns wrap around');
});

test('JpegSplitter returns whole pictures across chunk boundaries and ignores garbage', () => {
  const one = Buffer.from([0xff, 0xd8, 1, 2, 3, 0xff, 0xd9]);
  const two = Buffer.from([0xff, 0xd8, 4, 5, 6, 7, 0xff, 0xd9]);
  const splitter = new JpegSplitter();
  assert.deepEqual(splitter.push(Buffer.from([0, 0, 0xff])), []);
  assert.deepEqual(splitter.push(Buffer.concat([one, Buffer.from([9]), two.subarray(0, 4)])), [one]);
  assert.deepEqual(splitter.push(two.subarray(4)), [two]);
});

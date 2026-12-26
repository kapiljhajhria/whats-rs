import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import { test } from 'node:test';
import { MediaSession } from '../src/media.ts';
import type { MediaPlan } from '../src/media.ts';

// `sort` (Windows) and `cat` (POSIX) keep reading stdin with unknown arguments.
const HANGING_TOOL = process.platform === 'win32' ? 'sort' : 'cat';
const PLAN: MediaPlan = {
  ffmpeg: HANGING_TOOL,
  ffplay: HANGING_TOOL,
  audio: { format: 'dshow', input: 'audio=Microphone' },
  video: { format: 'dshow', input: 'video=Camera' },
  encoder: 'libopenh264',
};

class FakeCall extends EventEmitter {
  isGroup = false;
  players: any[] = [];
  unsubscribed = 0;
  receiver = {
    subscribe: () => new PassThrough(),
    video: () => new PassThrough(),
  };
  videoReceiver = new EventEmitter();
  subscribe(player: unknown) {
    this.players.push(player);
    return { unsubscribe: () => { this.unsubscribed++ } };
  }
}

function breakStop(player: any) {
  const original = player.stop;
  player.stop = () => { throw new Error('stopped already'); };
  return () => {
    player.stop = original;
    try { original.call(player); } catch {}
    try { player.halt?.(); } catch {}
  };
}

test('MediaSession.destroy still tears down media and listeners when videoPlayer.stop throws', () => {
  const call = new FakeCall();
  const session = new MediaSession({ call: call as never, plan: PLAN });
  let restore: (() => void) | undefined;
  try {
    session.enableVideo();
    session.watchRemoteVideo();
    assert.equal(session.videoActive, true);
    assert.equal(session.remoteActive, true);
    assert.equal(call.videoReceiver.listenerCount('frame'), 1);
    assert.equal(call.players.length, 1);
    restore = breakStop(call.players[0]);

    assert.doesNotThrow(() => session.destroy());
    assert.equal(session.destroyed, true);
    assert.equal(session.videoActive, false);
    assert.equal(session.remoteActive, false);
    assert.equal(call.unsubscribed, 1);
    assert.equal(call.videoReceiver.listenerCount('frame'), 0);
  } finally {
    session.destroy();
    restore?.();
  }
});

test('MediaSession.disableVideo keeps cleaning up when videoPlayer.stop throws', () => {
  const call = new FakeCall();
  const session = new MediaSession({ call: call as never, plan: PLAN });
  let restore: (() => void) | undefined;
  try {
    session.enableVideo();
    restore = breakStop(call.players[0]);
    assert.doesNotThrow(() => session.disableVideo());
    assert.equal(session.videoActive, false);
    assert.equal(call.unsubscribed, 1);
    assert.equal(session.destroyed, false);
  } finally {
    session.destroy();
    restore?.();
  }
});

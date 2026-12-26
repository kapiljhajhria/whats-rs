// A stand-in bridge that misbehaves on request. argv: data folder, behaviour.
import { appendFileSync, existsSync, writeFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
const [dir, mode] = process.argv.slice(2);
const first = !existsSync(`${dir}/ran`);
writeFileSync(`${dir}/ran`, '1');
const say = o => process.stdout.write(`${JSON.stringify(o)}\n`);
const msg = n => ({ event: 'messages', seq: n, origin: 'live', messages: [{ id: `m${n}`, chat: '1@s.whatsapp.net', sender: '1@s.whatsapp.net', fromMe: false, ts: n, kind: 'text', text: `${n}`, status: 3 }] });
createInterface({ input: process.stdin }).on('line', l => {
  const { id, method, params } = JSON.parse(l);
  appendFileSync(`${dir}/calls`, `${JSON.stringify([method, params])}\n`);
  if (mode === 'hang' && first) return;
  if (method === 'hello') {
    say({ id, ok: { protocol: 1, store: 's', baileys: '0.0.0' } });
    console.log('noise from a library');
    say({ event: 'fromTheFuture', seq: 1 });
    for (let n = 2; n < 6; n++) say(msg(n));
    return;
  }
  if (method === 'connect') { say({ id, ok: null }); return say({ event: 'connection', state: 'open', user: { id: 'me@s.whatsapp.net' } }) }
  if (method === 'send' || method === 'sendFile') {
    if (mode === 'crash' && first) process.exit(1);
    if (mode === 'silent' && !globalThis.asked) { globalThis.asked = true; return say({ id, error: 'timed out waiting for WhatsApp to confirm' }) }
    if (params.text === 'refused') return say({ id, error: 'WhatsApp refused the message (463)' });
    if (params.text === 'bad') return say({ id, error: 'not-acceptable' });
    return say({ id, ok: { ts: 1 } });
  }
  if (method === 'call') {
    if (params.chat === 'fail') return say({ id, error: 'No microphone was found for calls.' });
    if (params.chat === 'crash') {
      say({ id, ok: { id: 'C9' } });
      say({ event: 'call', call: { id: 'C9', chat: '1@s.whatsapp.net', direction: 'outgoing', group: false, video: false, videoOn: false, muted: false, phase: 'offering' } });
      return process.exit(1);
    }
    say({ id, ok: { id: 'C1' } });
    say({ event: 'call', call: { id: 'C1', chat: params.chat, direction: 'outgoing', group: false, video: !!params.video, videoOn: !!params.video, muted: false, phase: 'offering' } });
    if (params.video) {
      say({ event: 'callVideo', id: 'C1', stream: 'remote', jpeg: Buffer.from([1, 2, 3]).toString('base64') });
      say({ event: 'callVideo', id: 'C1', stream: 'local', jpeg: Buffer.from([4, 5]).toString('base64') });
    }
    return;
  }
  if (method === 'joinCall') {
    if (!params.link || params.link.includes('fail')) return say({ id, error: 'Could not join the call link. Check that it is a valid WhatsApp call link and try again.' });
    say({ id, ok: { id: 'J1' } });
    say({ event: 'call', call: { id: 'J1', direction: 'outgoing', group: true, video: !!params.video, videoOn: !!params.video, muted: false, phase: 'waiting', name: 'Call link' } });
    return;
  }
  if (method === 'hangup' || method === 'decline') {
    say({ id, ok: null });
    say({ event: 'call', call: { id: params.id, chat: '1@s.whatsapp.net', direction: 'incoming', group: false, video: false, videoOn: false, muted: false, phase: 'ended', reason: method === 'decline' ? 'declined' : 'local' } });
    return;
  }
  if (method === 'callMute') {
    say({ id, ok: null });
    say({ event: 'call', call: { id: params.id, chat: '1@s.whatsapp.net', direction: 'incoming', group: false, video: false, videoOn: false, muted: !!params.muted, phase: 'active' } });
    return;
  }
  if (method === 'callVideo') {
    say({ id, ok: null });
    if (params.id === 'nocam') say({ event: 'callProblem', id: params.id, text: 'Your camera could not be used.' });
    say({ event: 'call', call: { id: params.id, chat: '1@s.whatsapp.net', direction: 'outgoing', group: false, video: true, videoOn: !!params.on, muted: false, phase: 'active' } });
    return;
  }
  if (method === 'answer') {
    say({ id, ok: null });
    say({ event: 'call', call: { id: params.id, chat: '1@s.whatsapp.net', direction: 'incoming', group: false, video: !!params.video, videoOn: !!params.video, muted: false, phase: 'active', since: 1234 } });
    return;
  }
  if (method === 'watch') {
    say({ id, ok: null });
    say({ event: 'presence', chat: '1@s.whatsapp.net', online: true, typing: true });
    return say({ event: 'messages', seq: 6, origin: 'live', messages: [{ id: 'm6', chat: '1@s.whatsapp.net', sender: '1@s.whatsapp.net', fromMe: false, ts: 6, kind: 'text', text: '6', status: 3 }] });
  }
  say({ id, ok: null });
  if (method === 'shutdown') process.exit(0);
}).on('close', () => process.exit(0));

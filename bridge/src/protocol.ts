/**
 * The contract between the Rust app and the bridge: one JSON object per line
 * over stdio. Nothing here may mention Baileys types. Bump PROTOCOL_VERSION
 * only for a change an older app could not read; adding optional fields is not
 * such a change. The Rust mirror is crates/dak/src/protocol.rs.
 */
export const PROTOCOL_VERSION = 1;

export type Kind =
  | 'text' | 'image' | 'video' | 'audio' | 'voice' | 'document' | 'sticker'
  | 'location' | 'contact' | 'poll' | 'deleted' | 'viewOnce' | 'album' | 'unsupported' | 'system' | 'gif';

/** Status: 0 failed, 1 sending, 2 sent, 3 delivered, 4 read. */
export type Status = 0 | 1 | 2 | 3 | 4;

export interface Media { mime?: string; name?: string; size?: number; width?: number; height?: number; seconds?: number;
  /** The loudness of a voice message over time: 64 steps from 0 to 100, base64. */
  waveform?: string }
/** What a link leads to, as its sender saw it. */
export interface Link { url: string; title: string; text?: string }
export interface Quote { id: string; sender?: string; text: string }
/** Someone mentioned in a message. `user` is the raw @user placeholder; `id` is the person's canonical id. */
export interface Mention { id: string; user: string }

export interface Message {
  id: string;
  chat: string;
  sender?: string;
  senderName?: string;
  fromMe: boolean;
  /** Unix seconds. */
  ts: number;
  kind: Kind;
  text: string;
  status: Status;
  quote?: Quote;
  media?: Media;
  /** How often it was passed on; WhatsApp says "many times" from 5. Absent when never. */
  forwarded?: number;
  /** The `album` message this photo or video belongs to. */
  album?: string;
  /** A tiny JPEG, base64, shown until the file is here, or the picture of `link`. */
  thumb?: string;
  link?: Link;
  /** People mentioned in `text`; WhatsApp writes @number placeholders that clients replace with names. */
  mentions?: Mention[];
}

/** Absent means unchanged. */
export interface Chat {
  id: string;
  name?: string;
  ts?: number;
  unread?: number;
  pinned?: boolean;
  mutedUntil?: number;
  archived?: boolean;
  /** Seconds until messages vanish, 0 for never. */
  disappearing?: number;
  blocked?: boolean;
}

export interface Receipt { chat: string; id: string; person: string; delivered?: number; read?: number; played?: number }

export interface Contact { id: string; name?: string; notify?: string }

export type ConnectionState = 'connecting' | 'pairing' | 'open' | 'offline' | 'unlinked' | 'replaced';

export type CallPhase = 'offering' | 'ringing' | 'waiting' | 'connecting' | 'active' | 'ended';

/** A call, as the app shows it. Live only: a bridge restart cannot resume a call. */
export interface CallInfo {
  id: string;
  /** The chat the call belongs to, once known (canonical id). */
  chat?: string;
  direction: 'incoming' | 'outgoing';
  group: boolean;
  /** A video call, whether or not our camera is on. */
  video: boolean;
  /** True while we send video. */
  videoOn: boolean;
  muted: boolean;
  phase: CallPhase;
  /** Caller's push name from the offer, when WhatsApp sent one. */
  name?: string;
  /** Unix seconds when the call became active. */
  since?: number;
  /** The other side asked to switch this call to video. */
  upgrade?: boolean;
  /** Why a call ended: local, declined, remote, remote_declined, missed, no_answer, busy, media, connection, answered_elsewhere, declined_elsewhere, error. */
  reason?: string;
  detail?: string;
}

/** Kept until the app confirms them, so a crash on either side loses nothing. */
export type DurableEvent =
  | { event: 'chats'; chats: Chat[] }
  | { event: 'contacts'; contacts: Contact[] }
  /** `origin` history is old news; offline and live messages count as unread, only live ones notify. */
  | { event: 'messages'; messages: Message[]; origin: 'history' | 'offline' | 'live' }
  | { event: 'status'; updates: { chat: string; id: string; status: Status }[] }
  /** When someone got, read or played one of our messages, in Unix seconds. Absent means not known to have. */
  | { event: 'receipts'; updates: Receipt[] }
  | { event: 'edit'; chat: string; id: string; text: string; mentions?: Mention[] }
  | { event: 'delete'; chat: string; id: string }
  | { event: 'reaction'; chat: string; id: string; sender: string; emoji: string }
  | { event: 'chatGone'; chat: string }
  /** Its messages are gone, the chat stays. */
  | { event: 'chatCleared'; chat: string }
  /** Everyone blocked; anybody else is not. */
  | { event: 'blocklist'; chats: string[] }
  /** Counts for messages the app stored before it knew about them. */
  | { event: 'forwarded'; messages: { chat: string; id: string; count: number }[]; viewOnce: { chat: string; id: string }[];
      /** Members name their album; an entry without one is an album itself. */
      albums: { chat: string; id: string; album?: string }[];
      previews: { chat: string; id: string; thumb?: string; link?: Link }[];
      /** Mentions recovered for messages stored before the app understood them. */
      mentions: { chat: string; id: string; mentions: Mention[] }[];
      waveforms?: { chat: string; id: string; waveform: string }[] }
  /** Everyone in a group, replacing who was known. */
  | { event: 'members'; chat: string; people: string[] }
  /** Absent means unchanged. `gone` removes the message from this account only. */
  | { event: 'mark'; chat: string; id: string; starred?: boolean; pinned?: boolean; gone?: boolean }
  | { event: 'merge'; from: string; to: string };

export type LiveEvent =
  | { event: 'connection'; state: ConnectionState; qr?: string; user?: { id: string; name?: string; username?: string }; detail?: string }
  | { event: 'history'; progress: number }
  /** Someone in the chat is online, typing, or both, plus when they were last seen (Unix seconds). Live only; reset on reconnect. */
  | { event: 'presence'; chat: string; online: boolean; typing: boolean; lastSeen?: number; recording?: boolean; participant?: string }
  | { event: 'photoChanged'; chat: string; removed: boolean }
  /** A call appeared, changed phase, or ended. */
  | { event: 'call'; call: CallInfo }
  /** One JPEG picture: the other side's video, or our camera for the self-view. */
  | { event: 'callVideo'; id: string; stream: 'remote' | 'local'; jpeg: string }
  /** Something in a running call stopped working. `text` is shown to the user. */
  | { event: 'callProblem'; id: string; text: string };

export type Outgoing =
  | (DurableEvent & { seq: number })
  | LiveEvent
  | { id: number; ok: unknown }
  | { id: number; error: string };

/** `store` changes when event numbering starts over. */
export interface Hello { protocol: number; store: string; bridge: string; baileys: string; node: string }

export interface Methods {
  hello: { params: { protocol: number }; result: Hello };
  ack: { params: { seq: number }; result: null };
  connect: { params: Record<string, never>; result: null };
  pair: { params: { phone: string }; result: { code: string } };
  /** `fresh`: nothing was said in this chat before, so our default message timer applies. */
  send: { params: { chat: string; id: string; text: string; mentions?: string[]; quote?: string; at?: number; fresh?: boolean }; result: { ts: number } };
  edit: { params: { chat: string; id: string; text: string; mentions?: string[] }; result: null };
  sendFile: { params: { chat: string; id: string; path: string; voice?: boolean; caption?: string; fresh?: boolean }; result: { ts: number } };
  react: { params: { chat: string; id: string; emoji: string }; result: null };
  forward: { params: { chat: string; id: string; to: string }; result: null };
  star: { params: { chat: string; id: string; starred: boolean }; result: null };
  /** Pins last 30 days, WhatsApp's longest choice. */
  pin: { params: { chat: string; id: string; pinned: boolean }; result: null };
  /** `everyone` takes the message back; otherwise it is only removed from this account. */
  remove: { params: { chat: string; id: string; everyone: boolean }; result: null };
  read: { params: { chat: string; ids: string[] }; result: null };
  typing: { params: { chat: string; active: boolean }; result: null };
  /** Our own availability: contacts see us online only while the app window is focused. */
  presence: { params: { online: boolean }; result: null };
  /** Starts presence and typing updates for these chats. Repeats are ignored until reconnect. */
  watch: { params: { chats: string[] }; result: null };
  download: { params: { chat: string; id: string; dir: string }; result: { path: string } };
  profilePhoto: { params: { chat: string }; result: { path: string | null } };
  /** The large version, for looking at. */
  fullPhoto: { params: { chat: string }; result: { path: string | null } };
  modify: { params: { chat: string; pinned?: boolean; archived?: boolean; mutedUntil?: number; markRead?: boolean }; result: null };
  disappearing: { params: { chat: string; seconds: number }; result: null };
  block: { params: { chat: string; blocked: boolean }; result: null };
  clear: { params: { chat: string }; result: null };
  deleteChat: { params: { chat: string }; result: null };
  leave: { params: { chat: string }; result: null };
  callLink: { params: { video: boolean }; result: { url: string } };
  /** Starts a voice or video call in a chat (a group chat rings everyone in it). */
  call: { params: { chat: string; video: boolean }; result: { id: string } };
  /** Joins a WhatsApp call link (`https://call.whatsapp.com/...`). `video` turns our camera on. */
  joinCall: { params: { link: string; video: boolean }; result: { id: string } };
  /** Answers a ringing call. `video` is ignored for voice calls. */
  answer: { params: { id: string; video: boolean }; result: null };
  decline: { params: { id: string }; result: null };
  hangup: { params: { id: string }; result: null };
  callMute: { params: { id: string; muted: boolean }; result: null };
  /** Turns our camera on or off; on also accepts the other side's video upgrade. */
  callVideo: { params: { id: string; on: boolean }; result: null };
  /** Our own profile and privacy choices, as WhatsApp has them now. */
  account: { params: Record<string, never>; result: { name: string; username: string | null; about: string; timer: number; privacy: Record<string, string> } };
  setPrivacy: { params: { name: string; value: string }; result: null };
  /** How long messages in new chats last, in seconds; 0 for ever. */
  setTimer: { params: { seconds: number }; result: null };
  setProfile: { params: { name?: string; about?: string; username?: string }; result: null };
  /** `path` is a square JPEG, or null to remove the photo. */
  setPhoto: { params: { path: string | null }; result: null };
  createGroup: { params: { name: string; people: string[] }; result: { chat: string } };
  logout: { params: Record<string, never>; result: null };
  shutdown: { params: Record<string, never>; result: null };
}
export type Method = keyof Methods;

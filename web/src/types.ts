// The app's own data, as the server sends it.

/** `core`: a source of Strata Core (its key in `url`: `stream-in/<id>`, `sdi/<card>/<n>`, `ndi-in/<name>`…). */
export type Protocol = 'core' | 'web' | 'pattern' | 'page';

/** A recorder's settings. */
export interface Recorder {
  id: string;
  name: string;
  protocol: Protocol;
  /** core: the source's key in Strata Core; web: the live's address. */
  url: string;
  /** rtmp / srt: listen (the source pushes) or call (we pull). */
  mode: 'listener' | 'caller';
  /** Listening port (rtmp / srt listener). */
  port: number;
  /** rtmp listener: application/key (live/web). */
  path: string;
  /** srt: latency, ms. */
  latency: number;
  /** srt: passphrase ("••••••••" when set). */
  passphrase: string;
  /** Network interface address for multicast (udp / rtp), empty = any. */
  iface: string;
  /** ndi: addresses where to look for the source (comma separated), empty = the local network. `url`: its NDI name. */
  host?: string;
  /** web: cookies.txt of a signed-in account ("••••••••" when set). */
  cookies?: string;
  /** web: the platform found from the address (sent by the server). */
  platform?: string;
  /** Loop length, hours. */
  loopHours: number;
  /** Who pressed REC last (account id). */
  recBy?: string;
  /** Expected bitrate, Mb/s: the loop's space is reserved from it (0 = unknown). DeckLink: the recording's bitrate. */
  bitrate: number;
  /** A source the server encodes (page, pattern, NDI, DeckLink): a constant rate (CBR), else variable (VBR). */
  cbr?: boolean;
  enabled: boolean;
  /** DeckLink: the card (from 0), its video input, the format ("auto": detected), the audio input and the channels captured. */
  device?: number;
  /** The logo's version (when it last changed), null without one (sent by the server). */
  logo?: number | null;
  connection?: string;
  videoMode?: string;
  audioInput?: string;
  audioChannels?: number;
  /** Not recorded during its slots either (Programmation: "Non enregistrée"); `enabled`: continuous. */
  slotsOff?: boolean;
  /** Test pattern: "smpte", "ebu" or "animated" (its format: `videoMode`; its bitrate: `bitrate`). */
  pattern?: string;
  /** HLS: the stream read when the playlist offers several (its playlist's address as written in it; empty: the best picture). */
  variant?: string;
}

/** What the Streamer shows (Vidéo, Son in the top bar): both, the picture alone, the sound alone. */
export type StreamerShow = 'both' | 'video' | 'sound';

export type RecorderState = 'off' | 'starting' | 'recording' | 'nosignal' | 'error' | 'waiting';

export interface MediaInfo {
  codec: string;
  width: number;
  height: number;
  /** Frames per second as a fraction. */
  fpsNum: number;
  fpsDen: number;
  interlaced: boolean;
  audioTracks: number;
  /** Each sound track's language ("fra", "eng"…; "" when not said). */
  audioLangs?: string[];
  /** Each sound track's kind: "ad" (audio description), "hi" (hard of hearing), "intl" (international sound); "". */
  audioKinds?: string[];
  /** The subtitle tracks' codecs ("dvb_subtitle", "dvb_teletext"…). */
  subtitles?: string[];
}

/** A recorder's live state. */
export interface RecorderStatus {
  id: string;
  state: RecorderState;
  /** Since when, ms (server time). */
  since: number;
  message: string;
  media: MediaInfo | null;
  /** bits/s over the last seconds. */
  bitrate: number;
  /** The loop: oldest and newest recorded instants, ms; null when empty. */
  oldest: number | null;
  newest: number | null;
  /** The loop alone (what programmed slots recorded before it is kept apart): its oldest instant, and its bytes. */
  loopFrom?: number | null;
  loopBytes?: number;
  bytes: number;
  /** The loop is shorter than asked: the disk limits removed its oldest part. */
  spaceLimited: boolean;
  /** The last bitrate measured while recording, bits/s (the loop's space follows it). */
  measured: number;
  /** The programme on air and the next one, from the source's guide (EPG). */
  onAir: Programme | null;
  next: Programme | null;
  /** Programmed: the slot recording now, and the next one. */
  slot: SlotTime | null;
  nextSlot: SlotTime | null;
  /** Reception problems in the last 10 minutes: packets lost before FFmpeg, damaged stream. */
  lost: number;
  damaged: number;
  /** The server is short of CPU: the preview's delay behind the recording (s), and whether it dropped some of the stream lately. */
  /** A source of the Core whose reception is not steady yet (it starts, or is read again). */
  settling?: boolean;
  /** A 2110 receiver of the Core that the NMOS controller has disconnected. */
  disconnected?: boolean;
  previewLag: number;
  previewDropped: boolean;
  /** A source read in MXL: what went wrong reading it since the app started (pictures gone before
   * they were read: repeated; pictures without their sound; jumps back onto the writer), and
   * whether something did in the last 10 minutes. */
  capture?: { repeated: number; silent: number; resynced: number; recent: boolean } | null;
  /** The picture black or frozen, the sound silent: since (server time, ms). */
  blackSince?: number | null;
  frozenSince?: number | null;
  silentSince?: number | null;
}

export interface SlotTime {
  name: string;
  start: number;
  end: number;
}

/** A programmed slot of a recorder (hours in the server's time zone). */
export interface Slot {
  id: string;
  recorder: string;
  name: string;
  /** One day, YYYY-MM-DD; empty when repeated. */
  date: string;
  /** Repeated on these days: 1 = Monday … 7 = Sunday. */
  days: number[];
  start: string;
  end: string;
  enabled: boolean;
  /** Who programmed it (account id). */
  by?: string;
  /** Sent by the server: the next (or current) occurrence. */
  next?: { start: number; end: number } | null;
  active?: boolean;
}

/** A programme of a source's guide (DVB EIT), server times in ms. */
export interface Programme {
  id: number;
  start: number;
  end: number;
  name: string;
  text?: string;
}

export interface Job {
  id: string;
  name: string;
  recorder: string;
  state: 'queued' | 'running' | 'done' | 'error';
  progress: number;
  message: string;
  clip: string | null;
}

export interface Clip {
  id: string;
  name: string;
  recorder: string;
  recorderName: string;
  /** First frame, ms (server time). */
  start: number;
  frames: number;
  fpsNum: number;
  fpsDen: number;
  format: string;
  size: number;
  createdAt: number;
  createdBy: string;
  /** The account that made it (empty: made before accounts were kept). */
  owner?: string;
  /** Who else sees it: everyone, or groups of users. */
  share?: { all: boolean; groups: string[] };
  /** Made by the one asking. */
  mine?: boolean;
  /** Shared with the one asking (not theirs). */
  sharedWithMe?: boolean;
  /** What the one asking may do with it (its own and the others' have their rights). */
  may?: { download: boolean; share: boolean; upload: boolean; delete: boolean };
  /** Deleted by itself at this time (ms); null: kept until deleted by hand. */
  expiresAt?: number | null;
  /** The picture with its sound, the sound alone, or one picture. */
  kind?: 'video' | 'audio' | 'image';
}

/*
 * Streaming: the destinations (reserved for Restream in Strata Core) and the lives under way,
 * as the server gives them; asked again when they change, and every second for the bitrates.
 */
import { useEffect, useState } from 'react';
import { api, useChanged } from './store';

export type DestProtocol = 'rtmp' | 'rtmps' | 'srt' | 'ndi' | 'sdi' | '2110';

export interface Destination {
  id: string;
  name: string;
  protocol: DestProtocol;
  /** The server (admins; operators only when it is handed to them). */
  url?: string | null;
  /** Its host: all an operator sees of the address. */
  host: string;
  /** Admins: masked when set. */
  key?: string;
  keyLive: boolean;
  latency?: number;
  passphrase?: string;
  encode: 'copy' | 'h264';
  height: number;
  videoKbps?: number | null;
  audioKbps?: number;
  /** Encoded again: a variable rate, else constant (CBR). */
  vbr?: boolean;
  exposeUrl: boolean;
  exposeBitrate: boolean;
  /** Sends the clean source, rather than its programme (image, overlay, sound). */
  clean?: boolean;
}

/** What the server counts of a programme's fluidity since it started. */
export interface Fluidity {
  /** Frames written in MXL, each in the grain of its instant. */
  written: number;
  /** Frames begun more than a frame late; the latest, ms. */
  late: number;
  lateMaxMs: number;
  /** Frames with the source's picture held (it came late). */
  repeated: number;
  /** Frames not made (the mixer more than two frames late). */
  skipped: number;
  /** Grains left empty in MXL (the Core repeats the picture before). */
  holes: number;
  /** Frames not written (ahead of their instant). */
  dropped: number;
  /** The source's pictures waiting: now, the fewest and the most of the last 10 s. */
  queue: number;
  queueMin: number;
  queueMax: number;
  /** The source read in MXL. */
  capture: { pictures: number; repeated: number; silent: number; resynced: number; queue: number };
}

/** What a viewer saw of it: pictures repeated, pictures skipped. */
export function faults(f?: Fluidity | null): { repeated: number; skipped: number } {
  if (!f) return { repeated: 0, skipped: 0 };
  return { repeated: f.repeated + f.holes + f.capture.repeated, skipped: f.skipped + f.dropped };
}

export interface StreamInfo {
  destination: string;
  source: string;
  /** Who started it (account id, name). */
  byId?: string;
  by?: string;
  started: number;
  state: 'connecting' | 'live' | 'retrying' | 'failed';
  message: string;
  note: string;
  liveSince: number | null;
  duration: number | null;
  bytes: number;
  kbps: number;
  /** kb/s, one a second, the last 10 minutes. */
  history: number[];
  /** Its destination's server cut the link: when the live stops unless it takes it again (server ms). */
  stopAt?: number | null;
  /** Its programme's fluidity (null: no programme made). */
  fluidity?: Fluidity | null;
}

/** The destinations Strata Core reserves for Restream; and why there are none, when it says. */
export function useDestinations(): [Destination[] | null, () => void, string] {
  const [list, setList] = useState<Destination[] | null>(null);
  const [error, setError] = useState('');
  const load = () =>
    void api<Destination[]>('GET', '/api/destinations').then(
      (l) => {
        setList(l);
        setError('');
      },
      (e) => {
        setList([]);
        setError((e as Error).message);
      },
    );
  useEffect(load, []);
  useChanged('destinations', load);
  return [list, load, error];
}

/** The lives under way, every `ms` (and at once when one starts or stops). */
/** The lives under way (`failed`: also those that could not start, with why). */
export function useStreams(ms = 1000, failed = false): StreamInfo[] {
  const [list, setList] = useState<StreamInfo[]>([]);
  const load = () => void api<StreamInfo[]>('GET', '/api/streams').then((all) => setList(failed ? all : all.filter((s) => s.state !== 'failed')), () => {});
  useEffect(() => {
    load();
    const i = setInterval(load, ms);
    return () => clearInterval(i);
  }, [ms]);
  useChanged('streams', load);
  return list;
}

/** "6,1 Mb/s". */
export function mbps(kbps: number, locale?: string): string {
  return `${(kbps / 1000).toLocaleString(locale, { maximumFractionDigits: 1, minimumFractionDigits: 1 })} Mb/s`;
}

/** "1,9 Go". */
export function volume(bytes: number, locale: string | undefined, fr: boolean): string {
  const gb = bytes / 1e9;
  return gb >= 1 ? `${gb.toLocaleString(locale, { maximumFractionDigits: 1 })} ${fr ? 'Go' : 'GB'}` : `${Math.round(bytes / 1e6).toLocaleString(locale)} ${fr ? 'Mo' : 'MB'}`;
}

/** "00:42:13". */
export function clockOf(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const p = (n: number) => String(n).padStart(2, '0');
  return `${p(Math.floor(s / 3600))}:${p(Math.floor((s % 3600) / 60))}:${p(s % 60)}`;
}

/** A programmed broadcast to come (Control Room): its destination, its source, its times. */
export interface NextBroadcast {
  id: string;
  destination: string;
  source: string;
  /** Its name (optional). */
  name?: string;
  start: number;
  end: number;
  repeat?: boolean;
}

/** The programmed broadcasts of the next 24 hours, one by occurrence (asked again when they change). */
export function useNextBroadcasts(): NextBroadcast[] {
  const [list, setList] = useState<NextBroadcast[]>([]);
  const load = () => {
    const now = Date.now();
    void api<{ next: NextBroadcast[] }>('GET', `/api/broadcasts?from=${now}&to=${now + 86_400_000}`).then((p) => setList(p.next ?? []), () => {});
  };
  useEffect(() => {
    load();
    const i = setInterval(load, 60_000);
    return () => clearInterval(i);
  }, []);
  useChanged('broadcasts', load);
  return list;
}

/** "12 min", "1 h 05". */
export function inMinutes(ms: number): string {
  const m = Math.max(1, Math.ceil(ms / 60_000));
  return m < 60 ? `${m} min` : `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')}`;
}

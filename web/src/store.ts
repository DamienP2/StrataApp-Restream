import { useEffect, useRef } from 'react';
import { create } from 'zustand';
import { setLang } from './i18n';
import { setTheme } from './theme';
import type { Recorder, RecorderStatus, Job } from './types';

export type Role = 'admin' | 'operator' | 'streamer' | 'viewer';
export const ROLES: Role[] = ['admin', 'operator', 'streamer', 'viewer'];

export interface PublicUser {
  id: string;
  username: string;
  displayName: string;
  role: Role;
  disabled: boolean;
  lang: string;
  theme: string;
  sso: boolean;
  roleFixed: boolean;
  /** What its groups let it do (Système › Accès › Autorisations): "extract.cut", "stream.run"… */
  perms?: string[];
  /** The groups it is in. */
  groups?: string[];
  /** The sources its groups let it see (null: all). */
  sources?: string[] | null;
}

export interface AuthState {
  needsSetup: boolean;
  user: PublicUser | null;
  serverName: string;
  sso: string | null;
  localAccounts: 'none' | 'adminOnly' | 'all';
  /** The live shown in the app: its fixed delay (s), or null (the player's own). */
  liveDelay?: number | null;
  /** The Strata Core (the Core), as the browser sees it: back, sign out. */
  cockpit?: string | null;
}

/** Restream's settings in the Core (Strata Core › Settings › Restream). */
export function coreSettingsUrl(): string {
  const base = useApp.getState().auth?.cockpit || '/';
  try {
    return new URL('reglages/applis/restream', new URL(base, location.href)).toString();
  } catch {
    return '/reglages/applis/restream';
  }
}

/** The Core's address with `?logout=1` (the Core closes its session) or as it is. */
export function cockpitUrl(logout = false): string {
  const base = useApp.getState().auth?.cockpit || '/';
  if (!logout) return base;
  try {
    const u = new URL(base, location.href);
    u.searchParams.set('logout', '1');
    return u.toString();
  } catch {
    return base;
  }
}

export interface Toast {
  id: number;
  message: string;
  kind: 'info' | 'error';
}

/** What a role may do (mirrors the server's checks). */
export const can = {
  admin: (u: PublicUser | null | undefined) => u?.role === 'admin',
  /** A right of its role (an admin has them all). */
  has: (u: PublicUser | null | undefined, perm: string) => u?.role === 'admin' || !!u?.perms?.includes(perm),
  extract: (u: PublicUser | null | undefined) => u?.role === 'admin' || !!u?.perms?.includes('cut.make'),
};

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

export async function api<T = unknown>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {};
  const raw = typeof Blob !== 'undefined' && body instanceof Blob; // a file goes as is
  if (body !== undefined) headers['Content-Type'] = raw ? (body as Blob).type || 'application/octet-stream' : 'application/json';
  const res = await fetch(path, { method, credentials: 'same-origin', headers, body: body === undefined ? undefined : raw ? (body as Blob) : JSON.stringify(body) });
  if (res.status === 401 && !path.startsWith('/api/auth/')) {
    // The Core's session ended: the page asked again goes through the Core's sign-in.
    const a = useApp.getState().auth;
    if (a?.user) location.reload();
  }
  if (!res.ok) throw new ApiError(res.status, (await res.text()) || res.statusText);
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

/** Lists changed by another client: `{"type":"changed","what":…}`. */
export const changeEvents = new EventTarget();
/** Every other server event, by its `type`. */
export const serverEvents = new EventTarget();

/** Runs `fn` when the server says `what` changed (and after a reconnection). */
export function useChanged(what: string, fn: () => void) {
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(() => {
    const on = () => ref.current();
    changeEvents.addEventListener(what, on);
    changeEvents.addEventListener('*', on);
    return () => {
      changeEvents.removeEventListener(what, on);
      changeEvents.removeEventListener('*', on);
    };
  }, [what]);
}

interface AppStore {
  auth: AuthState | null;
  /** The same user signed in elsewhere: this session ended. */
  elsewhere: boolean;
  connected: boolean;
  /** server time − local time, ms. */
  serverOffset: number;
  timezone: string;
  toasts: Toast[];
  /** The sources this account sees (its groups say which). */
  recorders: Recorder[];
  /** Every source the server sent. */
  allRecorders: Recorder[];
  status: Record<string, RecorderStatus>;
  /** The sources Strata Air records now: the names of its recordings. */
  air: Record<string, string[]>;
  jobs: Job[];
  init: () => Promise<void>;
  logout: () => Promise<void>;
  connect: () => void;
  toast: (message: string, kind?: 'info' | 'error') => void;
}

let socket: WebSocket | null = null;
let retry = 500;
let wanted = false;
let toastId = 0;
/** A hello was already received in this session: the next one follows a reconnection. */
let greeted = false;

/** Strata Air's recordings, by source. */
function airOf(v: unknown): Record<string, string[]> {
  return Object.fromEntries(((v as { id: string; names: string[] }[]) ?? []).map((x) => [x.id, x.names]));
}

function applyUser(u: PublicUser | null) {
  if (!u) return;
  setLang(u.lang);
  setTheme(u.theme || 'dark');
}

/** The account's rights again, after a refused connection. No longer let in by the Core: the
 * page reloads (the Core says why). */
async function recheck(set: (p: Partial<AppStore>) => void, get: () => AppStore) {
  try {
    const r = await fetch('/api/auth/state', { credentials: 'same-origin' });
    if (r.status === 401 || r.status === 403) {
      location.reload();
      return;
    }
    if (!r.ok) return;
    const auth = (await r.json()) as AuthState;
    // Unchanged: left as it is (a new user would ask to connect again at once).
    if (JSON.stringify(auth) !== JSON.stringify(get().auth)) set({ auth });
  } catch {
    // The server away: the next try tells.
  }
}

export const useApp = create<AppStore>((set, get) => ({
  auth: null,
  elsewhere: false,
  connected: false,
  serverOffset: 0,
  timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
  toasts: [],
  recorders: [],
  allRecorders: [],
  status: {},
  air: {},
  jobs: [],

  init: async () => {
    for (;;) {
      try {
        const auth = await api<AuthState>('GET', '/api/auth/state');
        applyUser(auth.user);
        set({ auth });
        // The rights read again now and then, should the Core's word that they changed be missed.
        setInterval(() => void recheck(set, get), 30_000);
        return;
      } catch {
        await new Promise((r) => setTimeout(r, 2000));
      }
    }
  },

  logout: async () => {
    wanted = false;
    greeted = false;
    socket?.close();
    socket = null;
    // The session is the Core's: it signs out there.
    location.href = cockpitUrl(true);
  },

  connect: () => {
    wanted = true;
    if (socket) return;
    const ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
    socket = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      retry = 500;
    };
    ws.onmessage = (m) => {
      let e: { type: string; [k: string]: unknown };
      try {
        e = JSON.parse(m.data);
      } catch {
        return;
      }
      switch (e.type) {
        case 'hello': {
          set({
            connected: true,
            serverOffset: (e.serverTime as number) - Date.now(),
            timezone: (e.timezone as string) || get().timezone,
            allRecorders: (e.recorders as Recorder[]) ?? [],
            status: Object.fromEntries(((e.status as RecorderStatus[]) ?? []).map((s) => [s.id, s])),
            jobs: (e.jobs as Job[]) ?? [],
            air: airOf(e.air),
          });
          const a = get().auth;
          if (a && e.user) set({ auth: { ...a, user: e.user as PublicUser, serverName: (e.serverName as string) ?? a.serverName } });
          if (greeted) changeEvents.dispatchEvent(new Event('*')); // reconnected: reload what is open
          greeted = true;
          break;
        }
        case 'changed':
          changeEvents.dispatchEvent(new Event(e.what as string));
          break;
        case 'recorders':
          set({ allRecorders: e.recorders as Recorder[] });
          break;
        case 'status':
          set((s) => ({ status: { ...s.status, ...Object.fromEntries((e.status as RecorderStatus[]).map((x) => [x.id, x])) } }));
          break;
        case 'jobs':
          set({ jobs: e.jobs as Job[] });
          break;
        case 'air':
          set({ air: airOf(e.recording) });
          break;
        case 'reconnect':
          // Rights changed in the Core: back at once, with the new ones (the server closes).
          retry = 0;
          break;
        case 'sessionEnded':
          wanted = false;
          set((s) => ({ elsewhere: true, connected: false, auth: s.auth ? { ...s.auth, user: null } : s.auth }));
          ws.close();
          break;
        default:
          serverEvents.dispatchEvent(new CustomEvent(e.type, { detail: e }));
      }
    };
    ws.onclose = () => {
      if (socket === ws) socket = null;
      set({ connected: false });
      if (!wanted) return;
      // Refused: the rights may have gone (the page then says so), or the app itself.
      if (!opened) void recheck(set, get);
      setTimeout(() => wanted && get().connect(), retry);
      retry = Math.min(Math.max(retry * 2, 500), 5000);
    };
  },

  toast: (message, kind = 'info') => {
    const id = ++toastId;
    set((s) => ({ toasts: [...s.toasts, { id, message, kind }] }));
    setTimeout(() => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })), 4000);
  },
}));

/** Server time now, ms. */
export const serverNow = () => Date.now() + useApp.getState().serverOffset;

// The sources shown: those the account's groups give it (all for an admin), kept up to date as
// the list or the account changes.
useApp.subscribe((s, prev) => {
  if (s.allRecorders === prev.allRecorders && s.auth?.user === prev.auth?.user) return;
  const only = s.auth?.user?.sources;
  useApp.setState({ recorders: only ? s.allRecorders.filter((r) => only.includes(r.id)) : s.allRecorders });
});

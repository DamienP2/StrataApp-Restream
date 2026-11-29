/*
 * The server's settings: GET /api/system on load, then every 5 s while the tab
 * is visible; an editable copy `cfg`, `dirty`, and `save()` (PUT /api/system/config,
 * then reload while the server restarts).
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { t } from '../i18n';
import { api, useApp, useChanged } from '../store';
import { showError } from '../ui/serverError';

export interface ServerConfig {
  name: string;
  /** The app's own settings (recordingsDir, clipsDir…). */
  [k: string]: unknown;
}

export interface SystemInfo {
  version: string;
  os: string;
  arch: string;
  hostname: string;
  cpus: number;
  dataDir: string;
  bind: string;
  uptimeSecs: number;
  timezone: string;
  /** Admins only. */
  config?: ServerConfig;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function useServerConfig() {
  const [info, setInfo] = useState<SystemInfo | null>(null);
  const [base, setBase] = useState<ServerConfig | null>(null);
  const [cfg, setCfgState] = useState<ServerConfig | null>(null);
  const [saving, setSaving] = useState(false);
  const live = useRef({ base, cfg });
  live.current = { base, cfg };

  /** Takes a fresh answer; the local copy follows unless it has changes. */
  const take = useCallback((s: SystemInfo) => {
    setInfo(s);
    if (!s.config) return;
    const { base: b, cfg: c } = live.current;
    if (!c || same(c, b)) setCfgState(s.config);
    setBase(s.config);
  }, []);

  const reload = useCallback(async () => {
    try {
      take(await api<SystemInfo>('GET', '/api/system'));
    } catch {
      /* next time */
    }
  }, [take]);

  useEffect(() => {
    void reload();
    const id = window.setInterval(() => {
      if (document.visibilityState === 'visible') void reload();
    }, 5000);
    return () => clearInterval(id);
  }, [reload]);
  useChanged('config', () => void reload());

  const setCfg = useCallback((f: ServerConfig | ((c: ServerConfig) => ServerConfig)) => {
    setCfgState((c) => (c ? (typeof f === 'function' ? f(c) : f) : c));
  }, []);

  const dirty = !!cfg && !!base && !same(cfg, base);

  const save = useCallback(async () => {
    const c = live.current.cfg;
    if (!c) return;
    setSaving(true);
    try {
      await api('PUT', '/api/system/config', c);
    } catch (e) {
      showError(e);
      setSaving(false);
      return;
    }
    setBase(c);
    useApp.getState().toast(t('Settings saved'));
    // The server restarts: try again every second, 15 times.
    for (let i = 0; i < 15; i++) {
      await sleep(1000);
      try {
        take(await api<SystemInfo>('GET', '/api/system'));
        break;
      } catch {
        /* still restarting */
      }
    }
    setSaving(false);
  }, [take]);

  const discard = useCallback(() => setCfgState(live.current.base), []);

  return { info, cfg, setCfg, dirty, saving, save, discard, reload };
}

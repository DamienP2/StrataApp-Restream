/*
 * The sources on the left of Extraction and Streamer: one line each (picture, state dot, logo,
 * name), only the ones that can be chosen. Extraction: recording / a loop to cut in (stopped).
 * Streamer: on air, then the others received (no title), the test patterns with them.
 */
import { useEffect, useState } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { t } from '../i18n';
import { navigate } from '../router';
import { useApp } from '../store';
import type { Recorder, RecorderStatus } from '../types';
import { RecLogo } from './RecLogo';
import { Receiving, receiving } from './Receiving';

interface Group {
  key: string;
  /** None: the list goes on under the group before. */
  label?: string;
  items: Recorder[];
}

/** A picture every 30 s for the sources received (the server keeps their last one). */
function useTick(ms: number) {
  const [n, setN] = useState(0);
  useEffect(() => {
    const i = setInterval(() => setN((x) => x + 1), ms);
    return () => clearInterval(i);
  }, [ms]);
  return n;
}

/** The picture of a source now: the Core's (any source of the Core, received here or not),
 * else what it records here; refreshed every `ms`. */
function usePicture(rec: Recorder | undefined, live: boolean, ms: number) {
  const [n, setN] = useState(0);
  const [ok, setOk] = useState(true);
  const core = rec?.protocol === 'core';
  useEffect(() => setOk(true), [rec?.id, live]);
  useEffect(() => {
    if (!rec || (!core && !live)) return;
    const i = setInterval(() => {
      setN((x) => x + 1);
      setOk(true);
    }, ms);
    return () => clearInterval(i);
  }, [rec, core, live, ms]);
  if (!rec || !ok || (!core && !live)) return { src: null as string | null, onError: () => setOk(false) };
  return { src: `/api/recorders/${rec.id}/${core ? 'live' : 'thumb'}.jpg?v=${n}`, onError: () => setOk(false) };
}

/** A source in the list: its picture now, its logo and name, on air or its state. */
function Line({ rec, on, air, onPick }: { rec: Recorder; on: boolean; air: number; onPick: () => void }) {
  const st = useApp((s) => s.status[rec.id]);
  const live = st?.state === 'recording';
  const pic = usePicture(rec, live, 10_000);
  const s = st?.state ?? 'off';
  const dot = live ? 'ok' : s === 'nosignal' || s === 'starting' ? 'warn' : s === 'error' ? 'bad' : '';
  return (
    <div className={`rs-src${on ? ' on' : ''}`} onClick={onPick}>
      <span className="rs-src-pic">
        {pic.src ? <img src={pic.src} alt="" loading="lazy" onError={pic.onError} /> : null}
        {receiving(st) && <Receiving compact />}
      </span>
      <span className="rs-src-name">
        <RecLogo rec={rec} size="sm" />
        <b title={rec.name}>{rec.name}</b>
      </span>
      {air > 0 ? <span className="rs-src-air">LIVE {air}</span> : <span className={`sc-grp-dot ${dot}`} />}
    </div>
  );
}

/** The Streamer's sources, by name (the one chosen is the main preview). */
function StreamSources({ current, base, onAir }: { current?: string; base: string; onAir?: (r: Recorder) => number }) {
  const recorders = useApp((s) => s.recorders);
  const list = [...recorders].sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }));
  return (
    <aside className="lib-nav sc-grp-nav rs-nav">
      <div className="rs-src-list">
        {list.length === 0 && <div className="sc-grp-empty">{t('No source')}</div>}
        {list.map((r) => (
          <Line key={r.id} rec={r} on={r.id === current} air={onAir?.(r) ?? 0} onPick={() => void navigate(`${base}/${r.id}`)} />
        ))}
      </div>
    </aside>
  );
}

export function SourceGroups({ kind, current, base, onAir }: { kind: 'extract' | 'stream'; current?: string; base: string; onAir?: (r: Recorder) => number }) {
  if (kind === 'stream') return <StreamSources current={current} base={base} onAir={onAir} />;
  return <Groups kind={kind} current={current} base={base} onAir={onAir} />;
}

function Groups({ kind, current, base, onAir }: { kind: 'extract' | 'stream'; current?: string; base: string; onAir?: (r: Recorder) => number }) {
  const { recorders, status } = useApp(useShallow((s) => ({ recorders: s.recorders, status: s.status })));
  const tick = useTick(30_000);
  const live = (r: Recorder) => status[r.id]?.state === 'recording';
  // A test pattern: in the Streamer only, offered even before it is made (choosing it makes it).
  const pattern = (r: Recorder) => r.protocol === 'pattern';
  const cut = recorders.filter((r) => !pattern(r));
  const loop = (r: Recorder) => status[r.id]?.oldest != null;
  const air = (r: Recorder) => (onAir?.(r) ?? 0) > 0;
  const groups: Group[] = (
    kind === 'extract'
      ? [
          { key: 'rec', label: t('Recording'), items: cut.filter(live) },
          { key: 'loop', label: t('Loop to cut in'), items: cut.filter((r) => !live(r) && loop(r)) },
        ]
      : [
          // Restream receives a source only while it is shown or sent: all are offered.
          { key: 'air', label: t('On air'), items: recorders.filter((r) => air(r)) },
          { key: 'pic', items: recorders.filter((r) => !air(r)) },
        ]
  ).filter((g) => g.items.length > 0);
  const dot = (r: Recorder, st?: RecorderStatus) => {
    const s = st?.state ?? 'off';
    if (s === 'recording') return kind === 'extract' || air(r) ? 'rec' : 'ok';
    return s === 'nosignal' || s === 'starting' ? 'warn' : s === 'error' ? 'bad' : s === 'waiting' ? 'plan' : '';
  };
  return (
    <aside className="lib-nav sc-grp-nav">
      <div className="lib-nav-section">
        <span className="grow">{t('Sources')}</span>
      </div>
      {groups.length === 0 && <div className="sc-grp-empty">{t('No source')}</div>}
      {groups.map((g) => (
        <div key={g.key} className="sc-grp">
          {g.label && (
            <div className="sc-grp-title">
              {g.label} <span className="sc-grp-n">{g.items.length}</span>
            </div>
          )}
          {g.items.map((r) => (
            <div key={r.id} className={`lib-nav-item sc-grp-it ${r.id === current ? 'on' : ''}`} onClick={() => void navigate(`${base}/${r.id}`)}>
              <span className="sc-grp-pic">
                {live(r) && <img src={`/api/recorders/${r.id}/thumb.jpg?v=${tick}`} alt="" onError={(e) => (e.currentTarget.style.display = 'none')} />}
                {receiving(status[r.id]) && <Receiving compact />}
              </span>
              <span className={`sc-grp-dot ${dot(r, status[r.id])}`} />
              <RecLogo rec={r} size="sm" />
              <span className="sc-grp-name" title={r.name}>
                {r.name}
              </span>
            </div>
          ))}
        </div>
      ))}
    </aside>
  );
}

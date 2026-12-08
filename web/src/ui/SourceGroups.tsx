/*
 * The sources on the left of the Streamer: one line each (picture, logo, name, on air), by name.
 */
import { Flag, SourceRow } from '@strata/ui';
import { useEffect, useState } from 'react';
import { t } from '../i18n';
import { navigate } from '../router';
import { useApp } from '../store';
import type { Recorder } from '../types';
import { RecLogo } from './RecLogo';
import { Receiving, receiving } from './Receiving';

/** The picture of a source now: the Core's (any source of the Core, received here or not),
 * else what it records here; refreshed every `ms`. */
export function usePicture(rec: Recorder | undefined, live: boolean, ms: number) {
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
  return (
    <SourceRow
      className="rs-src"
      selected={on}
      title={rec.name}
      onClick={onPick}
      pic={
        <>
          {pic.src ? <img src={pic.src} alt="" loading="lazy" onError={pic.onError} /> : null}
          {receiving(st) && <Receiving compact off={st?.disconnected} />}
        </>
      }
      logo={<RecLogo rec={rec} size="sm" />}
      name={rec.name}
      end={air > 0 ? <Flag>LIVE {air}</Flag> : undefined}
    />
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

export function SourceGroups({ current, base, onAir }: { kind?: 'stream'; current?: string; base: string; onAir?: (r: Recorder) => number }) {
  return <StreamSources current={current} base={base} onAir={onAir} />;
}

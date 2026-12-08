/*
 * Control Room: the destinations, one line each, with the source each sends now, and the day (or
 * the week) of their broadcasts: what they sent, what they send, what is programmed. A broadcast
 * is programmed on a destination with a source, once or on days of the week (in the server's time
 * zone): it starts by itself and stops at its end.
 */
import { Flag } from '@strata/ui';
import { CalendarClock, ChevronLeft, ChevronRight, Plus, Square, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import { useShallow } from 'zustand/react/shallow';
import { useDisplayPref } from '../displayPrefs';
import { locale, t } from '../i18n';
import { api, can, serverNow, useApp, useChanged } from '../store';
import { clockOf, useDestinations, useStreams, type Destination, type StreamInfo } from '../streams';
import { parts } from '../tc';
import type { Recorder } from '../types';
import { Field } from '../settings/ui';
import { Dropdown } from '../ui/Dropdown';
import { ProtoTag, PROTO_LABEL } from '../ui/destination';
import { Segmented } from '../ui/fields';
import { confirmDialog, promptDialog } from '../ui/dialogs';
import { RecLogo } from '../ui/RecLogo';
import { showError } from '../ui/serverError';
import { usePicture } from '../ui/SourceGroups';

interface Broadcast {
  id: string;
  destination: string;
  source: string;
  date: string;
  days: number[];
  start: string;
  end: string;
  enabled: boolean;
  by: string;
  byName: string;
  keySet?: boolean;
  key?: string | null;
}
interface Occurrence {
  id: string;
  destination: string;
  source: string;
  start: number;
  end: number;
  enabled?: boolean;
  repeat?: boolean;
}
interface Aired {
  destination: string;
  source: string;
  from: number;
  to: number;
}
interface Plan {
  broadcasts: Broadcast[];
  occurrences: Occurrence[];
  next: Occurrence[];
  aired: Aired[];
}

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const two = (n: number) => String(n).padStart(2, '0');
const hm = (ms: number, tz: string) => {
  const p = parts(ms, tz);
  return `${two(p.h)}:${two(p.m)}`;
};
/** Midnight of the day holding `ms`, in the time zone. */
function midnight(ms: number, tz: string): number {
  const p = parts(ms, tz);
  const t0 = Math.floor(ms / 1000) * 1000 - ((p.h * 60 + p.m) * 60 + p.s) * 1000;
  // A change of hour that day: the hour found again.
  const q = parts(t0, tz);
  return q.h === 0 ? t0 : t0 - (q.h > 12 ? q.h - 24 : q.h) * HOUR;
}
/** "2026-12-08" in the time zone. */
const ymd = (ms: number, tz: string) => {
  const p = parts(ms, tz);
  return `${p.y}-${two(p.mo)}-${two(p.d)}`;
};
/** 1 = Monday … 7 = Sunday, in the time zone. */
const weekday = (ms: number, tz: string) => {
  const p = parts(ms, tz);
  return ((new Date(Date.UTC(p.y, p.mo - 1, p.d)).getUTCDay() + 6) % 7) + 1;
};
const dayLabel = (ms: number, tz: string, o: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(locale(), { timeZone: tz, ...o }).format(ms);
function dayNames(): string[] {
  const f = new Intl.DateTimeFormat(locale(), { weekday: 'short', timeZone: 'UTC' });
  return [1, 2, 3, 4, 5, 6, 7].map((d) => f.format(Date.UTC(2024, 0, d)).replace('.', ''));
}

type View = 'day' | 'week';

export function ControlRoom() {
  const { recorders, user, timezone } = useApp(useShallow((s) => ({ recorders: s.recorders, user: s.auth?.user, timezone: s.timezone })));
  const [dests] = useDestinations();
  const streams = useStreams(1000, true);
  const [view, setView] = useDisplayPref<View>('control.view', 'day');
  const [tab, setTab] = useState<string>('all');
  const [anchor, setAnchor] = useState(() => midnight(serverNow(), timezone));
  const [plan, setPlan] = useState<Plan | null>(null);
  const [sel, setSel] = useState<string | null>(null);
  const [edit, setEdit] = useState<Partial<Broadcast> | null>(null);
  const [now, setNow] = useState(serverNow());
  useEffect(() => {
    const i = setInterval(() => setNow(serverNow()), 1000);
    return () => clearInterval(i);
  }, []);
  const span = view === 'week' ? 7 * DAY : DAY;
  const from = view === 'week' ? anchor - (weekday(anchor, timezone) - 1) * DAY : anchor;
  const to = from + span;
  const load = useCallback(() => {
    api<Plan>('GET', `/api/broadcasts?from=${from}&to=${to}`).then(setPlan, () => {});
  }, [from, to]);
  useEffect(load, [load]);
  useChanged('broadcasts', load);
  useChanged('streams', load);

  const program = can.has(user, 'control.slots.own') || can.has(user, 'control.slots.all');
  const mayEdit = (b: Broadcast) => can.has(user, 'control.slots.all') || (can.has(user, 'control.slots.own') && b.by === user?.id);
  const mayStart = can.has(user, 'stream.run.own') || can.has(user, 'stream.run.all');
  const mayStop = (s: StreamInfo) => can.has(user, 'stream.run.all') || (can.has(user, 'stream.run.own') && s.byId === user?.id);

  const list = (dests ?? []).filter((d) => d.protocol === 'rtmp' || d.protocol === 'rtmps' || d.protocol === 'srt');
  const live = (id: string) => streams.find((s) => s.destination === id && s.state !== 'failed');
  const protos = [...new Set(list.map((d) => d.protocol))];
  const shown = list.filter((d) => tab === 'all' || (tab === 'live' ? !!live(d.id) : d.protocol === tab));
  const current = list.find((d) => d.id === sel) ?? list.find((d) => live(d.id)) ?? list[0];
  const recOf = (id: string) => recorders.find((r) => r.id === id);
  const x = (ms: number) => ((ms - from) / span) * 100;

  const ticks = useMemo(() => {
    if (view === 'week') return Array.from({ length: 7 }, (_, i) => midnight(from + i * DAY + 12 * HOUR, timezone));
    return Array.from({ length: 12 }, (_, i) => from + i * 2 * HOUR);
  }, [view, from, timezone]);

  const go = (n: number) => setAnchor(midnight(anchor + n * (view === 'week' ? 7 : 1) * DAY + 12 * HOUR, timezone));
  const range = view === 'week' ? `${dayLabel(from, timezone, { day: 'numeric', month: 'short' })} – ${dayLabel(to - HOUR, timezone, { day: 'numeric', month: 'short' })}` : dayLabel(from, timezone, { weekday: 'long', day: 'numeric', month: 'long' });

  const start = async (d: Destination, source: string) => {
    let key = '';
    if (d.keyLive && d.protocol !== 'srt') {
      const k = await promptDialog({ title: t('Stream key'), label: t('Stream key of this live') });
      if (!k) return;
      key = k;
    }
    api('POST', '/api/streams', { destination: d.id, source, key }).catch(showError);
  };
  const stop = async (d: Destination) => {
    if (await confirmDialog({ title: t('Stop the live to {name}?', { name: d.name }), confirm: t('Stop'), danger: true })) api('DELETE', `/api/streams/${d.id}`).catch(showError);
  };
  const lane = (d: Destination, e: React.MouseEvent<HTMLDivElement>) => {
    if (!program) return;
    const r = e.currentTarget.getBoundingClientRect();
    const at = from + ((e.clientX - r.left) / r.width) * span;
    const t0 = Math.floor(at / (30 * 60_000)) * 30 * 60_000;
    setEdit({ destination: d.id, date: ymd(t0, timezone), days: [], start: hm(t0, timezone), end: hm(t0 + HOUR, timezone) });
  };

  const counts = { live: list.filter((d) => live(d.id)).length, next: plan?.next.length ?? 0 };
  const cur = current && live(current.id);

  return (
    <div className="rc">
      <nav className="rc-tabs">
        <button type="button" className={tab === 'all' ? 'on' : ''} onClick={() => setTab('all')}>
          {t('All')} <small>{list.length}</small>
        </button>
        {protos.map((p) => (
          <button key={p} type="button" className={tab === p ? 'on' : ''} onClick={() => setTab(p)}>
            {PROTO_LABEL[p]} <small>{list.filter((d) => d.protocol === p).length}</small>
          </button>
        ))}
        <button type="button" className={tab === 'live' ? 'on' : ''} onClick={() => setTab('live')}>
          <span className="sc-rec" /> {t('On air')} <small>{counts.live}</small>
        </button>
      </nav>
      <div className="rc-top">
        <Selected d={current} s={cur} rec={cur ? recOf(cur.source) : undefined} next={plan?.next.find((o) => o.destination === current?.id)} recOf={recOf} now={now} tz={timezone} />
        <div className="rc-right">
          <div className="rc-head">
            <button type="button" className="icon-btn ghost" title={t('Before')} onClick={() => go(-1)}>
              <ChevronLeft size={16} />
            </button>
            <button type="button" className="btn ghost" onClick={() => setAnchor(midnight(serverNow(), timezone))}>
              {t('Now')}
            </button>
            <button type="button" className="icon-btn ghost" title={t('After')} onClick={() => go(1)}>
              <ChevronRight size={16} />
            </button>
            <strong className="rc-range">{range}</strong>
            <span className="spacer" />
            <span className="rc-key">
              <span>
                <i className="sent" />
                {t('Aired')}
              </span>
              <span>
                <i className="slot" />
                {t('Programmed')}
              </span>
            </span>
            <Segmented<View> value={view} onChange={setView} options={[{ value: 'day', label: t('Day') }, { value: 'week', label: t('Week') }]} />
            {program && (
              <button type="button" className="btn primary" onClick={() => setEdit({ destination: current?.id, date: ymd(now, timezone), days: [], start: hm(Math.ceil(now / HOUR) * HOUR, timezone), end: hm(Math.ceil(now / HOUR) * HOUR + HOUR, timezone) })}>
                <Plus size={14} /> {t('Program')}
              </button>
            )}
          </div>
          <div className="rc-kpis">
            <div>
              <b>{counts.live}</b>
              <span>{t('On air')}</span>
            </div>
            <div>
              <b>{counts.next}</b>
              <span>{t('Programmed')}</span>
            </div>
            <div>
              <b>{list.length}</b>
              <span>{t('Destinations')}</span>
            </div>
          </div>
          <div className="rc-next">
            {(plan?.next ?? []).slice(0, 4).map((o) => {
              const d = list.find((x) => x.id === o.destination);
              const b = plan?.broadcasts.find((x) => x.id === o.id);
              return (
                <button type="button" key={`${o.id}-${o.start}`} className="rc-nx" onClick={() => b && mayEdit(b) && setEdit(b)}>
                  <span className="mono">
                    {view === 'week' || o.start - now > DAY ? `${dayLabel(o.start, timezone, { weekday: 'short' })} ` : ''}
                    {hm(o.start, timezone)}–{hm(o.end, timezone)}
                  </span>
                  <b>{d?.name ?? '—'}</b>
                  <span className="rc-nx-src">
                    <RecLogo rec={recOf(o.source)} size="sm" />
                    {recOf(o.source)?.name ?? '—'}
                  </span>
                  <small>{o.repeat ? t('every week') : ''}</small>
                </button>
              );
            })}
          </div>
        </div>
      </div>
      <div className="rc-grid">
        <div className="rc-row axis">
          <div />
          <div className="rc-lane">
            {ticks.map((tk) => (
              <span key={tk} className={`rc-hr ${view === 'week' ? 'day' : ''}`} style={{ left: `${x(tk)}%` }}>
                {view === 'week' ? dayLabel(tk, timezone, { weekday: 'short', day: 'numeric' }) : hm(tk, timezone)}
              </span>
            ))}
            {now >= from && now < to && <span className="rc-now" style={{ left: `${x(now)}%` }} />}
          </div>
        </div>
        {dests && shown.length === 0 && <div className="empty">{t('No destination')}</div>}
        {shown.map((d) => {
          const s = live(d.id);
          const rec = s ? recOf(s.source) : undefined;
          const since = s ? (s.liveSince ?? s.started) : 0;
          return (
            <div key={d.id} className={`rc-row ${current?.id === d.id ? 'sel' : ''}`}>
              <div className="rc-name" onClick={() => setSel(d.id)}>
                <Thumb rec={rec} live={!!s} />
                <div className="rc-info">
                  <div className="rc-dn">
                    <b>{d.name}</b>
                    <ProtoTag p={d.protocol} />
                  </div>
                  <div className="rc-src">{s ? <>{rec?.name ?? s.source} <em>· {t('since {t}', { t: hm(since, timezone) })}</em></> : <em>{t('Off air')}</em>}</div>
                  <div className="rc-acts" onClick={(e) => e.stopPropagation()}>
                    {s ? (
                      mayStop(s) && (
                        <button type="button" className="btn small rc-stop" onClick={() => void stop(d)}>
                          <Square size={11} fill="currentColor" /> {t('Stop')}
                        </button>
                      )
                    ) : (
                      mayStart && (
                        <Dropdown className="rc-pick" value="" placeholder={t('Choose a source')} options={recorders.map((r: Recorder) => ({ value: r.id, label: r.name, icon: <RecLogo rec={r} size="sm" /> }))} onChange={(v) => void start(d, v)} />
                      )
                    )}
                  </div>
                </div>
              </div>
              <div className={`rc-lane ${program ? 'edit' : ''}`} onClick={(e) => lane(d, e)}>
                {now > from && <span className="rc-past" style={{ width: `${Math.min(100, x(now))}%` }} />}
                {ticks.map((tk) => (
                  <span key={tk} className="rc-line" style={{ left: `${x(tk)}%` }} />
                ))}
                {(plan?.aired ?? [])
                  .filter((a) => a.destination === d.id)
                  .map((a) => (
                    <Block key={`a${a.from}`} cls="sent" a={a.from} b={a.to} x={x} rec={recOf(a.source)} />
                  ))}
                {s && since < to && (
                  <>
                    <Block cls="live" a={since} b={Math.min(now, to)} x={x} />
                    {now < to && (
                      <span className="rc-cont" style={{ left: `${Math.max(0, x(now))}%` }}>
                        <span className="sc-rec" />
                        <RecLogo rec={rec} size="sm" />
                        {rec?.name ?? s.source}
                      </span>
                    )}
                  </>
                )}
                {(plan?.occurrences ?? [])
                  .filter((o) => o.destination === d.id)
                  .map((o) => {
                    const b = plan?.broadcasts.find((x) => x.id === o.id);
                    return (
                      <Block
                        key={`o${o.id}${o.start}`}
                        cls={`slot ${b?.date ? '' : 'repeat'} ${o.end < now ? 'past' : ''} ${o.enabled === false ? 'paused' : ''}`}
                        a={o.start}
                        b={o.end}
                        x={x}
                        rec={recOf(o.source)}
                        title={`${hm(o.start, timezone)}–${hm(o.end, timezone)} · ${recOf(o.source)?.name ?? ''}`}
                        onClick={b && mayEdit(b) ? () => setEdit(b) : undefined}
                      />
                    );
                  })}
                {now >= from && now < to && <span className="rc-now" style={{ left: `${x(now)}%` }} />}
              </div>
            </div>
          );
        })}
      </div>
      {edit && createPortal(<Editor init={edit} dests={list} sources={recorders} tz={timezone} now={now} onClose={() => setEdit(null)} />, document.body)}
    </div>
  );
}

/** A block of a lane: from a to b. */
function Block({ cls, a, b, x, rec, title, onClick }: { cls: string; a: number; b: number; x: (ms: number) => number; rec?: Recorder; title?: string; onClick?: () => void }) {
  const l = Math.max(0, x(a));
  const r = Math.min(100, x(b));
  if (r <= 0 || l >= 100) return null;
  return (
    <span
      className={`rc-blk ${cls} ${onClick ? 'click' : ''}`}
      style={{ left: `${l}%`, width: `${r - l}%` }}
      title={title ?? rec?.name}
      onClick={(e) => {
        e.stopPropagation();
        onClick?.();
      }}
    >
      {rec && (
        <>
          <RecLogo rec={rec} size="sm" />
          <span>{rec.name}</span>
        </>
      )}
    </span>
  );
}

/** The picture of what a destination sends now. */
function Thumb({ rec, live }: { rec?: Recorder; live: boolean }) {
  const pic = usePicture(live ? rec : undefined, live, 10_000);
  return (
    <div className="rc-th">
      {pic.src ? <img src={pic.src} alt="" loading="lazy" onError={pic.onError} /> : <span className="rc-off">—</span>}
      {live && <Flag>LIVE</Flag>}
    </div>
  );
}

/** The destination chosen: what it sends, in large, and what comes next. */
function Selected({ d, s, rec, next, recOf, now, tz }: { d?: Destination; s?: StreamInfo; rec?: Recorder; next?: Occurrence; recOf: (id: string) => Recorder | undefined; now: number; tz: string }) {
  const pic = usePicture(s ? rec : undefined, !!s, 2000);
  if (!d) return <div className="rc-sel" />;
  return (
    <div className="rc-sel">
      <div className="rc-sel-pic">
        {pic.src ? <img src={pic.src} alt="" onError={pic.onError} /> : <span className="rc-off">{s ? '' : t('Off air')}</span>}
        {s && (
          <span className="rc-sel-live mono">
            <span className="sc-rec" /> LIVE {s.liveSince ? clockOf(now - s.liveSince) : ''}
          </span>
        )}
      </div>
      <div className="rc-sel-name">
        <b>{d.name}</b>
        <ProtoTag p={d.protocol} />
      </div>
      <div className="rc-kv">
        <span>{t('Source')}</span>
        <b>{s ? (rec?.name ?? s.source) : '—'}</b>
        <span>{t('Next')}</span>
        <span>{next ? `${hm(next.start, tz)}–${hm(next.end, tz)} · ${recOf(next.source)?.name ?? ''}` : '—'}</span>
      </div>
    </div>
  );
}

/** Programming a broadcast: the destination, the source, once or every week, from a time to a time. */
function Editor({ init, dests, sources, tz, now, onClose }: { init: Partial<Broadcast>; dests: Destination[]; sources: Recorder[]; tz: string; now: number; onClose: () => void }) {
  const [b, setB] = useState<Partial<Broadcast>>({ enabled: true, ...init, key: init.keySet ? '••••••••' : '', source: init.source ?? sources[0]?.id ?? '', destination: init.destination ?? dests[0]?.id ?? '' });
  const [busy, setBusy] = useState(false);
  const set = (p: Partial<Broadcast>) => setB((x) => ({ ...x, ...p }));
  const weekly = !b.date;
  const names = dayNames();
  const dest = dests.find((d) => d.id === b.destination);
  const coming = useMemo(() => {
    const out: string[] = [];
    const t0 = midnight(now, tz);
    for (let i = 0; i < 21 && out.length < 4; i++) {
      const day = t0 + i * DAY + 12 * HOUR;
      if (weekly ? b.days?.includes(weekday(day, tz)) : ymd(day, tz) === b.date) out.push(`${dayLabel(day, tz, { weekday: 'short', day: 'numeric' })} · ${b.start}–${b.end}`);
    }
    return out;
  }, [b.days, b.date, b.start, b.end, weekly, now, tz]);
  const save = async () => {
    setBusy(true);
    try {
      const body = { ...b, key: b.key === '••••••••' ? '' : b.key };
      if (b.id) await api('PUT', `/api/broadcasts/${b.id}`, body);
      else await api('POST', '/api/broadcasts', body);
      onClose();
    } catch (e) {
      showError(e);
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!b.id || !(await confirmDialog({ title: t('Delete this broadcast?'), confirm: t('Delete'), danger: true }))) return;
    api('DELETE', `/api/broadcasts/${b.id}`).then(onClose, showError);
  };
  return (
    <div className="modal-back" onPointerDown={onClose}>
      <form
        className="modal rc-modal"
        onPointerDown={(e) => e.stopPropagation()}
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <header>
          <CalendarClock size={16} />
          <h2>{b.id ? t('Broadcast') : t('Program a broadcast')}</h2>
          <button type="button" className="icon-btn ghost" title={t('Close')} onClick={onClose}>
            <X size={16} />
          </button>
        </header>
        <div className="set-grid two">
          <Field label={t('Destination')} group>
            <Dropdown value={b.destination ?? ''} options={dests.map((d) => ({ value: d.id, label: d.name, note: PROTO_LABEL[d.protocol] }))} onChange={(v) => set({ destination: v })} />
          </Field>
          <Field label={t('Source')} group>
            <Dropdown value={b.source ?? ''} options={sources.map((r) => ({ value: r.id, label: r.name, icon: <RecLogo rec={r} size="sm" /> }))} onChange={(v) => set({ source: v })} />
          </Field>
        </div>
        <Segmented<'once' | 'weekly'>
          value={weekly ? 'weekly' : 'once'}
          onChange={(v) => set(v === 'weekly' ? { date: '', days: b.days?.length ? b.days : [weekday(now, tz)] } : { date: ymd(now, tz), days: [] })}
          options={[
            { value: 'once', label: t('Once') },
            { value: 'weekly', label: t('Every week') },
          ]}
        />
        <div className="set-grid three">
          {weekly ? (
            <Field label={t('Days')} group>
              <div className="sc-days">
                {names.map((n, i) => {
                  const d = i + 1;
                  const on = !!b.days?.includes(d);
                  return (
                    <button key={d} type="button" className={`btn small ${on ? 'on' : ''}`} onClick={() => set({ days: on ? b.days!.filter((x) => x !== d) : [...(b.days ?? []), d].sort() })}>
                      {n}
                    </button>
                  );
                })}
              </div>
            </Field>
          ) : (
            <Field label={t('Date')}>
              <input type="date" value={b.date ?? ''} onChange={(e) => set({ date: e.target.value })} />
            </Field>
          )}
          <Field label={t('From')}>
            <input type="time" value={b.start ?? ''} onChange={(e) => set({ start: e.target.value })} />
          </Field>
          <Field label={t('To')}>
            <input type="time" value={b.end ?? ''} onChange={(e) => set({ end: e.target.value })} />
          </Field>
        </div>
        {dest?.keyLive && dest.protocol !== 'srt' && (
          <Field label={t('Stream key')}>
            <input type="password" autoComplete="off" value={b.key ?? ''} onChange={(e) => set({ key: e.target.value })} />
          </Field>
        )}
        {coming.length > 0 && (
          <div className="sc-coming">
            {coming.map((c) => (
              <span key={c}>{c}</span>
            ))}
          </div>
        )}
        <footer>
          {b.id && (
            <button type="button" className="btn ghost danger-text" onClick={() => void remove()}>
              {t('Delete')}
            </button>
          )}
          <span className="spacer" />
          <button type="button" className="btn" onClick={onClose}>
            {t('Cancel')}
          </button>
          <button type="submit" className="btn primary" disabled={busy || !b.destination || !b.source || !b.start || !b.end || (weekly ? !b.days?.length : !b.date)}>
            {b.id ? t('Save') : t('Program')}
          </button>
        </footer>
      </form>
    </div>
  );
}

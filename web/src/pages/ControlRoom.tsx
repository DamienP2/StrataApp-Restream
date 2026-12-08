/*
 * Control Room: the destinations, one line each, with what each sends now, and their broadcasts
 * over 6 h, 12 h, a day or a week: what they sent, what they send, what is programmed. A broadcast
 * is programmed on a destination with a source, once or on days of the week (in the server's time
 * zone): it starts by itself and stops at its end. As LiveCut's Control Room.
 */
import { Flag, Kpi } from '@strata/ui';
import { CalendarClock, ChevronLeft, ChevronRight, EyeOff, Plus, Radio, Repeat, Square, Trash2, Tv, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useShallow } from 'zustand/react/shallow';
import { useDisplayPref } from '../displayPrefs';
import { locale, t, tc } from '../i18n';
import { navigate } from '../router';
import { api, can, serverNow, useApp, useChanged } from '../store';
import { clockOf, mbps, useDestinations, useStreams, type Destination, type StreamInfo } from '../streams';
import { clock, day, parts, scanFormat } from '../tc';
import type { Programme, Recorder } from '../types';
import { Field, Switch } from '../settings/ui';
import { openContextMenu } from '../ui/ContextMenu';
import { Dropdown } from '../ui/Dropdown';
import { ProtoTag, PROTO_LABEL } from '../ui/destination';
import { Segmented } from '../ui/fields';
import { confirmDialog } from '../ui/dialogs';
import { RecLogo } from '../ui/RecLogo';
import { showError } from '../ui/serverError';
import { usePicture } from '../ui/SourceGroups';

interface Broadcast {
  id: string;
  destination: string;
  source: string;
  name: string;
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
  name?: string;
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
const dayLabel = (ms: number, tz: string, o: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(locale(), { timeZone: tz, ...o }).format(ms).replace('.', '');
function dayNames(): string[] {
  const f = new Intl.DateTimeFormat(locale(), { weekday: 'short', timeZone: 'UTC' });
  return [1, 2, 3, 4, 5, 6, 7].map((d) => f.format(Date.UTC(2024, 0, d)).replace('.', ''));
}
/** "2 h 40", "35 min". */
const length = (ms: number) => {
  const m = Math.round(ms / 60_000);
  return m >= 60 ? `${Math.floor(m / 60)} h ${two(m % 60)}` : `${m} min`;
};

type View = '6h' | '12h' | 'day' | 'week';
const SPANS: Record<View, number> = { '6h': 6 * HOUR, '12h': 12 * HOUR, day: DAY, week: 7 * DAY };
/** Where a view starts around `ms`: an hour before (6 h), two (12 h), on the hour; else at midnight. */
function anchorFor(v: View, ms: number, tz: string): number {
  if (v === 'day' || v === 'week') return midnight(ms, tz);
  const back = v === '6h' ? HOUR : 2 * HOUR;
  return Math.floor((ms - back) / HOUR) * HOUR;
}

export function ControlRoom() {
  const { recorders, user, timezone, toast } = useApp(useShallow((s) => ({ recorders: s.recorders, user: s.auth?.user, timezone: s.timezone, toast: s.toast })));
  const [dests] = useDestinations();
  const streams = useStreams(1000, true);
  const [rawView, setView] = useDisplayPref<View>('control.view', '6h');
  const view: View = rawView in SPANS ? rawView : '6h';
  const [tab, setTab] = useDisplayPref<string>('control.tab', 'all');
  const [hidden, setHidden] = useDisplayPref<string[]>('control.hidden', []);
  const [selId, setSel] = useDisplayPref<string>('control.sel', '');
  const [anchor, setAnchor] = useState(() => anchorFor(view, serverNow(), timezone));
  const [plan, setPlan] = useState<Plan | null>(null);
  const [edit, setEdit] = useState<Partial<Broadcast> | null>(null);
  const [now, setNow] = useState(serverNow());
  useEffect(() => {
    const i = setInterval(() => setNow(serverNow()), 1000);
    return () => clearInterval(i);
  }, []);
  const span = SPANS[view];
  const hourly = view !== 'week';
  const from = anchor;
  const to = anchor + span;
  // Today too (what was sent today, the figures).
  const today = midnight(now, timezone);
  const lf = Math.min(from, today);
  const lt = Math.max(to, today + DAY);
  const load = useCallback(() => {
    api<Plan>('GET', `/api/broadcasts?from=${lf}&to=${lt}`).then(setPlan, () => {});
  }, [lf, lt]);
  useEffect(load, [load]);
  useChanged('broadcasts', load);
  useChanged('streams', load);

  const program = can.has(user, 'control.slots.own') || can.has(user, 'control.slots.all');
  const mayEdit = (b: Broadcast) => can.has(user, 'control.slots.all') || (can.has(user, 'control.slots.own') && b.by === user?.id);
  const mayStop = (s: StreamInfo) => can.has(user, 'stream.run.all') || (can.has(user, 'stream.run.own') && s.byId === user?.id);

  const all = (dests ?? []).filter((d) => d.protocol === 'rtmp' || d.protocol === 'rtmps' || d.protocol === 'srt');
  const list = all.filter((d) => !hidden.includes(d.id));
  const live = (id: string) => streams.find((s) => s.destination === id && s.state !== 'failed');
  const protos = [...new Set(list.map((d) => d.protocol))];
  const onAir = list.filter((d) => live(d.id));
  const shown = tab === 'live' ? onAir : tab === 'all' || !protos.includes(tab as Destination['protocol']) ? list : list.filter((d) => d.protocol === tab);
  const current = list.find((d) => d.id === selId) ?? shown[0] ?? list[0];
  const recOf = (id: string) => recorders.find((r) => r.id === id);
  const x = (ms: number) => ((ms - from) / span) * 100;

  // Midnights in view; the lines (every 30 min on 6 h, every hour on 12 h and a day; 6 h, 12 h, 18 h on a week).
  const days: number[] = [];
  for (let d = midnight(from, timezone); d < to; d = midnight(d + DAY + HOUR, timezone)) if (d >= from) days.push(d);
  const weekDays = view === 'week' ? Array.from({ length: 7 }, (_, i) => midnight(from + i * DAY + DAY / 2, timezone)) : [];
  const every = view === '6h' ? HOUR / 2 : HOUR;
  const ticks = hourly ? Array.from({ length: Math.round(span / every) }, (_, i) => from + i * every) : weekDays.flatMap((d) => [6, 12, 18].map((h) => d + h * HOUR));
  const label =
    view === 'day'
      ? day(from, timezone, locale())
      : hourly
        ? `${day(from, timezone, locale())} ${hm(from, timezone)} → ${ymd(to - 1, timezone) === ymd(from, timezone) ? '' : `${day(to - 1, timezone, locale())} `}${hm(to, timezone)}`
        : `${day(from, timezone, locale())} → ${day(to - DAY / 2, timezone, locale())}`;
  const go = (dir: number) => setAnchor((a) => (hourly && view !== 'day' ? a + dir * span : midnight(a + dir * span + DAY / 2, timezone)));
  const pick = (v: View) => {
    setAnchor(anchorFor(v, now >= from && now < to ? now : from + span / 2, timezone));
    setView(v);
  };

  // A drag on a lane: the new broadcast's times (5 min steps; 15 on a week).
  const [sel, setDrag] = useState<{ dest: string; a: number; b: number } | null>(null);
  const drag = useRef<{ dest: string; x0: number; a: number; lane: DOMRect } | null>(null);
  const snap = (ms: number, step: number) => Math.round(ms / step) * step;
  const at = (clientX: number, r: DOMRect) => from + Math.min(1, Math.max(0, (clientX - r.left) / r.width)) * span;
  const step = hourly ? 5 * 60_000 : 15 * 60_000;
  const open = (dest: string | undefined, a: number, b: number) => setEdit({ destination: dest, date: ymd(a, timezone), days: [], start: hm(a, timezone), end: hm(b, timezone) });
  const fresh = (dest?: string) => {
    const a = Math.ceil(now / HOUR) * HOUR;
    open(dest, a, a + HOUR);
  };

  const stop = async (d: Destination) => {
    if (await confirmDialog({ title: t('Stop the live to {name}?', { name: d.name }), confirm: t('Stop'), danger: true })) api('DELETE', `/api/streams/${d.id}`).catch(showError);
  };
  const hide = (d: Destination) => {
    setHidden((h) => [...h.filter((x) => x !== d.id), d.id]);
    toast(t('“{name}” is no longer in the Control Room', { name: d.name }));
  };
  const menu = (e: React.MouseEvent, d: Destination) => {
    const s = live(d.id);
    openContextMenu(e, [
      { note: d.name },
      ...(program ? [{ label: t('Program a broadcast…'), icon: <CalendarClock size={14} />, onClick: () => fresh(d.id) }] : []),
      { label: t('Open in Streamer'), icon: <Radio size={14} />, onClick: () => void navigate(s ? `/streamer/${s.source}` : '/streamer') },
      ...(s && mayStop(s) ? [{ label: t('Stop the live'), icon: <Square size={12} />, danger: true, onClick: () => void stop(d) }] : []),
      'sep',
      { label: t('Take out of the Control Room'), icon: <EyeOff size={14} />, onClick: () => hide(d) },
    ]);
  };
  const addMenu = (e: React.MouseEvent) => {
    const back = all.filter((d) => hidden.includes(d.id));
    openContextMenu(e, back.length ? back.map((d) => ({ label: d.name, side: PROTO_LABEL[d.protocol], onClick: () => setHidden((h) => h.filter((x) => x !== d.id)) })) : [{ note: t('Every destination is here') }]);
  };

  // The figures: on air, programmed to come (in view), sent today by the chosen one, the next broadcast.
  const coming = (plan?.occurrences ?? []).filter((o) => o.enabled !== false && o.start > now && o.start < to && list.some((d) => d.id === o.destination)).length;
  const cur = current ? live(current.id) : undefined;
  const sent = current
    ? (plan?.aired ?? []).filter((a) => a.destination === current.id).reduce((n, a) => n + Math.max(0, Math.min(a.to, now) - Math.max(a.from, today)), 0) +
      (cur ? Math.max(0, now - Math.max(cur.liveSince ?? cur.started, today)) : 0)
    : 0;
  const nextAll = (plan?.next ?? []).filter((o) => o.start > now && list.some((d) => d.id === o.destination)).sort((a, b) => a.start - b.start)[0];
  const whenOf = (ms: number) => (midnight(ms, timezone) === today ? hm(ms, timezone) : `${dayLabel(ms, timezone, { weekday: 'short' })} ${hm(ms, timezone)}`);

  return (
    <div className="rc">
      <div className="rc-body">
        <div className="rc-top">
          <Selected d={current} s={cur} rec={cur ? recOf(cur.source) : undefined} next={plan?.next.find((o) => o.destination === current?.id && o.start > now)} recOf={recOf} now={now} tz={timezone} whenOf={whenOf} />
          <div className="rc-right">
            <div className="rc-head">
              <button type="button" className="icon-btn ghost" title={t('Before')} onClick={() => go(-1)}>
                <ChevronLeft size={16} />
              </button>
              <button type="button" className="btn ghost" onClick={() => setAnchor(anchorFor(view, serverNow(), timezone))}>
                {t('Now')}
              </button>
              <button type="button" className="icon-btn ghost" title={t('After')} onClick={() => go(1)}>
                <ChevronRight size={16} />
              </button>
              <strong className="rc-range">{label}</strong>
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
              <Segmented<View>
                value={view}
                onChange={pick}
                options={[
                  { value: '6h', label: '6 h' },
                  { value: '12h', label: '12 h' },
                  { value: 'day', label: t('Day') },
                  { value: 'week', label: t('Week') },
                ]}
              />
              {program && (
                <button type="button" className="btn primary" onClick={() => fresh(current?.id)}>
                  <Plus size={14} /> {t('Program')}
                </button>
              )}
            </div>
            <div className="rc-kpis">
              <Kpi label={t('On air')} value={onAir.length} tone={onAir.length ? 'live' : undefined} />
              <Kpi label={t('Broadcasts to come')} value={coming} />
              <Kpi label={current ? t('Aired · {name}', { name: current.name }) : t('Aired')} value={length(sent)} unit={t('today')} />
              <Kpi label={tc('broadcast', 'Next')} value={nextAll ? whenOf(nextAll.start) : '—'} unit={nextAll ? list.find((d) => d.id === nextAll.destination)?.name : undefined} />
            </div>
            <div className="rc-lane rc-axis">
              {view === 'week'
                ? weekDays.map((d) => (
                    <span key={d} className={`rc-day ${today === d ? 'today' : ''}`} style={{ left: `${x(d)}%`, width: `${(DAY / span) * 100}%` }}>
                      {day(d, timezone, locale())}
                    </span>
                  ))
                : ticks
                    .filter((tk) => hm(tk, timezone).endsWith(':00'))
                    .map((tk) => (
                      <span key={tk} className={`rc-hr ${days.includes(tk) && tk > from ? 'midnight' : ''}`} style={{ left: `${x(tk)}%` }}>
                        {days.includes(tk) && tk > from ? day(tk, timezone, locale()) : view === '6h' ? hm(tk, timezone) : hm(tk, timezone).slice(0, 2)}
                      </span>
                    ))}
              {now >= from && now < to && <span className="rc-now" style={{ left: `${x(now)}%` }} />}
            </div>
          </div>
        </div>
        <div className="rc-grid">
          {dests && shown.length === 0 && <div className="empty">{t('No destination')}</div>}
          {shown.map((d) => {
            const s = live(d.id);
            const rec = s ? recOf(s.source) : undefined;
            const since = s ? (s.liveSince ?? s.started) : 0;
            const mine = (plan?.occurrences ?? []).filter((o) => o.destination === d.id);
            // The live goes on until the next broadcast programmed on it (or the end of the view).
            const until = Math.min(to, ...mine.filter((o) => o.enabled !== false && o.start > now).map((o) => o.start));
            return (
              <div key={d.id} className="rc-row">
                <div className={`rc-name ${current?.id === d.id ? 'sel' : ''}`} onClick={() => setSel(d.id)} onContextMenu={(e) => menu(e, d)}>
                  <Thumb rec={rec} live={!!s} />
                  <div className="rc-info">
                    <div className="rc-dn">
                      <b title={d.name}>{d.name}</b>
                      <ProtoTag p={d.protocol} />
                    </div>
                    <div className="rc-src">{s ? (rec?.name ?? s.source) : t('Off air')}</div>
                  </div>
                  {s ? <Flag tone="live">LIVE</Flag> : <span className="rc-pill">OFF</span>}
                </div>
                <div
                  className={`rc-lane ${program ? 'edit' : ''}`}
                  onPointerDown={(e) => {
                    if (!program || e.button !== 0 || (e.target as HTMLElement).closest('.rc-blk.click')) return;
                    const lane = e.currentTarget.getBoundingClientRect();
                    e.currentTarget.setPointerCapture(e.pointerId);
                    const a = snap(at(e.clientX, lane), step);
                    drag.current = { dest: d.id, x0: e.clientX, a, lane };
                    setDrag({ dest: d.id, a, b: a });
                  }}
                  onPointerMove={(e) => {
                    const g = drag.current;
                    if (!g) return;
                    const b = snap(at(e.clientX, g.lane), step);
                    setDrag({ dest: g.dest, a: Math.min(g.a, b), b: Math.max(g.a, b) });
                  }}
                  onPointerUp={(e) => {
                    const g = drag.current;
                    drag.current = null;
                    setDrag(null);
                    if (!g) return;
                    const b = snap(at(e.clientX, g.lane), step);
                    // A click: an hour from there (on the quarter); a drag: what was drawn.
                    if (Math.abs(e.clientX - g.x0) < 5 || b === g.a) {
                      const a = snap(at(g.x0, g.lane) - 7.5 * 60_000, 15 * 60_000);
                      open(g.dest, a, a + HOUR);
                    } else open(g.dest, Math.min(g.a, b), Math.max(g.a, b));
                  }}
                  onPointerCancel={() => {
                    drag.current = null;
                    setDrag(null);
                  }}
                >
                  {now > from && <span className="rc-past" style={{ width: `${Math.min(100, x(now))}%` }} />}
                  {days.map((m) => (
                    <span key={`m${m}`} className="rc-line day" style={{ left: `${x(m)}%` }} />
                  ))}
                  {ticks.map((tk) => (
                    <span key={tk} className={`rc-line ${view === '6h' && hm(tk, timezone).endsWith(':00') ? 'h' : ''}`} style={{ left: `${x(tk)}%` }} />
                  ))}
                  {(plan?.aired ?? [])
                    .filter((a) => a.destination === d.id)
                    .map((a) => (
                      <Block key={`a${a.from}`} cls="sent" a={a.from} b={a.to} x={x} title={recOf(a.source)?.name ?? a.source} sub={`${hm(a.from, timezone)}–${hm(a.to, timezone)}`} />
                    ))}
                  {s && since < to && now > from && (
                    <>
                      <Block cls="live" a={since} b={now} x={x} dot title={rec?.name ?? s.source} sub={t('since {t}', { t: hm(since, timezone) })} />
                      {now < until && <span className="rc-cont" style={{ left: `${Math.max(0, x(now))}%`, width: `${Math.min(100, x(until)) - Math.max(0, x(now))}%` }} />}
                    </>
                  )}
                  {mine.map((o) => {
                    const b = plan?.broadcasts.find((x) => x.id === o.id);
                    const src = recOf(o.source)?.name ?? o.source;
                    const paused = o.enabled === false;
                    return (
                      <Block
                        key={`o${o.id}${o.start}`}
                        cls={`slot ${o.end < now ? 'past' : ''} ${paused ? 'paused' : ''}`}
                        a={o.start}
                        b={o.end}
                        x={x}
                        repeat={!!b && !b.date}
                        title={o.name || src}
                        sub={paused ? t('paused') : o.name ? src : `${hm(o.start, timezone)}–${hm(o.end, timezone)}`}
                        tip={`${o.name ? `${o.name}\n` : ''}${src}\n${day(o.start, timezone, locale())} ${hm(o.start, timezone)}–${hm(o.end, timezone)}`}
                        onClick={b && mayEdit(b) ? () => setEdit(b) : undefined}
                      />
                    );
                  })}
                  {sel && sel.dest === d.id && sel.b > sel.a && (
                    <span className="rc-drag" style={{ left: `${x(sel.a)}%`, width: `${x(sel.b) - x(sel.a)}%` }}>
                      {hm(sel.a, timezone)} → {hm(sel.b, timezone)}
                    </span>
                  )}
                  {now >= from && now < to && <span className="rc-now" style={{ left: `${x(now)}%` }} />}
                </div>
              </div>
            );
          })}
        </div>
      </div>
      <nav className="rc-tabs" aria-label={t('Destinations')}>
        <button type="button" className={tab !== 'live' && shown === list ? 'on' : ''} onClick={() => setTab('all')}>
          {t('All destinations')} <small>{list.length}</small>
        </button>
        {protos.map((p) => (
          <button key={p} type="button" className={tab === p && shown !== list ? 'on' : ''} onClick={() => setTab(p)}>
            {PROTO_LABEL[p]} <small>{list.filter((d) => d.protocol === p).length}</small>
          </button>
        ))}
        <button type="button" className={tab === 'live' ? 'on' : ''} onClick={() => setTab('live')}>
          <span className="sc-rec" /> {t('On air')} <small>{onAir.length}</small>
        </button>
        <button type="button" className="rc-add" aria-label={t('Bring back a destination')} data-tip={t('Bring back a destination')} onClick={addMenu}>
          <Plus size={16} />
        </button>
      </nav>
      {edit && createPortal(<Editor init={edit} dests={list} sources={recorders} tz={timezone} now={now} mayDelete={!!edit.id && mayEdit(edit as Broadcast)} onClose={() => setEdit(null)} />, document.body)}
    </div>
  );
}

/** A block of a lane, from a to b: its name, a line under it. */
function Block({ cls, a, b, x, title, sub, tip, dot, repeat, onClick }: { cls: string; a: number; b: number; x: (ms: number) => number; title: string; sub?: string; tip?: string; dot?: boolean; repeat?: boolean; onClick?: () => void }) {
  const l = Math.max(0, x(a));
  const r = Math.min(100, x(b));
  if (r <= 0 || l >= 100) return null;
  return (
    <span className={`rc-blk ${cls} ${onClick ? 'click' : ''}`} style={{ left: `${l}%`, width: `${Math.max(0.3, r - l)}%` }} title={tip ?? title} onClick={onClick}>
      <b>
        {dot && <span className="sc-rec" />}
        <span>{title}</span>
        {repeat && <Repeat size={10} />}
      </b>
      {sub && <small>{sub}</small>}
    </span>
  );
}

/** The picture of what a destination sends now. */
function Thumb({ rec, live }: { rec?: Recorder; live: boolean }) {
  const pic = usePicture(live ? rec : undefined, live, 10_000);
  return <div className="rc-th">{pic.src ? <img src={pic.src} alt="" loading="lazy" onError={pic.onError} /> : <span className="rc-off" />}</div>;
}

/** The destination chosen: what it sends, in large, and what comes next. */
function Selected({ d, s, rec, next, recOf, now, tz, whenOf }: { d?: Destination; s?: StreamInfo; rec?: Recorder; next?: Occurrence; recOf: (id: string) => Recorder | undefined; now: number; tz: string; whenOf: (ms: number) => string }) {
  const pic = usePicture(s ? rec : undefined, !!s, 2000);
  const media = useApp((x) => (rec ? x.status[rec.id]?.media : undefined));
  if (!d) return <div className="rc-sel" />;
  const fmt = s ? [scanFormat(media), s.kbps ? mbps(s.kbps, locale()) : ''].filter(Boolean).join(' · ') : '';
  const since = s ? (s.liveSince ?? s.started) : 0;
  return (
    <div className="rc-sel">
      <div className="rc-sel-pic">
        {pic.src ? <img src={pic.src} alt="" onError={pic.onError} /> : <span className="rc-off">{s ? '' : 'OFF'}</span>}
        {s && (
          <span className="rc-sel-live mono">
            <span className="sc-rec" /> LIVE {s.liveSince ? clockOf(now - s.liveSince) : ''}
          </span>
        )}
        <span className="rc-sel-tc mono">{clock(now, tz)}</span>
      </div>
      <div className="rc-sel-name">
        <b title={d.name}>{d.name}</b>
        {fmt ? <span className="mono">{fmt}</span> : <ProtoTag p={d.protocol} />}
      </div>
      <div className="rc-sel-line">{s ? `${rec?.name ?? s.source} · ${t('since {t}', { t: hm(since, tz) })}` : t('Off air')}</div>
      {next && <div className="rc-sel-line">{t('Next: {name} at {at}', { name: next.name || recOf(next.source)?.name || next.source, at: whenOf(next.start) })}</div>}
    </div>
  );
}

/** Programming a broadcast: the destination, its name, the source, once or every week, from a time to a time. */
function Editor({ init, dests, sources, tz, now, mayDelete, onClose }: { init: Partial<Broadcast>; dests: Destination[]; sources: Recorder[]; tz: string; now: number; mayDelete: boolean; onClose: () => void }) {
  const [b, setB] = useState<Partial<Broadcast>>({ enabled: true, name: '', ...init, key: init.keySet ? '••••••••' : '', source: init.source ?? sources[0]?.id ?? '', destination: init.destination ?? dests[0]?.id ?? '' });
  const [busy, setBusy] = useState(false);
  const set = (p: Partial<Broadcast>) => setB((x) => ({ ...x, ...p }));
  const weekly = !b.date;
  const names = useMemo(dayNames, []);
  const dest = dests.find((d) => d.id === b.destination);
  const keyed = !!dest?.keyLive && dest.protocol !== 'srt';
  const coming = useMemo(() => {
    const out: string[] = [];
    const t0 = midnight(now, tz);
    for (let i = 0; i < 21 && out.length < 6; i++) {
      const d = t0 + i * DAY + 12 * HOUR;
      // Today: once its start has passed, the next ones.
      if (i === 0 && (b.start ?? '') <= hm(now, tz)) continue;
      if (weekly ? b.days?.includes(weekday(d, tz)) : ymd(d, tz) === b.date) out.push(`${dayLabel(d, tz, { weekday: 'short', day: 'numeric' })} · ${b.start}`);
    }
    return out;
  }, [b.days, b.date, b.start, weekly, now, tz]);
  // The source's guide: its coming programmes, to program one in a click.
  const [guide, setGuide] = useState<Programme[]>([]);
  useEffect(() => {
    if (!b.source) return setGuide([]);
    const n = serverNow();
    api<{ events: Programme[] }>('GET', `/api/recorders/${b.source}/epg?from=${Math.round(n)}&to=${Math.round(n + 48 * HOUR)}`).then(
      (g) => setGuide(g.events.slice(0, 30)),
      () => setGuide([]),
    );
  }, [b.source]);
  const fromGuide = (g: Programme) => set({ name: g.name, date: ymd(g.start, tz), days: [], start: hm(g.start, tz), end: hm(g.end, tz) });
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
        className="modal wide rc-modal"
        onPointerDown={(e) => e.stopPropagation()}
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <header>
          <h2>{b.id ? t('Broadcast') : t('New broadcast')}</h2>
          <button type="button" className="icon-btn ghost" title={t('Close')} onClick={onClose}>
            <X size={16} />
          </button>
        </header>
        <div className="set-grid two">
          <Field label={t('Destination')} group>
            <Dropdown value={b.destination ?? ''} options={dests.map((d) => ({ value: d.id, label: d.name, note: PROTO_LABEL[d.protocol] }))} onChange={(v) => set({ destination: v })} />
          </Field>
          <Field label={t('Name')}>
            <input value={b.name ?? ''} placeholder={t('Optional')} maxLength={120} onChange={(e) => set({ name: e.target.value })} />
          </Field>
          <Field label={t('Source')} group className={keyed ? '' : 'span2'}>
            <Dropdown value={b.source ?? ''} options={sources.map((r) => ({ value: r.id, label: r.name, icon: <RecLogo rec={r} size="sm" /> }))} onChange={(v) => set({ source: v })} />
          </Field>
          {keyed && (
            <Field label={t('Stream key')}>
              <input type="password" autoComplete="off" value={b.key ?? ''} onChange={(e) => set({ key: e.target.value })} />
            </Field>
          )}
          <Field label={t('Repeat')} group>
            <Segmented<'once' | 'weekly'>
              value={weekly ? 'weekly' : 'once'}
              onChange={(v) => set(v === 'weekly' ? { date: '', days: b.days?.length ? b.days : [weekday(now, tz)] } : { date: ymd(now, tz), days: [] })}
              options={[
                { value: 'once', label: t('Once') },
                { value: 'weekly', label: t('Every week') },
              ]}
            />
          </Field>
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
          <Field label={t('Start')}>
            <input type="time" value={b.start ?? ''} onChange={(e) => set({ start: e.target.value })} />
          </Field>
          <Field label={t('End')} hint={b.start && b.end && b.end < b.start ? t('The next day') : undefined}>
            <input type="time" value={b.end ?? ''} onChange={(e) => set({ end: e.target.value })} />
          </Field>
          {guide.length > 0 && (
            <Field label={t('From the programme guide')} group className="span2">
              <div className="sc-guide-list">
                {guide.map((g) => (
                  <button key={`${g.id}-${g.start}`} type="button" className="sc-guide-item" onClick={() => fromGuide(g)} title={g.text}>
                    <Tv size={12} />
                    <span className="sc-guide-time">
                      {day(g.start, tz, locale())} {hm(g.start, tz)}–{hm(g.end, tz)}
                    </span>
                    <span className="sc-guide-name">{g.name}</span>
                  </button>
                ))}
              </div>
            </Field>
          )}
          {coming.length > 0 && (
            <Field label={t('Coming broadcasts')} group className="span2">
              <div className="sc-coming">
                {coming.map((c) => (
                  <span key={c}>{c}</span>
                ))}
              </div>
            </Field>
          )}
          <span className="set-hint span2">{t('Hours in the server’s time zone ({tz}).', { tz })}</span>
        </div>
        <footer>
          {mayDelete && (
            <button type="button" className="btn ghost danger-text" onClick={() => void remove()}>
              <Trash2 size={14} /> {t('Delete')}
            </button>
          )}
          {b.id && <Switch checked={b.enabled === false} onChange={(v) => set({ enabled: !v })} label={t('Paused')} />}
          <span className="spacer" />
          <button type="button" className="btn" onClick={onClose}>
            {t('Cancel')}
          </button>
          <button type="submit" className="btn primary" disabled={busy || !b.destination || !b.source || !b.start || !b.end || b.start === b.end || (weekly ? !b.days?.length : !b.date)}>
            {b.id ? (
              t('Save')
            ) : (
              <>
                <Plus size={14} /> {t('Program')}
              </>
            )}
          </button>
        </footer>
      </form>
    </div>
  );
}

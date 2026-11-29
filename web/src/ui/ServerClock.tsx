/*
 * The server's time in the top bar, as in Strata Probe: the server's name and its time of day to
 * the frame (25 a second), in its time zone. Drawn at each frame of the screen (the text set in
 * place, nothing redrawn by React), from the server's clock (its offset taken when connecting).
 */
import { useEffect, useRef } from 'react';
import { Clock } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';
import { t } from '../i18n';
import { serverNow, useApp } from '../store';
import { timecode } from '../tc';

export function ServerClock() {
  const { name, tz } = useApp(useShallow((s) => ({ name: s.auth?.serverName ?? '', tz: s.timezone })));
  const out = useRef<HTMLElement>(null);
  useEffect(() => {
    let raf = 0;
    let last = '';
    const tick = () => {
      const text = timecode(serverNow(), 25, tz || 'UTC');
      if (text !== last && out.current) out.current.textContent = last = text;
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [tz]);
  return (
    <span className="lc-clock" title={t('Server time')}>
      <Clock size={13} /> {name || 'Strata'} <b ref={out} />
    </span>
  );
}

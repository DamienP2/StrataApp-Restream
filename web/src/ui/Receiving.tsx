/*
 * « Reception in progress »: a source that starts, or that the Core has just begun to read again.
 * Its stream comes, stops a second or two, then stays: a panel says so over its picture rather
 * than showing a picture that comes and goes. `compact`: the mark alone (small cards).
 */
import { t } from '../i18n';
import type { RecorderStatus } from '../types';

/** The source is connecting here, or its reception is not steady yet in the Core, or the NMOS
 * controller has disconnected it (« not connected »). */
export function receiving(st?: RecorderStatus): boolean {
  return !!st && (st.state === 'starting' || !!st.settling || !!st.disconnected);
}

/** `off`: a 2110 receiver of the Core that the NMOS controller has disconnected. */
export function Receiving({ compact = false, off = false }: { compact?: boolean; off?: boolean }) {
  if (off)
    return (
      <span className={compact ? 'rx-wait compact' : 'rx-wait'} role="status" data-tip={compact ? t('Not connected') : undefined}>
        {compact ? <i className="rx-off" /> : <span>{t('Not connected')}</span>}
      </span>
    );
  return (
    <span className={compact ? 'rx-wait compact' : 'rx-wait'} role="status" data-tip={compact ? t('Reception in progress') : undefined}>
      <i className="rx-spin" />
      {!compact && <span>{t('Reception in progress')}</span>}
    </span>
  );
}

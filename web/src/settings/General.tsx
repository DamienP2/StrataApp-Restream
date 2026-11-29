/* Système › Serveur › Général: the live shown in the app, the resources' guard. The server's name,
 * its time zone, its clock and where it is reached are the Strata cockpit's. */
import { useEffect } from 'react';
import { Gauge, Radio } from 'lucide-react';
import { t } from '../i18n';
import { PageHead } from '../pages/SidePage';
import { NumberField } from '../ui/fields';
import { Card, Field, SaveBar, Switch } from './ui';
import { useMetrics, watchMetrics } from '../ui/metrics';
import { useServerConfig } from './serverConfig';

export function General() {
  const { cfg, setCfg, dirty, saving, save, discard } = useServerConfig();
  return (
    <>
      <PageHead title={t('General')} />
      {!cfg ? (
        <div className="loading">{t('Loading…')}</div>
      ) : (
        <>
          <LiveDelayCard value={{ enabled: true, seconds: 10, ...((cfg.liveDelay as Partial<LiveDelay> | undefined) ?? {}) }} set={(p) => setCfg((c) => ({ ...c, liveDelay: { enabled: true, seconds: 10, ...((c.liveDelay as Partial<LiveDelay> | undefined) ?? {}), ...p } }))} />
          <LimitsCard limits={{ ...LIMITS, ...((cfg.limits as Partial<Limits> | undefined) ?? {}) }} set={(p) => setCfg((c) => ({ ...c, limits: { ...LIMITS, ...((c.limits as Partial<Limits> | undefined) ?? {}), ...p } }))} />
        </>
      )}
      <SaveBar dirty={dirty} saving={saving} onSave={() => void save()} onDiscard={discard} />
    </>
  );
}

interface LiveDelay {
  enabled: boolean;
  seconds: number;
}

/** The live shown in the app (Extraction, Streamer): a fixed delay behind the newest frames, or off
 * (the player's own, about 7 s). The recording and the streams do not depend on it. */
function LiveDelayCard({ value, set }: { value: LiveDelay; set: (p: Partial<LiveDelay>) => void }) {
  return (
    <Card icon={<Radio size={16} />} title={t('Live shown in the app')} actions={<Switch checked={value.enabled} onChange={(enabled) => set({ enabled })} label={value.enabled ? t('On') : t('Off')} />}>
      <div className="set-grid two">
        <Field label={t('Delay behind the source')} hint={value.enabled ? t('More delay: fewer pauses when the network is uneven.') : t('Off: as near the source as the player can (about 7 s).')}>
          <div className="set-inline">
            <NumberField value={value.seconds} min={3} max={60} disabled={!value.enabled} onChange={(seconds) => set({ seconds })} />
            <span className="muted">s</span>
          </div>
        </Field>
      </div>
    </Card>
  );
}

interface Limits {
  enabled: boolean;
  maxCpu: number;
  maxMemory: number;
  uploadMbps: number;
}
const LIMITS: Limits = { enabled: true, maxCpu: 85, maxMemory: 90, uploadMbps: 0 };

/** The resources' guard: a new recording or stream refused past these limits (with a window saying why). */
function LimitsCard({ limits, set }: { limits: Limits; set: (p: Partial<Limits>) => void }) {
  const m = useMetrics((s) => s.metrics?.machine);
  useEffect(() => watchMetrics(), []);
  const mem = m && m.memTotal ? Math.round((m.memUsed / m.memTotal) * 100) : null;
  return (
    <Card icon={<Gauge size={16} />} title={t('Resources’ guard')} actions={<Switch checked={limits.enabled} onChange={(enabled) => set({ enabled })} label={limits.enabled ? t('On') : t('Off')} />}>
      <p className="muted set-note">{t('A new recording or stream started by hand is refused when it would take the server past these limits; a window says why. What already runs goes on, and the programmed slots start all the same.')}</p>
      <div className="set-grid three">
        <Field label={t('Processor')} hint={m ? t('Now: {n} %', { n: Math.round(m.cpu) }) : undefined}>
          <NumberField value={limits.maxCpu} min={30} max={100} step={5} suffix="%" disabled={!limits.enabled} onChange={(v) => set({ maxCpu: v })} />
        </Field>
        <Field label={t('Memory')} hint={mem !== null ? t('Now: {n} %', { n: mem }) : undefined}>
          <NumberField value={limits.maxMemory} min={30} max={100} step={5} suffix="%" disabled={!limits.enabled} onChange={(v) => set({ maxMemory: v })} />
        </Field>
        <Field label={t('Bandwidth of the streams')} hint={t('0: no limit. What the server’s link can send out.')}>
          <NumberField value={limits.uploadMbps} min={0} max={100000} step={10} suffix="Mb/s" disabled={!limits.enabled} onChange={(v) => set({ uploadMbps: v })} />
        </Field>
      </div>
    </Card>
  );
}

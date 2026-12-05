// What the Streamer shows of a destination (the destinations are the Core's: Strata Core ›
// Destinations › Network streams).
import { locale, t } from '../i18n';
import { mbps, type DestProtocol, type Destination } from '../streams';

export const PROTO_LABEL: Record<DestProtocol, string> = { rtmp: 'RTMP', rtmps: 'RTMPS', srt: 'SRT', ndi: 'NDI', sdi: 'SDI', '2110': 'ST 2110' };

/** The encoding, in a few words. */
export function encodingOf(d: Destination): string {
  if (d.encode === 'copy') return t('Copy of the stream');
  const h = d.height ? `${d.height}p` : t('as the source');
  return t('Encoded again {h} · {b}', { h, b: mbps(d.videoKbps ?? 6000, locale()) });
}

export function ProtoTag({ p }: { p: DestProtocol }) {
  return <span className={`io-proto ${p === 'srt' ? 'srt' : ''}`}>{PROTO_LABEL[p]}</span>;
}

/** A small line of a bitrate's last minutes. */
export function Spark({ values }: { values: number[] }) {
  const v = values.slice(-120);
  if (v.length < 2) return <svg className="io-spark" />;
  const max = Math.max(1, ...v) * 1.15;
  const pts = v.map((x, i) => `${((i / (v.length - 1)) * 100).toFixed(1)},${(24 - (x / max) * 22).toFixed(1)}`).join(' ');
  return (
    <svg className="io-spark" viewBox="0 0 100 24" preserveAspectRatio="none" aria-hidden="true">
      <polyline points={pts} fill="none" stroke="currentColor" strokeWidth="1.5" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

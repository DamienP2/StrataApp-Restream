// VU-meters over the picture, and the volume / mute control of a player.
import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { VuLive } from '@strata/ui';
import { Volume1, Volume2, VolumeX } from 'lucide-react';
import { AudioOut } from '../audio';
import { useDisplayPref } from '../displayPrefs';
import { t } from '../i18n';

/** Wires a <video> to Web Audio with the user's volume; sound starts at the first click or key. */
export function useAudioOut(video: RefObject<HTMLVideoElement | null>, page = 'player') {
  const [out, setOut] = useState<AudioOut | null>(null);
  // Each page its own volume and mute (the Extraction's and the Streamer's headphones apart).
  const [volume, setVolume] = useDisplayPref<number>(`${page}.volume`, 0.8);
  const [muted, setMuted] = useDisplayPref<boolean>(`${page}.muted`, false);
  const now = useRef({ volume, muted });
  now.current = { volume, muted };
  useEffect(() => {
    const v = video.current;
    if (!v) return;
    // At its volume from its first sound (muted: none at all).
    const o = new AudioOut(v, now.current.muted ? 0 : now.current.volume ** 2);
    setOut(o);
    const wake = () => o.resume();
    addEventListener('pointerdown', wake, true);
    addEventListener('keydown', wake, true);
    return () => {
      removeEventListener('pointerdown', wake, true);
      removeEventListener('keydown', wake, true);
      o.close();
      setOut(null);
    };
  }, [video]);
  useEffect(() => out?.set(volume, muted), [out, volume, muted]);
  return { out, volume, setVolume, muted, setMuted };
}

/** The meters of what is heard, over the picture: the Strata meter (dBFS scale, peak hold). */
export function Meters({ out }: { out: AudioOut | null }) {
  const read = useMemo(() => (out ? () => out.peaks() : null), [out]);
  return <VuLive className="sc-meters" overlay read={read} names={['L', 'R']} />;
}

export function VolumeControl({ volume, setVolume, muted, setMuted }: { volume: number; setVolume: (v: number) => void; muted: boolean; setMuted: (m: boolean) => void }) {
  const Icon = muted || volume === 0 ? VolumeX : volume < 0.5 ? Volume1 : Volume2;
  return (
    <div className="sc-volume">
      <button type="button" className={`ctl ${muted ? 'on' : ''}`} data-tip={muted ? t('Sound on') : t('Mute')} data-keys="M" aria-pressed={muted} onClick={() => setMuted(!muted)}>
        <Icon size={18} />
      </button>
      <input
        type="range"
        min={0}
        max={1}
        step={0.01}
        value={muted ? 0 : volume}
        data-tip={t('Volume')}
        aria-label={t('Volume')}
        onChange={(e) => {
          setVolume(Number(e.target.value));
          if (muted) setMuted(false);
        }}
        onKeyDown={(e) => e.stopPropagation()}
      />
    </div>
  );
}

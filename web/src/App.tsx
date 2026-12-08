import { lazy, Suspense, useEffect } from 'react';
import { ArrowUpRight, AudioLines, Ban, CalendarClock, CircleHelp, Moon, Radio, Settings, Sun, Video } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';
import { loadDisplayPrefs, useDisplayPref, useDisplayPrefs } from './displayPrefs';
import { t, useLang } from './i18n';
import { navigate, useRoute, type Route } from './router';
import { api, can, cockpitUrl, coreSettingsUrl, useApp, useChanged, type AuthState } from './store';
import { Brand } from './ui/Brand';
import { ContextMenuHost } from './ui/ContextMenu';
import { DialogHost } from './ui/dialogs';
import { Shortcuts } from './ui/Shortcuts';
import { StatusPill } from './ui/StatusPill';
import { ServerClock } from './ui/ServerClock';
import { setTheme, useTheme } from './theme';
import { setLiveDelay } from './player';
import { Toasts } from './ui/Toasts';
import { FollowTip } from './ui/FollowTip';
import { UserMenu } from './ui/UserMenu';
import type { StreamerShow } from './types';

const Streamer = lazy(() => import('./pages/Streamer').then((m) => ({ default: m.Streamer })));
const ControlRoom = lazy(() => import('./pages/ControlRoom').then((m) => ({ default: m.ControlRoom })));
const Help = lazy(() => import('./pages/Help').then((m) => ({ default: m.Help })));

export function App() {
  const route = useRoute();
  const { auth, init, connect } = useApp(useShallow((s) => ({ auth: s.auth, init: s.init, connect: s.connect })));
  const user = auth?.user;
  const lang = useLang((s) => s.lang); // everything is redrawn in the new language
  useEffect(() => void init(), [init]);
  // The live's delay (Système › Général) for every player.
  useEffect(() => setLiveDelay(auth?.liveDelay ?? null), [auth?.liveDelay]);
  useEffect(() => {
    if (user) connect();
  }, [user, connect]);
  const prefsOf = useDisplayPrefs((s) => s.user);
  useEffect(() => {
    if (user) void loadDisplayPrefs(user.id);
  }, [user]);
  useEffect(() => {
    document.title = 'Strata Restream';
  }, []);
  if (!auth) return <div className="loading">{t('Connecting…')}</div>;
  // No one said by Strata Core: Restream is opened from it (it signs in).
  if (!user)
    return (
      <div className="no-rights" key={lang}>
        <Ban size={28} />
        <h1>{t('Open Strata Restream from Strata Core')}</h1>
        <p>
          <a className="btn primary" href={cockpitUrl()}>
            {t('Strata Core')}
          </a>
        </p>
      </div>
    );
  if (prefsOf !== user.id) return <div className="loading">{t('Connecting…')}</div>;
  return (
    <div className="app" key={lang}>
      <Shell route={route} />
      <Shortcuts />
      <ContextMenuHost />
      <DialogHost />
      <Toasts />
      <FollowTip />
    </div>
  );
}

/** Dark or light, as in Strata Probe (the choice kept in this browser). */
function ThemeButton() {
  const theme = useTheme((s) => s.theme);
  const light = theme === 'light' || (theme === 'system' && document.documentElement.dataset.theme === 'light');
  return (
    <button type="button" className="learn-help" title={t('Theme')} aria-label={t('Theme')} onClick={() => setTheme(light ? 'dark' : 'light')}>
      {light ? <Moon size={16} /> : <Sun size={16} />}
    </button>
  );
}

function HelpButton({ on }: { on: boolean }) {
  return (
    <button type="button" className={`learn-help ${on ? 'on' : ''}`} title={t('Help')} aria-current={on ? 'page' : undefined} onClick={() => void navigate('/help')}>
      <CircleHelp size={17} />
    </button>
  );
}

/** What the Streamer shows: its picture (with the programme's mixer), its sound, or both; never
 * neither (the one left on stays on). */
function ShowToggles() {
  const [show, setShow] = useDisplayPref<StreamerShow>('streamer.show', 'both');
  const video = show !== 'sound';
  const sound = show !== 'video';
  const flip = (v: boolean, s: boolean) => {
    if (v || s) setShow(v && s ? 'both' : v ? 'video' : 'sound');
  };
  return (
    <div className="segmented st-tg" role="group">
      <button type="button" className={video ? 'on' : ''} aria-pressed={video} onClick={() => flip(!video, sound)}>
        <Video size={13} />
        {t('Video')}
      </button>
      <button type="button" className={sound ? 'on' : ''} aria-pressed={sound} onClick={() => flip(video, !sound)}>
        <AudioLines size={13} />
        {t('Sound')}
      </button>
    </div>
  );
}

/** A page in the rail on the left: its icon, its name in the tooltip (as in Strata Probe). */
function Tab({ on, icon, label, path, dot, count }: { on: boolean; icon: React.ReactNode; label: string; path: string; dot?: boolean; count?: number }) {
  return (
    <button type="button" className={on ? 'on' : ''} aria-current={on ? 'page' : undefined} aria-label={label} data-tip={label} onClick={() => void navigate(path)}>
      {icon}
      {dot && <span className="nav-dot warn" />}
      {!!count && <span className="tab-count">{count}</span>}
    </button>
  );
}

function Shell({ route }: { route: Route }) {
  const user = useApp((s) => s.auth?.user);
  const connected = useApp((s) => s.connected);
  // The settings of Restream are in the Core (Strata Core › Restream): the gear leads there, for the admins.
  const system = can.admin(user);
  // The pages its groups open (Système › Accès › Autorisations).
  const pages = {
    streamer: can.has(user, 'stream.access'),
    schedule: can.has(user, 'stream.access'),
  };
  const home = pages.streamer ? '/streamer' : '/help';
  const streamer = pages.streamer;
  // No page at all: a page that says so, nothing else (not the help).
  const nothing = !!user && !system && !Object.values(pages).some(Boolean);
  // Its rights changed (Système › Accès › Rôles): its account asked again.
  useChanged('roles', () => void api<AuthState>('GET', '/api/auth/state').then((a) => useApp.setState({ auth: a }), () => {}));

  // A page this user may not open goes back home.
  useEffect(() => {
    if (nothing) return;
    const closed = (route.page === 'system' && !system) || (route.page in pages && !pages[route.page as keyof typeof pages]);
    if (closed) void navigate(home, true);
    // The sources are in Système now; the home: the first page its role opens.
    else if (route.page === 'system' && system) location.href = coreSettingsUrl();
    else if (route.page === 'home') void navigate(home, true);
  }, [route.page, system, home, nothing]); // eslint-disable-line react-hooks/exhaustive-deps

  let page: React.ReactNode;
  switch (route.page) {
    case 'help':
      page = <Help />;
      break;
    case 'streamer':
      page = streamer ? <Streamer source={route.source} /> : null;
      break;
    case 'schedule':
      page = pages.schedule ? <ControlRoom /> : null;
      break;
    default:
      page = null;
  }
  // The page's name, in the middle of the top bar.
  const title = { streamer: t('Streamer'), schedule: 'Control Room', system: t('Settings'), help: t('Help') }[route.page as string] ?? '';
  if (nothing) {
    page = (
      <div className="no-rights">
        <Ban size={28} />
        <h1>{t('You have no rights')}</h1>
        <p>{t('Contact your administrator.')}</p>
      </div>
    );
  }

  return (
    <>
      <nav className="topbar">
        <Brand />
        <div className="lc-title">{title}</div>
        <div className="spacer" />
        {streamer && route.page === 'streamer' && !nothing && <ShowToggles />}
        {connected ? <ServerClock /> : <StatusPill />}
        <ThemeButton />
        {!nothing && <HelpButton on={route.page === 'help'} />}
        <UserMenu named />
      </nav>
      <div className="lc-body">
        {!nothing && (
          <aside className="lc-rail" aria-label={t('Pages')}>
            {streamer && <Tab on={route.page === 'streamer'} icon={<Radio size={19} />} label={t('Streamer')} path="/streamer" />}
            {pages.schedule && <Tab on={route.page === 'schedule'} icon={<CalendarClock size={19} />} label="Control Room" path="/schedule" />}
            <span className="spacer" />
            {system && (
              <>
                <span className="lc-rail-sep" />
                <button type="button" className="lc-rail-out" aria-label={t('Settings (in Strata Core)')} data-tip={t('Settings (in Strata Core)')} onClick={() => (location.href = coreSettingsUrl())}>
                  <Settings size={18} />
                  <ArrowUpRight size={10} className="lc-out" />
                </button>
              </>
            )}
          </aside>
        )}
        <div className="content">
          <Suspense fallback={<div className="loading">{t('Loading…')}</div>}>{page}</Suspense>
        </div>
      </div>
    </>
  );
}

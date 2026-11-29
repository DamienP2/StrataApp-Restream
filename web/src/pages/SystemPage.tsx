/* /settings/<section>: Restream's own settings, the list of sections on the left, the open one on the
 * right. What the Strata cockpit (the Core) does for every app is not here: the sources, the
 * network outputs, the resources and the health, the updates. */
import { useDisplayPref } from '../displayPrefs';
import { lazy, Suspense, useEffect, type ComponentType, type LazyExoticComponent } from 'react';
import { KeyRound, Radio, SlidersHorizontal, UsersRound } from 'lucide-react';
import { t } from '../i18n';
import { navigate } from '../router';
import { can, useApp, type PublicUser } from '../store';
import { NavItem, NavSection, SidePage } from './SidePage';

const page = <K extends string>(load: () => Promise<Record<K, ComponentType>>, name: K) => lazy(() => load().then((m) => ({ default: m[name] })));

interface Section {
  id: string;
  /** English, translated where shown. */
  label: string;
  icon: ComponentType<{ size?: number }>;
  admin: boolean;
  page: LazyExoticComponent<ComponentType>;
}

/** Sections now part of another page (or of the Strata cockpit): their old addresses open another. */
const MOVED: Record<string, string> = { sources: 'destinations', storage: 'general', sends: 'general', users: 'groups', security: 'groups' };

interface Group {
  title: string;
  sections: Section[];
}

export const SYSTEM: Group[] = [
  {
    // Where the lives go (RTMP, RTMPS, SRT): each live is a network output of the Core.
    title: 'Streams',
    sections: [{ id: 'destinations', label: 'Destinations', icon: Radio, admin: true, page: page(() => import('../settings/Destinations'), 'Destinations') }],
  },
  {
    title: 'Access',
    sections: [
      // The accounts, their groups and the sign-in are the Strata cockpit's: here, what each group may do.
      { id: 'groups', label: 'Groups', icon: UsersRound, admin: true, page: page(() => import('./Groups'), 'Groups') },
      { id: 'roles', label: 'Rights', icon: KeyRound, admin: true, page: page(() => import('../settings/Roles'), 'Roles') },
    ],
  },
  {
    title: 'App',
    sections: [{ id: 'general', label: 'General', icon: SlidersHorizontal, admin: true, page: page(() => import('../settings/General'), 'General') }],
  },
];

/** The sections this user may open. */
export function visibleSystem(user: PublicUser | null | undefined): Group[] {
  return SYSTEM.map((g) => ({ ...g, sections: g.sections.filter((s) => !s.admin || can.admin(user)) })).filter((g) => g.sections.length > 0);
}

export function SystemPage({ section }: { section?: string }) {
  const user = useApp((s) => s.auth?.user);
  const groups = visibleSystem(user);
  const all = groups.flatMap((g) => g.sections);
  const open = all.find((s) => s.id === section);

  // No section (or one this user may not open): the last one opened, else the first visible one.
  const [last, setLast] = useDisplayPref<string | null>('system.section', null);
  useEffect(() => {
    if (section && MOVED[section]) void navigate(`/settings/${MOVED[section]}`, true);
    else if (!open && all.length) void navigate(`/settings/${all.some((s) => s.id === last) ? last : all[0].id}`, true);
    else if (!all.length) void navigate('/', true);
    else if (open && open.id !== last) setLast(open.id);
  }, [open, all]); // eslint-disable-line react-hooks/exhaustive-deps

  const Page = open?.page;
  return (
    <SidePage
      className="sys-page"
      wide={open?.id === 'destinations'}
      nav={groups.map((g) => (
        <div key={g.title} className="sys-group">
          <NavSection title={t(g.title)} />
          {g.sections.map((s) => (
            <NavItem
              key={s.id}
              icon={s.icon}
              label={t(s.label)}
              on={s.id === open?.id}
              onClick={() => void navigate(`/settings/${s.id}`)}
            />
          ))}
        </div>
      ))}
    >
      {Page && (
        <Suspense fallback={<div className="loading">{t('Loading…')}</div>}>
          <Page key={open.id} />
        </Suspense>
      )}
    </SidePage>
  );
}

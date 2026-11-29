/*
 * The user menu: avatar + name; who, keyboard shortcuts, back to the cockpit, sign out. The
 * language and the theme are chosen in the Strata cockpit (they come with the account).
 */
import { useEffect, useRef, useState } from 'react';
import { ChevronDown, Keyboard, LayoutGrid, LogOut } from 'lucide-react';
import { t, tc } from '../i18n';
import { cockpitUrl, useApp, type PublicUser } from '../store';
import { useMenuKeys } from './menuKeys';
import { openShortcuts } from './Shortcuts';
import { groupName, loadGroups, useGroups } from '../pages/Groups';

export const displayName = (u: Pick<PublicUser, 'displayName' | 'username'>) => u.displayName || u.username;
export const initial = (u: Pick<PublicUser, 'displayName' | 'username'>) => (displayName(u).trim()[0] ?? '?').toUpperCase();

export function UserMenu({ named = false }: { named?: boolean }) {
  const user = useApp((s) => s.auth?.user);
  // Its groups, by name (asked when the menu opens).
  const groups = useGroups((s) => s.groups);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (open && !groups) void loadGroups();
  }, [open, groups]);
  const btn = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const close = useRef((focus: boolean) => {
    setOpen(false);
    if (focus) btn.current?.focus();
  }).current;
  useMenuKeys(open, menu, close);
  useEffect(() => {
    if (open) menu.current?.querySelector<HTMLElement>('.ux1-mi')?.focus();
  }, [open]);
  if (!user) return null;

  return (
    <div className="ux1-user">
      <button
        ref={btn}
        type="button"
        className={`ux1-user-btn ${named ? 'named' : ''} ${open ? 'on' : ''}`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={named ? undefined : displayName(user)}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (!open && e.key === 'ArrowDown') {
            e.preventDefault();
            setOpen(true);
          }
        }}
      >
        <span className="avatar">{initial(user)}</span>
        {named && <span className="user-name">{displayName(user)}</span>}
        <ChevronDown size={13} />
      </button>
      {open && (
        <div ref={menu} className="menu ux1-umenu" role="menu">
          <div className="ux1-who">
            <span className="avatar">{initial(user)}</span>
            <div>
              <b>{displayName(user)}</b>
              <small>{user.role === 'admin' ? tc('role', 'admin') : (groups ?? []).filter((g) => user.groups?.includes(g.id)).map(groupName).join(' · ') || t('No group')}</small>
            </div>
          </div>
          <div className="menu-sep" />
          <button
            type="button"
            role="menuitem"
            className="ux1-mi"
            onClick={() => {
              setOpen(false);
              openShortcuts();
            }}
          >
            <Keyboard size={14} /> {t('Keyboard shortcuts')}
            <span className="ux1-cap">?</span>
          </button>
          <a role="menuitem" className="ux1-mi" href={cockpitUrl()}>
            <LayoutGrid size={14} /> {t('Strata cockpit')}
          </a>
          <div className="menu-sep" />
          <button
            type="button"
            role="menuitem"
            className="ux1-mi danger"
            onClick={() => {
              setOpen(false);
              void useApp.getState().logout();
            }}
          >
            <LogOut size={14} /> {t('Sign out')}
          </button>
        </div>
      )}
    </div>
  );
}

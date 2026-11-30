// The groups of Strata Core, as LiveCut reads them (to share a clip with one, to show a name).
// Who may do what is set in the Core (Strata Core › LiveCut › Access and rights).
import { create } from 'zustand';
import { t } from './i18n';
import { api } from './store';

export interface Group {
  id: string;
  name: string;
  /** The accounts' ids (an admin sees them all; another account, only itself). */
  members: string[];
  /** What its members may do (only an admin sees them). */
  rights: string[];
  /** A base group: its name is fixed. */
  base: boolean;
}

/** The groups, reloaded when the server says they changed. */
export const useGroups = create<{ groups: Group[] | null }>(() => ({ groups: null }));
export async function loadGroups() {
  try {
    useGroups.setState({ groups: await api<Group[]>('GET', '/api/groups') });
  } catch {
    /* kept as it was */
  }
}

/** A group's name as shown (a base group's, translated). */
export const groupName = (g: Pick<Group, 'name' | 'base'>) => (g.base ? t(g.name) : g.name);

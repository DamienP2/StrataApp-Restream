// The accounts of the Strata cockpit (admins): GET /api/people.
import { create } from 'zustand';
import { api, type PublicUser } from '../store';

export const useUserList = create<{ users: PublicUser[] | null }>(() => ({ users: null }));

export async function loadUsers() {
  try {
    useUserList.setState({ users: await api<PublicUser[]>('GET', '/api/people') });
  } catch {
    /* kept as it was */
  }
}

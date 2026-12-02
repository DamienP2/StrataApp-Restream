/*
 * The server's time in the top bar: the server's name and its time of day to the frame (25 a
 * second), in its time zone, from the server's clock (its offset taken when connecting). The
 * drawing is the shared one (@strata/ui).
 */
import { ServerClock as Clock } from '@strata/ui';
import { useShallow } from 'zustand/react/shallow';
import { t } from '../i18n';
import { serverNow, useApp } from '../store';

export function ServerClock() {
  const { name, tz } = useApp(useShallow((s) => ({ name: s.auth?.serverName ?? '', tz: s.timezone })));
  return <Clock name={name} now={serverNow} tz={tz || 'UTC'} title={t('Server time')} />;
}

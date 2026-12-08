/** Control Room: the destinations, their broadcasts, the programming. */
export const control: Record<string, string> = {
  Aired: 'Diffusé',
  Broadcast: 'Diffusion',
  'Delete this broadcast?': 'Supprimer cette diffusion ?',
  Destination: 'Destination',
  From: 'De',
  To: 'À',
  'Off air': 'Hors antenne',
  'Program a broadcast': 'Programmer une diffusion',
  'Stop the live to {name}?': 'Arrêter le direct vers {name} ?',
  'every week': 'chaque semaine',
  'since {t}': 'depuis {t}',
  'A broadcast is programmed on “{name}”': 'Une diffusion est programmée sur « {name} »',
  'In {in}, at {at}, “{source}” will replace “{now}” on this destination.': 'Dans {in}, à {at}, « {source} » remplacera « {now} » sur cette destination.',
  'in {in}': 'dans {in}',
  // Server messages
  'another broadcast is programmed at this time on this destination': 'Une autre diffusion est programmée à cette heure sur cette destination',
  'no such broadcast': 'Cette diffusion n’existe plus',
};

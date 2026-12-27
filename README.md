# Strata Restream

Une appli de **Strata Core** : une source du cockpit diffusée en direct vers des destinations
du Core (RTMP, RTMPS, SRT, NDI, SDI, ST 2110), avec son programme (image, incrustation, habillage, son mixé). C'est le
Streamer de Strata LiveCut, sorti en appli à part.

## Ce que fait Restream

- **Sources** : celles du cockpit Strata (entrées SDI, flux ST 2110, sources NDI, flux réseau,
  directs YouTube…), qui arrivent d'elles-mêmes. Une source n'est reçue que pendant qu'on la
  regarde dans le Streamer ou qu'elle part en direct (une heure au plus de réserve sur le disque).
- **Programme** : l'image (fondu, coupe), une incrustation, des habillages, le mixage des pistes
  son, l'écoute au casque. *Vidéo* et *Son*, dans la barre du haut, montrent ou masquent l'image
  (avec le mélangeur) et le son (gardé pour chaque personne). Il est écrit en MXL en 4:2:2, chaque
  image dans le grain de son instant (cadence de la grille MXL : jamais en avance, un retard de
  plus de deux images saute des grains au lieu de s'accumuler). Une source entrelacée garde tous
  ses instants : 1080i50 donne un programme à 50 images par seconde.
- **Fluidité** : images en retard, répétées, sautées, grains vides, file d'attente : `fluidity`
  de `GET /api/streams` et de `GET /api/program/<source>` ; sur la carte d'un direct dès qu'une
  image a été répétée ou sautée. La lecture d'une source en MXL : `capture` de son état.
- **Directs** : les destinations sont celles que le Core réserve à Restream (*Réglages › Restream
  › Sorties*, ou *Flux › Sorties*), sans canal : chaque direct choisit la sienne ; Restream n'en
  crée ni n'en retire. Un direct lance la destination avec le programme et l'arrête à la fin ; le Core l'encode
  et l'envoie, et réessaie seul quand le lien tombe. Les directs en cours repartent d'eux-mêmes
  après un redémarrage.
- **Control Room** : les destinations, chacune avec la source qu'elle envoie, et la journée (ou la
  semaine) de leurs diffusions : ce qu'elles ont envoyé (8 jours gardés), ce qu'elles envoient, ce
  qui est programmé. Une diffusion se programme sur une destination avec une source, une fois ou
  certains jours de la semaine (fuseau du serveur) : elle part seule (le direct en cours sur la
  destination remplacé) et s'arrête à sa fin, sauf si quelqu'un l'a changée entre-temps.

## Réglages

*Réglages* (administrateurs) : ce que chaque groupe du Core peut faire (accès, mélangeur, lancer ses
directs ou ceux des autres, programmer ses diffusions ou celles des autres) et le délai du direct
affiché.

## Ce que fait le Core

Les comptes et les groupes, la connexion, les sources (Sources du cockpit), les destinations et
l'envoi des directs, la santé et les alertes, les mises à jour.

## L'appli dans le Core

`strata-app.toml` : identifiant `restream`, port 8102, `access = "/strata/access"`. Le Core lui donne
son adresse d'écoute (`STRATA_APP_BIND`), son dossier de données (`STRATA_APP_DATA`), l'API du Core
(`STRATA_CORE_URL`), le domaine et la bibliothèque MXL (`STRATA_MXL_DOMAIN`, `STRATA_MXL_LIB`), la
priorité temps réel de ses fils de cadence (`STRATA_RT_PRIORITY` ; sans elle, ils restent tels
quels). Il faut FFmpeg sur le serveur, et le Core 0.5.153 au moins (historique MXL de 500 ms).

Droits (`[[rights]]`, donnés par le Core dans `X-Strata-Rights`) : `stream.access` (ouvrir Restream),
`stream.mixer` (le programme : ce qui est à l'antenne, l'image et l'habillage choisis, le son),
`stream.slates` (les cartons : ajouter et supprimer des images), `stream.pages` (ouvrir, recadrer et
piloter une page web), `stream.run.own` / `stream.run.all` (lancer et arrêter ses lives, ceux des
autres), `control.slots.own` / `control.slots.all` (programmer ses diffusions, celles des autres).
Chaque route les vérifie ; un droit que Restream ne
déclare pas (clips, découpe, régie, hérités de LiveCut) n'est qu'aux administrateurs. Quand le Core
dit que les accès ont changé (`POST /strata/changed`), Restream relit ce que le Core lui a dit et les
pages ouvertes se reconnectent avec les droits du moment, sans être rechargées (et relisent leurs
droits toutes les 30 s) ; un live lancé continue.

Pour la rédaction (Strata Newsroom), Restream est un connecteur (`[mos] kind = "stream"`) : ses
destinations sont les canaux qu'une régie se réserve (`GET /strata/mos/channels`).

Une release : `restream-<version>-linux-x86_64.tar.gz` (`bin/strata-restream`, la fiche), avec
`release.json` et `SHA256SUMS` ; le Core l'installe depuis sa Bibliothèque.

## Développer

Prérequis : Rust (stable), Node.js 22, FFmpeg.

```bash
cd web && npm ci && npm run build && cd ..
STRATA_RESTREAM_DEV=1 STRATA_APP_DATA=./data cargo run -- --bind 127.0.0.1:8102
```

`STRATA_RESTREAM_DEV=1` : sans le Core devant, la personne est un administrateur local.

Vérifier : `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cd web && npm run typecheck &&
npm run i18n`.

## Publier une version

Actions › Release › Run workflow, avec la version (`0.1.0`).

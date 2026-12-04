# Ce qui vient du Core

Le dépôt du Core (Strata-Core) est privé : la CI de ce dépôt ne peut rien y télécharger. Les deux
morceaux du Core dont le build a besoin sont donc copiés ici.

- `vendor/strata-mxl` : le crate `crates/strata-mxl` du Core (lecture et écriture des flux MXL).
  Le commit d'origine est en tête de son `Cargo.toml`. Pour le mettre à jour : recopier
  `crates/strata-mxl/src` du Core, changer le commit noté, puis `cargo check`.
- `web/vendor/strata-ui-<version>.tgz` : la bibliothèque d'interface `@strata/ui`, telle que
  publiée dans la release du Core de la même version. Pour changer de version : déposer la nouvelle
  archive, corriger le chemin dans `web/package.json`, puis `npm install` dans `web/`.

<p align="center">
  <img src="cover.png" width="240" alt="Jaquette de Dragon Quest Monsters: Joker">
</p>

<h1 align="center">playdqmj1-server</h1>

<p align="center">
  <a href="../README.md">English</a> · <b>Français</b> · <a href="README.ja.md">日本語</a>
</p>

<p align="center">
  Serveur PvP et API publique de PlayDQMJ1, en un seul binaire Rust.
</p>

<p align="center">
  <a href="https://play.dqmj1.wiki"><b>Jouer</b></a> ·
  <a href="https://play.dqmj1.wiki/leaderboards">Classements</a> ·
  <a href="https://play.dqmj1.wiki/status">État</a> ·
  <a href="https://play.dqmj1.wiki/api/v1/openapi.json">API</a> ·
  <a href="https://security.dqmj1.wiki/fr/">Sécurité</a>
</p>

<p align="center">
  <a href="https://codeberg.org/FantasmaGlad/playdqmj1-server"><picture><source media="(prefers-color-scheme: dark)" srcset="icons/codeberg-white.svg"><img src="icons/codeberg.svg" width="16" height="16" valign="middle" alt="Codeberg"></picture></a>&nbsp;Copie de secours :&nbsp;<a href="https://codeberg.org/FantasmaGlad/playdqmj1-server">codeberg.org/FantasmaGlad/playdqmj1-server</a>
</p>

<p align="center">
  <a href="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml"><img src="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="../LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue" alt="Licence : MIT"></a>
</p>

## Installer

Chaque [version](https://github.com/FantasmaGlad/playdqmj1-server/releases) contient une archive Linux pour `x86_64` et une pour `aarch64`, pour glibc 2.36 ou plus récente. Ses notes donnent les commandes qui contrôlent la signature, la somme et la provenance avec la [clé des versions](https://security.dqmj1.wiki/fr/). Sous Debian 13, suivez `deploy/README.md` dans l'archive, puis lancez `playdqmj1-install server`.

Depuis les sources, `playdqmj1-server --help` liste les réglages :

```sh
cargo install --locked --git \
  https://github.com/FantasmaGlad/playdqmj1-server \
  playdqmj1-server
```

Le serveur lit seize tables de combat que [dqmj1-extract](https://github.com/FantasmaGlad/playdqmj1-reverse) tire de votre propre ROM. Aucune version ne contient de données du jeu. `--server-name` est obligatoire : c’est l’hôte de l’adresse que les joueurs ouvrent, et chaque connexion est signée pour lui.

```sh
dqmj1-extract tables game.nds tables
playdqmj1-server --data-dir tables \
  --server-name localhost:8080
```

Par défaut, il n'écoute que sur l'interface locale. Placez un proxy inverse avec TLS devant `/ws` et `/api/v1/`, et indiquez-le par `--trusted-proxy`.

## Sécurité

Signaler une faille en privé : [page de signalement](https://security.dqmj1.wiki/fr/).

## Contribuer

Lisez d'abord le [guide de contribution](CONTRIBUTING.md) et le [code de conduite](CODE_OF_CONDUCT.md), en anglais.

## Autres dépôts

| Dépôt | Contenu |
| :--- | :--- |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | Le client, pour ordinateur et navigateur |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | [play.dqmj1.wiki](https://play.dqmj1.wiki) |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | Formats, combats et protocole |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | Outils pour la ROM et vérification |
| [playdqmj1-security](https://github.com/FantasmaGlad/playdqmj1-security) | Signalement des failles et clés des versions |
| [playdqmj1-wiki](https://github.com/FantasmaGlad/playdqmj1-wiki) | [dqmj1.wiki](https://dqmj1.wiki) |

## Licence

MIT : [LICENSE](../LICENSE). Elle ne couvre ni la jaquette, ni le jeu Dragon Quest Monsters: Joker : tous les droits sur les deux, et sur la musique, appartiennent à ARMOR PROJECT, BIRD STUDIO, SQUARE ENIX et SUGIYAMA KOBO. PlayDQMJ1 est un projet de fans non officiel, sans lien avec SQUARE ENIX.

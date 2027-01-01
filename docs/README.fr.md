<p align="center">
  <img src="cover.png" width="240" alt="Jaquette de Dragon Quest Monsters Joker">
</p>

<h1 align="center">playdqmj1-server</h1>

<p align="center">
  <a href="../README.md">English</a> · <b>Français</b> · <a href="README.ja.md">日本語</a>
</p>

<p align="center">
  Dragon Quest Monsters Joker (Nintendo DS), serveur de combats en ligne et API publique de PlayDQMJ1, en un seul binaire Rust. Pas encore jouable.
</p>

<p align="center">
  <a href="https://play.dqmj1.wiki/fr/"><b>Ouvrir la visionneuse</b></a> ·
  <a href="https://play.dqmj1.wiki/fr/leaderboards">Classements</a> ·
  <a href="https://play.dqmj1.wiki/fr/status">État</a> ·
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

Aucun client publié ne joue encore de match en ligne. Aucune donnée du jeu n'est incluse : le serveur lit des tables de combat tirées de votre propre ROM.

Chaque [version](https://github.com/FantasmaGlad/playdqmj1-server/releases/latest) contient une archive Linux pour `x86_64` et une pour `aarch64`. Les commandes qui installent un hôte sont dans [deploy/README.md](../deploy/README.md), en anglais.

## Contribuer

Lisez d'abord le [guide de contribution](CONTRIBUTING.md) et le [code de conduite](CODE_OF_CONDUCT.md), en anglais.

## Autres dépôts

| Dépôt | Contenu |
| :--- | :--- |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | Le client, pour ordinateur et navigateur |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | [play.dqmj1.wiki](https://play.dqmj1.wiki/fr/) |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | Formats, combats et protocole |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | Outils pour la ROM et vérification |
| [playdqmj1-decomp](https://github.com/FantasmaGlad/playdqmj1-decomp) | [reverse.dqmj1.wiki](https://reverse.dqmj1.wiki/fr/) |
| [playdqmj1-music](https://github.com/FantasmaGlad/playdqmj1-music) | [music.dqmj1.wiki](https://music.dqmj1.wiki/fr/) |
| [playdqmj1-packages](https://github.com/FantasmaGlad/playdqmj1-packages) | [packages.dqmj1.wiki](https://packages.dqmj1.wiki/fr/) |
| [playdqmj1-security](https://github.com/FantasmaGlad/playdqmj1-security) | Signalement des failles et clés des versions |
| [playdqmj1-wiki](https://github.com/FantasmaGlad/playdqmj1-wiki) | [dqmj1.wiki](https://dqmj1.wiki/fr/) |

## Licence

MIT : [LICENSE](../LICENSE). Elle ne couvre ni la jaquette, ni le jeu Dragon Quest Monsters Joker. Tous les droits sur les deux, et sur la musique, appartiennent à ARMOR PROJECT, BIRD STUDIO, SQUARE ENIX et SUGIYAMA KOBO. PlayDQMJ1 est un projet de fans non officiel, sans lien avec SQUARE ENIX. Les logos appartiennent à leurs propriétaires.

<p align="center">
  <img src="cover.png" width="240" alt="ドラゴンクエストモンスターズ ジョーカーのパッケージ画像">
</p>

<h1 align="center">playdqmj1-server</h1>

<p align="center">
  <a href="../README.md">English</a> · <a href="README.fr.md">Français</a> · <b>日本語</b>
</p>

<p align="center">
  PlayDQMJ1 の対戦サーバーと公開 API です。『ドラゴンクエストモンスターズ ジョーカー』（DQMJ1、ニンテンドーDS）のオンライン対戦のために、Rust で書かれています。まだ遊べません。
</p>

<p align="center">
  <a href="https://play.dqmj1.wiki/ja/"><b>ビューアを開く</b></a> ·
  <a href="https://play.dqmj1.wiki/ja/leaderboards">ランキング</a> ·
  <a href="https://play.dqmj1.wiki/ja/status">稼働状況</a> ·
  <a href="https://play.dqmj1.wiki/api/v1/openapi.json">API</a> ·
  <a href="https://security.dqmj1.wiki/ja/">セキュリティ</a>
</p>

<p align="center">
  <a href="https://codeberg.org/FantasmaGlad/playdqmj1-server"><picture><source media="(prefers-color-scheme: dark)" srcset="icons/codeberg-white.svg"><img src="icons/codeberg.svg" width="16" height="16" valign="middle" alt="Codeberg"></picture></a>&nbsp;バックアップ：<a href="https://codeberg.org/FantasmaGlad/playdqmj1-server">codeberg.org/FantasmaGlad/playdqmj1-server</a>
</p>

<p align="center">
  <a href="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml"><img src="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="../LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue" alt="ライセンス：MIT"></a>
</p>

オンライン対戦に対応したクライアントは、まだ公開されていません。ゲームのデータは含まれていません。サーバーは、ご自身の ROM から取り出したバトル用テーブルを読み込みます。

各[リリース](https://github.com/FantasmaGlad/playdqmj1-server/releases/latest)には、`x86_64` 用と `aarch64` 用の Linux アーカイブが 1 つずつあります。サーバー機に設置するコマンドは [deploy/README.md](../deploy/README.md)（英語）にあります。

## 開発に参加する

はじめに[貢献ガイド](CONTRIBUTING.md)と[行動規範](CODE_OF_CONDUCT.md)（英語）をお読みください。

## 関連リポジトリ

| リポジトリ | 内容 |
| :--- | :--- |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | パソコンとブラウザ用のクライアント |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | [play.dqmj1.wiki](https://play.dqmj1.wiki/ja/) |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | データ形式、バトル、通信プロトコル |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | ROM 用ツールと検証 |
| [playdqmj1-decomp](https://github.com/FantasmaGlad/playdqmj1-decomp) | [reverse.dqmj1.wiki](https://reverse.dqmj1.wiki/ja/) |
| [playdqmj1-music](https://github.com/FantasmaGlad/playdqmj1-music) | [music.dqmj1.wiki](https://music.dqmj1.wiki/ja/) |
| [playdqmj1-packages](https://github.com/FantasmaGlad/playdqmj1-packages) | [packages.dqmj1.wiki](https://packages.dqmj1.wiki/ja/) |
| [playdqmj1-security](https://github.com/FantasmaGlad/playdqmj1-security) | 脆弱性の報告とリリース鍵 |
| [playdqmj1-wiki](https://github.com/FantasmaGlad/playdqmj1-wiki) | [dqmj1.wiki](https://dqmj1.wiki/ja/) |

## ライセンス

MIT：[LICENSE](../LICENSE)。パッケージ画像とゲーム『ドラゴンクエストモンスターズ ジョーカー』は、このライセンスの対象外です。その権利と音楽の権利は、すべて ARMOR PROJECT、BIRD STUDIO、SQUARE ENIX、SUGIYAMA KOBO に帰属します。PlayDQMJ1 はファンによる非公式のプロジェクトであり、SQUARE ENIX とは関係ありません。各ロゴの権利は、それぞれの所有者に帰属します。

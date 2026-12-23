<p align="center">
  <img src="cover.png" width="240" alt="ドラゴンクエストモンスターズ ジョーカーのパッケージ画像">
</p>

<h1 align="center">playdqmj1-server</h1>

<p align="center">
  <a href="../README.md">English</a> · <a href="README.fr.md">Français</a> · <b>日本語</b>
</p>

<p align="center">
  PlayDQMJ1 の対戦サーバーと公開 API を 1 つの Rust バイナリにまとめたものです。
</p>

<p align="center">
  <a href="https://play.dqmj1.wiki"><b>遊ぶ</b></a> ·
  <a href="https://play.dqmj1.wiki/leaderboards">ランキング</a> ·
  <a href="https://play.dqmj1.wiki/status">稼働状況</a> ·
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

## インストール

各[リリース](https://github.com/FantasmaGlad/playdqmj1-server/releases)には、`x86_64` 用と `aarch64` 用の Linux アーカイブが 1 つずつあります（glibc 2.36 以降）。[リリース鍵](https://security.dqmj1.wiki/ja/)で署名、チェックサム、来歴を確認するコマンドは、リリースノートにあります。Debian 13 では、アーカイブ内の `deploy/README.md` に従ったあと、`playdqmj1-install server` を実行してください。

ソースからビルドする場合は次のとおりです。設定は `playdqmj1-server --help` で確認できます。

```sh
cargo install --locked --git \
  https://github.com/FantasmaGlad/playdqmj1-server \
  playdqmj1-server
```

サーバーは、[dqmj1-extract](https://github.com/FantasmaGlad/playdqmj1-reverse) がご自身の ROM から取り出した 16 個のバトル用テーブルを読み込みます。リリースにゲームのデータは含まれていません。`--server-name` は必須です。プレイヤーが開くアドレスのホスト名を指定します。ログインはすべて、この名前に対して署名されます。

```sh
dqmj1-extract tables game.nds tables
playdqmj1-server --data-dir tables \
  --server-name localhost:8080
```

既定では、ループバックインターフェースだけで待ち受けます。`/ws` と `/api/v1/` の前に TLS 対応のリバースプロキシを置き、`--trusted-proxy` で指定してください。

## セキュリティ

脆弱性は非公開で報告してください：[報告ページ](https://security.dqmj1.wiki/ja/)

## 開発に参加する

はじめに[貢献ガイド](CONTRIBUTING.md)と[行動規範](CODE_OF_CONDUCT.md)（英語）をお読みください。

## 関連リポジトリ

| リポジトリ | 内容 |
| :--- | :--- |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | パソコンとブラウザ用のクライアント |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | [play.dqmj1.wiki](https://play.dqmj1.wiki) |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | データ形式、バトル、通信プロトコル |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | ROM 用ツールと検証 |
| [playdqmj1-security](https://github.com/FantasmaGlad/playdqmj1-security) | 脆弱性の報告とリリース鍵 |
| [playdqmj1-wiki](https://github.com/FantasmaGlad/playdqmj1-wiki) | [dqmj1.wiki](https://dqmj1.wiki) |

## ライセンス

MIT：[LICENSE](../LICENSE)。パッケージ画像とゲーム『ドラゴンクエストモンスターズ ジョーカー』は、このライセンスの対象外です。その権利と音楽の権利は、すべて ARMOR PROJECT、BIRD STUDIO、SQUARE ENIX、SUGIYAMA KOBO に帰属します。PlayDQMJ1 はファンによる非公式のプロジェクトであり、SQUARE ENIX とは関係ありません。

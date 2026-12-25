<!-- i18n-sync: v19 -->

# Pseudolife-MCP

[英語版 README(正典)](../../README.md) — 同期バージョン: v19 (2026-12-24)

**Claude Code、Codex、その他の MCP クライアントに永続的な長期メモリを提供します。**

コーディングエージェントに、セッションをまたいで保持される長期メモリを与える MCP サーバーです。コンテキストの圧縮や新しいタスクの開始を経ても記憶は失われません。コーディングエージェントが知性であり、このサーバーはそのディスク上のメモリという位置づけです。

提供する機能:

- **正直に忘れる連想メモリ** — 密ベクトル検索と語彙検索を組み合わせたハイブリッド検索で順位付けするフラットな類似度ストアです。競合検出は、以前のソースノートを保持したまま更新の可能性がある内容を受け入れます。ノート全体の置き換えは明示的に行います。
- **雰囲気ではなく正準的なファクト** — `entity.attribute` スロットごとに *現在の* 値は 1 つだけ(複数の値を同時に保持できるスロットの場合はメンバー集合)。訂正は黙って上書きするのではなく明示的に置き換え、完全なバージョン履歴が保持されます。
- **ドリーム(Dreams)** — ユーザーが離席している間に、抽出器がメモリストリームを正準的なファクトとナレッジグラフへ統合します。
- **自身の作業から得る教訓** — 成功、行き詰まり、そしてユーザーからの訂正が「やるべきこと・避けるべきこと」のガイダンスとなり、毎回のセッション開始時に提示されます。
- **思考の様子を観察できる Web コンソール** — Cortex Console では、メモリストリーム、ファクト履歴、ナレッジグラフのアトラス、セッションのエピソード、ドキュメント RAG を閲覧できます。

## クイックスタート

推奨はインストーラーです。選んだドリーム抽出器とともに Docker バンクを構築し、ネイティブの `pseudolife-mcp` クライアントを通じてコーディングエージェントを接続します。このクライアント自体はホストに Python を必要としません:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

何を尋ね、何を構築するかは、下の「永続ティア」の節にあります。

あとは、コーディングエージェントで *「ステージングのマシンは haze-02 だと覚えておいて」* と伝えるだけです。数日後の新しいセッションで *「ステージングはどのマシン?」* と尋ねれば、メモリから答えが返ってきます。すべての内容は `http://127.0.0.1:8765/ui/` の Cortex Console で閲覧できます。

lite ティア(組み込みの PostgreSQL バンクを持ち、Docker を使わない pip パッケージ)は廃止されました。lite バンクがまだ残っているマシンでは、インストーラーが処理を拒否します。先に [lite バンクを Docker へ移行する](../guide/configuration.md#move-a-lite-bank-to-docker) の手順でそのバンクを移行してください。停止したバンクをバックアップし、新しい Docker バンクに復元します。

### 永続ティア — Docker

長期運用するバンク向けに、同梱の抽出器、外部ボリューム、ヘルスチェック付きのサービス群、バックアップ/ロールバックのしくみを備えています。Docker と、MCP 対応のコーディングエージェントが少なくとも 1 つ必要です。インストーラーは Claude Code、Claude Desktop、Codex、Gemini CLI、Google Antigravity を登録し、それ以外のエージェントにはそのまま貼り付けて使える設定が提供されます。クローンから最初の記憶までコマンド 1 つで到達できます:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
# Codex: add --client codex / -Client codex
# Both:  add --client both  / -Client both
# Gemini: add --client gemini — or several: --client claude,codex,gemini
# Other MCP agents (Cursor, Windsurf, Zed, ...): --client generic
```

インストーラーは前提条件をチェックし(不足があれば、そのまま実行できる修正コマンドを 1 行で表示します)、どのドリーム抽出器を使うかを尋ねます — Max プランで利用する Claude モデル(最も軽量なインストール)、その Claude シムに同梱のローカルモデルを自動フォールバックとして組み合わせる構成、ChatGPT プランで OpenAI モデルを使う同様の 2 構成(Codex CLI 経由)、指定した任意の OpenAI 互換サーバーを使う同様の 2 構成、あるいはプランを一切必要としない同梱のローカルモデル単体、という選択肢から選べます。その後スタックを起動し、選択したクライアントの接続を設定し(フックの仕組みを持つクライアントへのセッションフックの設定と、MCP トランスポートの登録)、デーモンのヘルスチェックを行います。冪等なので、いつでも再実行できます。`--extractor <mode>` で抽出器の構成を切り替えられます。

Claude Code が選択したクライアントに含まれている場合、インストーラーは Claude Code の**プラグイン**も追加します(`--claude-plugin skip` / `-ClaudePlugin skip` で追加しないようにできます)。プラグインのメモリ用セッション開始フック(検証済みの Codex フックが実行するのも同じフックです)は、メモリループのガイダンスを凝縮したコアと、分量に上限のあるライブブリーフィングを提供します。プラグインはさらに、プロンプトごとのリマインダーと、`/dream`・`/memory-status` コマンドも追加します。プラグインがない場合は、インストーラーが書き込む Claude Code の `settings.json` フックは、セッション開始時にコンパクトなブリーフィングを、メモリが変化したときにはターンごとのメモを届けます。デフォルトでは、どちらもメモリループのガイダンス全文は提供しません。全文が必要な場合は、`examples/CLAUDE.memory.md` をお使いの `CLAUDE.md` または `AGENTS.md` に追記してください。MCP サーバー自体はインストーラーが登録するため、プラグインがツールを二重に登録することはありません。プラグインを手動で追加するには、Claude Code 内で次を実行します:

```
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Codex — インストーラーのデフォルト(シムモード)は、Claude 向けと同じ stdio シムを配線し、Docker のティアでは `PSEUDOLIFE_MCP_NO_SPAWN=1` を設定したままにします。これにより、Codex セッションは同時に動いている Claude セッションのエピソードを引き継ぐのではなく、自分自身の識別情報を持てるようになります。具体的なコマンド、直接 HTTP 接続する代替手段、デフォルト以外のポートやトークンについては、[README — コーディングエージェントへの接続](../../README.md#wire-into-your-coding-agent) を参照してください。

## 仕組み

エージェントは作業しながら主張を 1 件ずつ保存します(`memory_store`、`memory_fact_set`)。セッションの合間には、**ドリーム**がストリームを正準的なファクト、グラフのリレーション、手続き的な教訓へと蒸留します。セッションフックがインストールされている環境(Claude Code のプラグイン、インストーラーが書き込む Claude Code の `settings.json` フック、または検証済みの Codex フック)では、新しいセッションの開始時に、ブリーフィングが「メモリが確信を持てていない点」「過去の作業から得た教訓」「前回の作業の続き」を注入します(プラグインのフックは、再開または圧縮されたセッションには、代わりにそれを指す短いポインターを渡します)。インストーラーは Gemini CLI やその他の MCP エージェントにはこうしたフックを設定しないため、これらの構成ではブリーフィングは提供されません。ただし、MCP サーバー自体の短い指示は、引き続きタスク開始時にメモリを検索するようエージェントに求めます。検索は連想ストアに対するセマンティック検索と正準ファクトストアを組み合わせるため、訂正済みの回答が古い回答に勝ちます。

## ドキュメント(英語)

正典であり常に最新のドキュメントは英語版です:

- [README](../../README.md) — インストール、接続、ツール、トラブルシューティングの全詳細
- [更新](../../README.md#updating) — インストーラーの移行、クライアントの更新、セッションの再起動について説明します
- [設定](../guide/configuration.md) · [リトリーバル](../guide/retrieval.md)
  · [ドリーミング](../guide/dreaming.md) · [エピソード](../guide/episodes.md)
  · [メモリモデル](../guide/memory-model.md) · [ベンチマーク](../guide/benchmarks.md)

このページは翻訳された導入ページであり、冒頭に記載したバージョン時点の英語版 README と同期しています。内容に相違がある場合は、英語版ドキュメントが正となります。

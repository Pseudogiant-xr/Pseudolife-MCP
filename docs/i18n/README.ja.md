<!-- i18n-sync: v23 -->

# Pseudolife-MCP

[英語版 README(正典)](../../README.md) — 同期バージョン: v23 (2027-01-02)

**すべてのコーディングエージェントが共有する、ひとつの長期メモリ。あなた自身のコンピューター上で動きます。**

Pseudolife-MCP は、Claude Code、Codex、その他の MCP クライアントに、それぞれが読み書きできる単一のメモリを提供します。あるエージェントが学んだことを、別のエージェントが後から知ることができます。新しいセッションでも、コンテキストの圧縮の後でも、再起動の後でも同じです。あなた自身のマシンの Docker 上で動作し、毎日コーディングエージェントを使っていて、同じプロジェクトをエージェントごとに何度も説明することにうんざりしている人のためのものです。

## 例

Claude Code で:

> ステージングサーバーは haze-02 で、デプロイは毎週火曜日に行うことを覚えておいて

Claude Code はこのノートを `memory_store` ツールで保存します。その後、Codex で:

> ステージングサーバーはどれ?

Codex は `memory_search` を呼び出し、Claude Code が書いたノートを見つけて、`haze-02` と答えます。

エージェントが保存や検索を行うのは、そうするように指示されているからです。インストーラーは、各エージェントが対応している方法に応じて、フック、常設の指示、またはサーバー自身の短い指示を通じて、その手引きをエージェントに渡します。それでもモデルが手順を飛ばすことはあるため、実際に何が保存されたかは Web コンソールで確認できます。

## かかるコスト

Pseudolife-MCP は無料のオープンソースソフトウェアです(Apache-2.0)。必要なのはディスクとメモリで、プライバシーについてひとつ決めていただくことがあります。

Pseudolife はバックグラウンドで、エージェントが保存したノートを現在の事実へとまとめます。これを「ドリーミング」(dreaming)と呼びます。ドリーミングを行うモデルがコストの大部分を占め、インストーラーがどれを使うかを尋ねます:

- **Docker 内のローカルモデル**(デフォルト)。コンピューターの外には何も出ませんが、はるかに多くのディスクとメモリが必要です。
- **プロバイダーのモデル**。すでにサインインしている CLI を通じて使います。インストールはずっと軽くなりますが、保存したノートはそのプロバイダーに送られ、そこで事実にまとめられます。

どちらの場合も、メモリはあなた自身のマシン上の、Docker 内の PostgreSQL に保存されます。インストールの前に、ディスク、メモリ、時間の数値を読んでください: [What it costs](../../README.md#what-it-costs)。

## クイックスタート

Docker、git、そして MCP に対応したコーディングエージェントが少なくともひとつ必要です。メモリバンクを動かすマシンには、64 ビットの Intel、AMD または ARM プロセッサ (Windows では Intel または AMD) が必要です: [必要なもの](../../README.md#what-it-needs)。Linux または macOS では:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

Windows では、PowerShell 7 で:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

`sudo` は使わず、自分のユーザーで実行してください。インストーラーは、メモリバンクをどこに置くか、どのエージェントを接続するかを尋ね、マシンを確認してから、どのモデルでドリーミングを行うかを尋ねます。足りないものがあれば、そこで止まって対処方法を示します。インストーラーはいつでも再実行できます。回答とメモリは保持されます。

## 動作を確認する

新しいターミナルを開いて、次を実行します:

```bash
pseudolife-mcp doctor
```

出力されるレポートに `"ok": true` が含まれているはずです。次に、あるエージェントで新しいセッションを開始し、*「ステージングサーバーは haze-02 だと覚えておいて」*と伝えます。別のセッションを開始し(2 つのエージェントを接続した場合は 2 つ目のエージェントで)、*「ステージングサーバーはどれ?」*と尋ねます。`pseudolife-mcp console` を実行するとブラウザーで Cortex Console が開き、そこでノートを確認できます。

手順が失敗した場合: [Troubleshooting](../guide/troubleshooting.md)。

## 削除する方法

`pseudolife-mcp uninstall` は、削除するものと残すものを表示し、一度だけ確認します。メモリは残ります: [Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife)。

## ドキュメント(英語)

正典であり常に最新のドキュメントは英語です:

- [README](../../README.md): コスト、インストール、確認、その他の機能、測定結果
- [Install and move](../guide/install-and-move.md) · [Tools](../guide/tools.md)
  · [The Cortex Console](../guide/console.md) · [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) · [Configuration](../guide/configuration.md)
  · [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md)
  · [Episodes](../guide/episodes.md) · [Memory model](../guide/memory-model.md)
  · [Benchmarks](../guide/benchmarks.md)

このページは翻訳された導入ページであり、冒頭に記載したバージョン時点の英語版 README と同期しています。内容に相違がある場合は、英語版ドキュメントが正となります。

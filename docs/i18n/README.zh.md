<!-- i18n-sync: v23 -->

# Pseudolife-MCP

[英文版 README](../../README.md) · 已同步:v23 (2027-01-02)

**你所有的编码智能体共用的一份长期记忆,就在你自己的电脑上。**

Pseudolife-MCP 为 Claude Code、Codex 以及其他 MCP 客户端提供同一份记忆,每个智能体都可以读写。一个智能体学到的东西,另一个智能体之后也会知道:在新的会话里、在上下文压缩之后、在重启之后都是如此。它在你自己机器上的 Docker 中运行,适合每天都在使用编码智能体、已经厌倦向每个智能体反复解释同一个项目的人。

## 一个例子

在 Claude Code 中:

> 记住我们的预发布服务器是 haze-02,部署在每周二进行

Claude Code 用 `memory_store` 工具保存这条笔记。之后,在 Codex 中:

> 预发布服务器是哪一台?

Codex 调用 `memory_search`,找到 Claude Code 写下的笔记,并回答 `haze-02`。

智能体之所以会保存和搜索,是因为有人告诉它这样做:安装程序会根据各个智能体所支持的方式,通过钩子(hooks)、常驻指令或服务器自带的简短说明,把这份指引交给每个智能体。模型仍然可能跳过某一步,所以 Web 控制台会让你看到实际保存了什么。

## 它的代价

Pseudolife-MCP 是免费的开源软件(Apache-2.0)。它的代价是磁盘和内存,并且需要你就隐私做出一个决定。

Pseudolife 会在后台把智能体保存的笔记整理成当前的事实。它把这个过程称为“做梦”(dreaming)。负责做梦的模型占了大部分代价,安装程序会问你要用哪一种:

- **Docker 中的本地模型**(默认)。任何内容都不会离开你的电脑,但它需要多得多的磁盘和内存。
- **某个提供商的模型**,通过你已经登录的 CLI 调用。这样安装要轻得多,但你保存的笔记会发送给该提供商,由它整理成事实。

无论哪种方式,你的记忆都保存在你自己的机器上,存放在 Docker 中的 PostgreSQL 里。安装之前,请先阅读磁盘、内存和时间的具体数字:[What it costs](../../README.md#what-it-costs)。

## 快速开始

你需要 Docker、git,以及至少一个支持 MCP 的编码智能体。运行记忆库的机器必须使用 64 位的 Intel、AMD 或 ARM 处理器(Windows 上须为 Intel 或 AMD):[所需条件](../../README.md#what-it-needs)。在 Linux 或 macOS 上:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

在 Windows 上,使用 PowerShell 7:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

请以你自己的用户身份运行,不要使用 `sudo`。安装程序会先问记忆库放在哪里、要连接哪些智能体,然后检查这台机器,再问由哪个模型做梦。如果缺少什么,它会停下来并指出解决办法。你随时可以再次运行它:它会保留你的回答和你的记忆。

## 检查它是否正常工作

打开一个新的终端并运行:

```bash
pseudolife-mcp doctor
```

它会输出一份报告,其中应包含 `"ok": true`。然后在一个智能体中开启新会话,对它说*“记住我们的预发布服务器是 haze-02”*。再开启另一个会话(如果你连接了两个智能体,就换用第二个),并问*“预发布服务器是哪一台?”*。`pseudolife-mcp console` 会在浏览器中打开 Cortex Console,你可以在那里看到这条笔记。

如果某一步失败:[Troubleshooting](../guide/troubleshooting.md)。

## 如何移除

`pseudolife-mcp uninstall` 会显示将移除什么、保留什么,并只询问一次。你的记忆会保留:[Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife)。

## 文档(英文)

权威且始终保持最新的文档为英文:

- [README](../../README.md):代价、安装、检查、其他功能、实测结果
- [Install and move](../guide/install-and-move.md) · [Tools](../guide/tools.md)
  · [The Cortex Console](../guide/console.md) · [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) · [Configuration](../guide/configuration.md)
  · [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md)
  · [Episodes](../guide/episodes.md) · [Memory model](../guide/memory-model.md)
  · [Benchmarks](../guide/benchmarks.md)

本页是面向中文读者的翻译版引言,已同步至上方标注版本的英文 README;如两者内容存在出入,以英文文档为准——英文文档是权威版本。

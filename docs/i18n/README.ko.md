<!-- i18n-sync: v22 -->

# Pseudolife-MCP

[영어 원본 README](../../README.md)와 동기화된 버전: v22 (2026-12-31)

**모든 코딩 에이전트가 함께 쓰는 하나의 장기 메모리, 내 컴퓨터에서.**

Pseudolife-MCP는 Claude Code, Codex, 그리고 그 밖의 MCP 클라이언트에게
각자가 읽고 쓰는 하나의 메모리를 제공합니다. 한 에이전트가 알게 된 것을
다른 에이전트가 나중에 알게 됩니다. 새 세션에서도, 컨텍스트 압축 뒤에도,
재시작 뒤에도 마찬가지입니다. 내 컴퓨터의 Docker에서 실행되며, 매일 코딩
에이전트와 일하면서 같은 프로젝트를 에이전트마다 다시 설명하는 데 지친
사람을 위한 것입니다.

## 예시

Claude Code에서:

> 우리 스테이징 서버는 haze-02이고 배포는 화요일마다 나간다는 걸 기억해 줘

Claude Code는 이 노트를 `memory_store` 도구로 저장합니다. 나중에
Codex에서:

> 스테이징 서버가 어느 거지?

Codex는 `memory_search`를 호출해 Claude Code가 쓴 노트를 찾고 `haze-02`라고
답합니다.

에이전트가 저장하고 검색하는 것은 그렇게 하라는 안내를 받았기 때문입니다.
설치 프로그램은 에이전트가 지원하는 방식에 따라 훅, 상시 지침, 또는 서버
자체의 짧은 지침으로 각 에이전트에게 그 안내를 전달합니다. 그래도 모델이
단계를 건너뛸 수 있으므로, 실제로 무엇이 저장되었는지는 웹 콘솔에서 확인할
수 있습니다.

## 비용

Pseudolife-MCP는 무료 오픈 소스입니다(Apache-2.0). 디스크와 메모리가
들고, 개인정보에 관해 한 가지를 결정해야 합니다.

Pseudolife는 백그라운드에서 에이전트가 저장한 노트를 현재의 사실로
정리합니다. 이것을 드리밍(dreaming)이라고 부릅니다. 드리밍을 하는 모델이
비용의 대부분을 차지하며, 설치 프로그램이 어떤 것을 쓸지 묻습니다.

- **Docker 안의 로컬 모델**(기본값). 아무것도 컴퓨터 밖으로 나가지
  않지만, 훨씬 많은 디스크와 메모리가 필요합니다.
- **제공업체의 모델**. 이미 로그인해 둔 CLI를 통해 사용합니다. 설치가 훨씬
  가볍지만, 저장한 노트가 그 제공업체로 전송되고 거기서 사실로
  정리됩니다.

어느 경우든 메모리는 내 컴퓨터의 Docker 안 PostgreSQL에 저장됩니다.
설치하기 전에 디스크, 메모리, 시간에 관한 수치를 읽어 보세요:
[What it costs](../../README.md#what-it-costs).

## 빠른 시작

Docker, git, 그리고 MCP를 지원하는 코딩 에이전트가 하나 이상 필요합니다.
메모리 뱅크를 실행하는 컴퓨터에는 64비트 Intel, AMD 또는 ARM 프로세서가
있어야 합니다(Windows에서는 Intel 또는 AMD):
[필요한 것](../../README.md#what-it-needs). Linux 또는 macOS에서:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

Windows에서는 PowerShell 7에서:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

`sudo` 없이 본인 계정으로 실행하세요. 설치 프로그램은 메모리 뱅크를 어디에
둘지, 어떤 에이전트를 연결할지 묻고, 컴퓨터를 점검한 다음, 어떤 모델이
드리밍을 할지 묻습니다. 빠진 것이 있으면 멈추고 해결 방법을 알려 줍니다.
언제든지 다시 실행할 수 있으며, 답변과 메모리는 그대로 유지됩니다.

## 동작 확인

새 터미널을 열고 다음을 실행합니다:

```bash
pseudolife-mcp doctor
```

출력되는 보고서에 `"ok": true`가 들어 있어야 합니다. 그런 다음 한
에이전트에서 새 세션을 시작하고 *"우리 스테이징 서버는 haze-02라는 걸
기억해 줘"*라고 말합니다. 다른 세션을 시작해(에이전트를 두 개 연결했다면
두 번째 에이전트에서) *"스테이징 서버가 어느 거지?"*라고 묻습니다.
`pseudolife-mcp console`을 실행하면 브라우저에서 Cortex Console이 열리고,
거기서 그 노트를 볼 수 있습니다.

단계가 실패하면: [Troubleshooting](../guide/troubleshooting.md).

## 제거하는 방법

`pseudolife-mcp uninstall`은 무엇을 제거하고 무엇을 남기는지 보여 주고 한 번만
묻습니다. 메모리는 그대로 남습니다:
[Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife).

## 문서 (영어)

기준이 되며 항상 최신인 문서는 영어로 되어 있습니다:

- [README](../../README.md): 비용, 설치, 확인, 그 밖의 기능, 측정 결과
- [Install and move](../guide/install-and-move.md) ·
  [Tools](../guide/tools.md) · [The Cortex Console](../guide/console.md) ·
  [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) ·
  [Configuration](../guide/configuration.md) ·
  [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md) ·
  [Episodes](../guide/episodes.md) ·
  [Memory model](../guide/memory-model.md) ·
  [Benchmarks](../guide/benchmarks.md)

이 페이지는 영어 README를 번역한 소개 문서로, 위에 명시된 버전을 기준으로
동기화되어 있습니다. 내용이 서로 다를 경우 영어 문서가 기준입니다.

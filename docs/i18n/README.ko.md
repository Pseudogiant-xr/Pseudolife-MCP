<!-- i18n-sync: v19 -->

# Pseudolife-MCP

[영어 원본 README](../../README.md)와 동기화된 버전: v19 (2026-12-24)

**Claude Code, Codex, 그리고 그 밖의 MCP 클라이언트를 위한 영구적인 장기 메모리.**

코딩 에이전트에게 세션을 넘나들며 유지되는 장기 메모리를 제공하는 MCP 서버입니다 —
컨텍스트 압축과 새로운 작업에도 살아남습니다. 코딩 에이전트가 지능이고, 이 서버는
디스크에 저장되는 그 메모리입니다.

제공하는 기능:

- **정직하게 잊어버리는 연상 메모리** — 밀집 벡터 검색과 어휘 검색을 결합한
  하이브리드 검색으로 순위를 매기는 평면적인 유사도 저장소입니다. 이전 출처
  노트를 보존하면서 잠재적 업데이트를 받아들이는 충돌 탐지를 갖추고 있으며,
  노트 전체를 대체하는 작업은 명시적으로 수행됩니다.
- **막연한 느낌이 아닌 정규화된 사실** — `entity.attribute` 슬롯마다 하나의
  *현재* 값만 유지합니다(다만 여러 값이 동시에 존재할 수 있는 슬롯은 멤버
  집합으로 유지합니다). 수정은 조용히 덮어쓰는 대신 이전 값을 대체(supersede)하며,
  전체 버전 이력은 그대로 보존됩니다.
- **드림(Dreams)** — 자리를 비운 사이, 추출기(extractor)가 메모리 스트림을
  정규화된 사실과 지식 그래프로 통합합니다.
- **스스로의 작업에서 얻는 교훈** — 성공, 막다른 시도, 그리고 사용자의 수정
  사항이 매 세션 시작 시 제시되는 해야 할 것/피해야 할 것 가이드로 축적됩니다.
- **생각의 흐름을 지켜보는 웹 콘솔** — Cortex Console: 메모리 스트림, 사실
  이력, 지식 그래프 아틀라스, 세션 에피소드, 문서 RAG를 제공합니다.

## 빠른 시작

권장 경로는 설치 스크립트입니다. 선택한 드림 추출기와 함께 Docker 뱅크를
구성하고, 네이티브 `pseudolife-mcp` 클라이언트(그 자체로는 호스트에 Python이
필요 없음)로 코딩 에이전트를 연결합니다:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

무엇을 묻고 무엇을 구성하는지는 아래 "영구 보존 티어" 절에 있습니다.

이후 코딩 에이전트에서 *"내 스테이징 박스는 haze-02라고
기억해줘"*라고 말하면 — 며칠 후 새 세션에서 *"스테이징 박스가 뭐였지?"*라고
물었을 때 메모리에서 답을 가져옵니다. Cortex Console
(`http://127.0.0.1:8765/ui/`)에서 모든 내용을 둘러볼 수 있습니다.

lite 티어(내장형 PostgreSQL 뱅크를 쓰고 Docker가 필요 없는 pip 패키지)는
폐지되었으며, 설치 스크립트는 lite 뱅크가 남아 있는 머신을 거부합니다. 먼저
[lite 뱅크를 Docker로 옮기기](../guide/configuration.md#move-a-lite-bank-to-docker)로
그 뱅크를 옮기세요. 멈춘 뱅크를 백업한 뒤 새 Docker 뱅크로 복원합니다.

### 영구 보존 티어 — Docker

장기간 운영되는 뱅크(bank)를 원한다면: 번들 추출기, 외부
볼륨, 상태 점검이 적용된 서비스, 백업/롤백 도구가 포함됩니다. Docker와
MCP를 지원하는 코딩 에이전트가 최소 하나 필요합니다. 설치 프로그램은 Claude Code,
Claude Desktop, Codex, Gemini CLI, Google Antigravity를 등록하며, 그 외의
에이전트에는 바로 붙여넣을 수 있는 설정을 제공합니다. 클론부터 첫 메모리 저장까지 명령
한 줄이면 충분합니다:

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

설치 스크립트는 필수 구성 요소를 점검하고(누락된 항목이 있으면 정확한 해결
명령을 한 줄로 출력합니다), 어떤 드림 추출기를 사용할지 묻습니다 — Max 플랜을
통한 Claude 모델(가장 가벼운 설치), 번들 로컬 모델을 자동 폴백으로 사용하는
Claude shim, ChatGPT 플랜에서 OpenAI 모델을 쓰는 같은 두 가지 구성(Codex
CLI 경유), 직접 지정한 OpenAI 호환 서버를 쓰는 같은 두 가지 구성, 또는 플랜이
전혀 필요 없는 번들 로컬 모델 단독 중에서 고를 수 있습니다. 그런 다음 스택을 띄우고, 선택한 클라이언트를 연결하며(훅 시스템이
있는 클라이언트의 세션 훅 설치와 MCP 전송 등록), 데몬 상태를 점검합니다.
멱등적(idempotent)으로 동작하므로 언제든 다시 실행해도 안전하며,
`--extractor <mode>`로 추출기 설정을 전환할 수 있습니다.

Claude Code가 선택된 클라이언트에 포함되면, 설치 스크립트는 Claude Code
**플러그인**도 함께 추가합니다(`--claude-plugin skip` / `-ClaudePlugin skip`으로
제외할 수 있습니다). 플러그인의 메모리 세션 시작 훅(검증된 Codex 훅이 실행하는
것도 같은 훅입니다)은 메모리 루프 안내의 간결한 핵심과 분량이 제한된 실시간
브리핑을 제공합니다. 플러그인은 여기에 더해 프롬프트별 리마인더와
`/dream` + `/memory-status` 명령도 추가합니다. 플러그인이 없으면 설치 스크립트가
작성하는 Claude Code `settings.json` 훅이 세션 시작 시 간결한 브리핑을, 메모리가
바뀌었을 때는 턴마다 알림을 전달합니다. 기본적으로 어느 쪽도 메모리
루프 안내 전문을 제공하지는 않습니다: 전문이 필요하면
`examples/CLAUDE.memory.md`를 `CLAUDE.md` 또는 `AGENTS.md`에 덧붙이세요. MCP
서버 자체는 설치 스크립트가 등록하므로, 플러그인이 도구를 이중으로 등록하는
일은 없습니다. 플러그인을 직접 추가하려면 Claude Code 안에서 다음을 실행하세요:

```
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Codex — 설치 스크립트의 기본값(shim 모드)은 Claude에 사용하는 것과 동일한
stdio shim을 연결하며, Docker 티어에서 `PSEUDOLIFE_MCP_NO_SPAWN=1`을 설정해
Codex 세션이 동시에 실행 중인 Claude 세션의 에피소드를 물려받지 않고 자신만의
정체성(identity)을 갖도록 합니다. 정확한 명령어, 직접 HTTP로 연결하는 대안,
기본값이 아닌 포트/토큰 설정은
[README — 코딩 에이전트에 연결하기](../../README.md#wire-into-your-coding-agent)
문서를 참고하세요.

## 동작 방식

에이전트는 작업하면서 한 번에 하나씩 주장(claim)을 저장합니다(`memory_store`,
`memory_fact_set`). 세션 사이에는 **드림**(dream)이 스트림을 정규화된
사실, 그래프 관계, 절차적 교훈으로 압축합니다. 세션 훅이 설치된 환경(Claude Code
플러그인, 설치 스크립트가 작성하는 Claude Code `settings.json` 훅, 또는 검증된
Codex 훅)에서는 새 세션을 시작할 때 브리핑이 메모리가 확신하지 못하는 부분, 과거
작업에서 얻은 교훈, 그리고 지난번에 멈춘 지점을 주입합니다(플러그인의 훅은 재개되었거나 압축된
세션에 그 대신 그 브리핑을 가리키는 더 짧은 안내를 제공합니다). 설치 스크립트는
Gemini CLI나 그 밖의 MCP 에이전트에는 이러한 훅을 설정하지 않으므로 이러한 구성에서는
브리핑이 제공되지 않습니다.
다만 MCP 서버 자체의 짧은 지침은 여전히 작업 시작 시 메모리를 검색하도록
에이전트에 요청합니다.
검색(retrieval)은 연상 저장소에 대한 의미 기반 검색과 정규화된 사실 저장소를
결합하므로, 수정된 답변이 오래된 답변을 이깁니다.

## 문서 (영어)

정본이자 항상 최신 상태로 유지되는 문서는 영어로 제공됩니다:

- [README](../../README.md) — 전체 설치, 연결 방법, 도구, 문제 해결
- [업데이트](../../README.md#updating) — 설치 프로그램 마이그레이션, 클라이언트 새로 고침, 세션 재시작을 다룹니다
- [설정](../guide/configuration.md) · [검색](../guide/retrieval.md)
  · [드리밍](../guide/dreaming.md) · [에피소드](../guide/episodes.md)
  · [메모리 모델](../guide/memory-model.md) · [벤치마크](../guide/benchmarks.md)

이 페이지는 영어 README를 번역한 소개 문서로, 아래에 명시된 버전을 기준으로
동기화되어 있습니다. 내용이 서로 다를 경우 영어 문서가 기준입니다.

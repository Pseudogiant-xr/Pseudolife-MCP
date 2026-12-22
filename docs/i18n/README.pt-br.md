<!-- i18n-sync: v19 -->

# Pseudolife-MCP

[README original em inglês](../../README.md) — sincronizado: v19 (2026-12-23)

**Memória de longo prazo persistente para Claude Code, Codex e outros clientes MCP.**

Um servidor MCP que dá a agentes de codificação uma memória de longo prazo
que persiste entre sessões — sobrevivendo a compactações de contexto e a
novas tarefas. Seu agente de codificação é a inteligência; este servidor é
a memória dele em disco.

O que você ganha:

- **Memória associativa com esquecimento honesto** — um armazenamento
  plano por similaridade, ranqueado por recuperação híbrida densa e
  lexical, com detecção de conflitos que admite possíveis atualizações
  preservando as notas de origem anteriores; a substituição de uma nota
  inteira é explícita.
- **Fatos canônicos, não achismos** — um valor *atual* por slot
  `entity.attribute` (ou um conjunto de membros, para slots que armazenam
  muitos valores simultâneos); correções fazem supersessão em vez de
  sobrescrever silenciosamente, e o histórico completo de versões é
  preservado.
- **Sonhos** — enquanto você está fora, um extrator consolida o fluxo de
  memória em fatos canônicos e em um grafo de conhecimento.
- **Lições do próprio trabalho** — sucessos, becos sem saída e suas
  correções viram orientações do tipo "faça"/"evite" exibidas no início
  de cada sessão.
- **Um console web para observar o raciocínio** — o Cortex Console: fluxo
  de memória, histórico de fatos, atlas do grafo de conhecimento,
  episódios de sessão e RAG de documentos.

## Início rápido

O caminho recomendado é o instalador. Ele configura um banco de memória em
Docker com o extrator de sonhos que você escolher e conecta seus agentes de
codificação pelo cliente nativo `pseudolife-mcp`, que por si só não precisa de
Python no host:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

O que ele pergunta e o que configura está na seção Camada durável, abaixo.

Em seguida, no seu agente de codificação: *"lembre que minha
máquina de staging é haze-02"* — e, em uma sessão nova dias depois,
*"qual é a máquina de staging?"* recebe a resposta de volta, vinda da
memória. Navegue por tudo no Cortex Console em `http://127.0.0.1:8765/ui/`.

A camada lite (o pacote pip com um banco PostgreSQL embutido e sem
Docker) foi aposentada, e o instalador recusa uma máquina que ainda tenha
um banco lite. Migre esse banco antes, com
[Mover um banco lite para o Docker](../guide/configuration.md#move-a-lite-bank-to-docker):
ele faz backup do banco parado e o restaura no novo banco Docker.

### Camada durável — Docker

Para um banco de memória duradouro: o
extrator incluído, volumes externos, serviços com health-check e
ferramentas de backup/rollback. Requer Docker e pelo menos um agente de
codificação compatível com MCP. O instalador registra o Claude Code, o
Claude Desktop, o Codex, o Gemini CLI e o Google Antigravity; qualquer
outro recebe configuração pronta para colar. Um único comando do clone até a
primeira memória:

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

O instalador verifica os pré-requisitos (imprimindo uma linha exata de
correção para qualquer item ausente) e pergunta qual extrator de sonhos
usar — um modelo Claude via seu plano Max (a instalação mais leve), o
shim do Claude com o modelo local incluído como fallback automático, as
mesmas duas formas com um modelo OpenAI em um plano ChatGPT (via Codex
CLI), as mesmas duas formas com qualquer servidor compatível com OpenAI que
você indicar, ou apenas o modelo local incluído, que não precisa de nenhum
plano.
Em seguida, ele sobe a stack, conecta os clientes selecionados (hooks de
sessão nos clientes que têm um sistema de hooks, e o registro do
transporte MCP), e faz o health-check do daemon. Ele é idempotente: pode
ser executado novamente a qualquer momento; `--extractor <mode>` alterna
entre as configurações de extrator.

Quando o Claude Code é um dos clientes selecionados, o instalador também
adiciona o **plugin** do Claude Code (`--claude-plugin skip` /
`-ClaudePlugin skip` pula essa etapa). O hook de memória de início de sessão
do plugin — o mesmo que os hooks verificados do Codex executam — entrega
um núcleo compacto da orientação do loop de memória e um briefing ao vivo
de tamanho limitado; o plugin também adiciona lembretes a cada prompt e os
comandos `/dream` e `/memory-status`. Sem o plugin, os hooks do
`settings.json` do Claude Code gravados pelo instalador entregam um
briefing compacto no início da sessão e uma nota a cada turno quando a
memória mudou. Por padrão, nenhum dos dois entrega a orientação completa do
loop de memória: para isso, acrescente `examples/CLAUDE.memory.md` ao seu
`CLAUDE.md` ou `AGENTS.md`. O próprio servidor MCP é registrado pelo
instalador, então o plugin nunca duplica as ferramentas dele. Para
adicionar o plugin manualmente, dentro do Claude Code:

```
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Codex — o padrão do instalador (modo shim) conecta o mesmo shim stdio
usado para o Claude, mantendo `PSEUDOLIFE_MCP_NO_SPAWN=1` definido na
camada Docker para que uma sessão do Codex tenha sua própria identidade
em vez de herdar o episódio de uma sessão concorrente do Claude. Comandos
exatos, a alternativa via HTTP direto, e portas/tokens não padrão:
[README — Conectar ao seu agente de codificação](../../README.md#wire-into-your-coding-agent).

## Como funciona

O agente armazena uma afirmação de cada vez enquanto trabalha
(`memory_store`, `memory_fact_set`). Entre sessões, o **sonho** destila o
fluxo em fatos canônicos, relações de grafo e lições procedurais. Onde há
hooks de sessão instalados — o plugin do Claude Code, o hook do
`settings.json` do Claude Code gravado pelo instalador ou os hooks
verificados do Codex —, no início de uma nova sessão um briefing injeta
aquilo de que a memória não tem certeza, lições de trabalhos anteriores e
onde você parou (o hook do plugin dá, em vez disso, a uma sessão retomada ou compactada
um ponteiro mais curto para ele). O instalador não configura esses hooks
para o Gemini CLI nem para outros agentes MCP, então essas configurações
não recebem briefing;
ainda assim, as
instruções curtas do próprio servidor MCP pedem ao agente que busque na
memória ao começar uma tarefa. A recuperação combina busca
semântica sobre o armazenamento associativo com o repositório de fatos
canônicos, de modo que respostas corrigidas prevalecem sobre as
desatualizadas.

## Documentação (inglês)

A documentação canônica e sempre atualizada está em inglês:

- [README](../../README.md) — instalação completa, integração,
  ferramentas, solução de problemas
- [Atualização](../../README.md#updating) — abrange a migração do instalador, a atualização dos clientes e a reinicialização das sessões
- [Configuração](../guide/configuration.md) · [Recuperação](../guide/retrieval.md)
  · [Sonhos](../guide/dreaming.md) · [Episódios](../guide/episodes.md)
  · [Modelo de memória](../guide/memory-model.md) · [Benchmarks](../guide/benchmarks.md)

Esta página é uma introdução traduzida, sincronizada com o README em
inglês na versão indicada acima; em caso de divergência, a documentação
em inglês é a referência.

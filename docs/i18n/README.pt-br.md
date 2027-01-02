<!-- i18n-sync: v23 -->

# Pseudolife-MCP

[README original em inglês](../../README.md) — sincronizado: v23 (2027-01-02)

**Uma única memória de longo prazo que todos os seus agentes de programação compartilham, no seu próprio computador.**

O Pseudolife-MCP dá ao Claude Code, ao Codex e a outros clientes MCP uma
única memória que cada um deles lê e escreve. O que um agente aprende,
outro sabe mais tarde: em uma sessão nova, depois de uma compactação do
contexto, depois de uma reinicialização. Ele roda no Docker na sua própria
máquina, e é para quem trabalha todos os dias com agentes de programação e
está cansado de explicar o mesmo projeto a cada um deles de novo.

## Um exemplo

No Claude Code:

> lembre que o nosso servidor de staging é o haze-02 e que os deploys saem às terças-feiras

O Claude Code salva essa nota com a ferramenta `memory_store`. Mais tarde,
no Codex:

> qual é o servidor de staging?

O Codex chama `memory_search`, encontra a nota que o Claude Code escreveu e
responde `haze-02`.

Um agente salva e busca porque é instruído a fazer isso: o instalador dá
essa orientação a cada agente por meio de hooks, instruções permanentes ou
das instruções curtas do próprio servidor, conforme o que o agente
suporta. Um modelo ainda pode pular um passo, por isso o console web mostra
o que foi realmente salvo.

## Quanto custa

O Pseudolife-MCP é gratuito e de código aberto (Apache-2.0). Ele custa
disco e memória, e pede a você uma decisão sobre privacidade.

Em segundo plano, o Pseudolife transforma as notas que os agentes salvam em
fatos atuais. Ele chama isso de sonhar (dreaming). O modelo que sonha é a
maior parte do custo, e o instalador pergunta qual você quer:

- **Um modelo local no Docker** (o padrão). Nada sai do seu computador, e
  ele precisa de muito mais disco e memória.
- **Um modelo de um provedor**, por meio de uma CLI na qual você já está
  conectado. A instalação é muito mais leve, e as suas notas salvas vão
  para esse provedor, que as transforma em fatos.

Em todos os casos a sua memória fica guardada na sua própria máquina, no
PostgreSQL dentro do Docker. Leia os números de disco, memória e tempo
antes de instalar: [What it costs](../../README.md#what-it-costs).

## Início rápido

Você precisa de Docker, git e pelo menos um agente de programação
compatível com MCP. A máquina que executa o banco de memória precisa ter um
processador Intel, AMD ou ARM de 64 bits (no Windows, Intel ou AMD):
[o que é necessário](../../README.md#what-it-needs). No Linux ou no macOS:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

No Windows, no PowerShell 7:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

Execute com o seu próprio usuário, não com `sudo`. O instalador pergunta
onde fica o banco de memória e quais agentes conectar, verifica a máquina
e depois pergunta qual modelo sonha. Quando falta alguma coisa, ele para e
indica a correção. Você pode executá-lo de novo a qualquer momento: ele
mantém as suas respostas e a sua memória.

## Verificar se funciona

Abra um terminal novo e execute:

```bash
pseudolife-mcp doctor
```

Ele imprime um relatório que deve conter `"ok": true`. Depois inicie uma
sessão nova em um agente e diga *"lembre que o nosso servidor de staging é
o haze-02"*. Inicie outra sessão, em um segundo agente se você conectou
dois, e pergunte *"qual é o servidor de staging?"*.
`pseudolife-mcp console` abre o Cortex Console no seu navegador, onde você
vê a nota.

Se um passo falhar: [Troubleshooting](../guide/troubleshooting.md).

## Como remover

`pseudolife-mcp uninstall` mostra o que sai e o que fica, e pergunta uma
única vez. A sua memória fica:
[Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife).

## Documentação (inglês)

A documentação canônica e sempre atualizada está em inglês:

- [README](../../README.md): custos, instalação, verificações, o que mais
  ele faz, resultados medidos
- [Install and move](../guide/install-and-move.md) ·
  [Tools](../guide/tools.md) · [The Cortex Console](../guide/console.md) ·
  [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) ·
  [Configuration](../guide/configuration.md) ·
  [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md) ·
  [Episodes](../guide/episodes.md) ·
  [Memory model](../guide/memory-model.md) ·
  [Benchmarks](../guide/benchmarks.md)

Esta página é uma introdução traduzida, sincronizada com o README em
inglês na versão indicada acima; em caso de divergência, a documentação
em inglês é a referência.

<!-- i18n-sync: v21 -->

# Pseudolife-MCP

> Traducción del [README](../../README.md) canónico — sincronizado: v21 (2026-12-28)

**Una sola memoria a largo plazo que comparten todos tus agentes de programación, en tu propio ordenador.**

Pseudolife-MCP da a Claude Code, Codex y otros clientes MCP una única
memoria que cada uno de ellos lee y escribe. Lo que aprende un agente, otro
lo sabe más tarde: en una sesión nueva, después de una compactación del
contexto, después de un reinicio. Se ejecuta en Docker en tu propia
máquina, y es para quienes trabajan a diario con agentes de programación y
están cansados de explicar el mismo proyecto a cada uno de ellos otra vez.

## Un ejemplo

En Claude Code:

> recuerda que nuestro servidor de staging es haze-02 y que los despliegues salen los martes

Claude Code guarda esa nota con la herramienta `memory_store`. Más tarde,
en Codex:

> ¿cuál es el servidor de staging?

Codex llama a `memory_search`, encuentra la nota que escribió Claude Code y
responde `haze-02`.

Un agente guarda y busca porque se le indica que lo haga: el instalador da
esa guía a cada agente mediante hooks, instrucciones permanentes o las
breves instrucciones del propio servidor, según lo que admita el agente. Un
modelo puede saltarse un paso de todos modos, así que la consola web te
muestra lo que realmente se guardó.

## Lo que cuesta

Pseudolife-MCP es gratuito y de código abierto (Apache-2.0). Cuesta disco y
memoria, y te pide una decisión sobre la privacidad.

En segundo plano, Pseudolife convierte las notas que guardan los agentes en
hechos actuales. A esto lo llama soñar (dreaming). El modelo que sueña es
la mayor parte del coste, y el instalador te pregunta cuál quieres:

- **Un modelo local en Docker** (la opción por defecto). Nada sale de tu
  ordenador, y necesita mucho más disco y memoria.
- **Un modelo de un proveedor**, a través de una CLI en la que ya has
  iniciado sesión. La instalación es mucho más ligera, y tus notas
  guardadas van a ese proveedor, que las convierte en hechos.

En todos los casos tu memoria se guarda en tu propia máquina, en PostgreSQL
dentro de Docker. Lee las cifras de disco, memoria y tiempo antes de
instalar: [What it costs](../../README.md#what-it-costs).

## Inicio rápido

Necesitas Docker, git y al menos un agente de programación compatible con
MCP. La máquina que ejecuta el banco de memoria debe tener un procesador
Intel, AMD o ARM de 64 bits (en Windows, Intel o AMD):
[lo que necesita](../../README.md#what-it-needs). En Linux o macOS:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"
ops/install.sh
```

En Windows, en PowerShell 7:

```powershell
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)
ops\install.ps1
```

Ejecútalo con tu propio usuario, no con `sudo`. El instalador pregunta
dónde vive el banco de memoria y qué agentes conectar, comprueba la
máquina y después pregunta qué modelo sueña. Si falta algo, se detiene e
indica la solución. Puedes volver a ejecutarlo en cualquier momento:
conserva tus respuestas y tu memoria.

## Comprobar que funciona

Abre una terminal nueva y ejecuta:

```bash
pseudolife-mcp doctor
```

Imprime un informe que debe contener `"ok": true`. Después inicia una
sesión nueva en un agente y dile *«recuerda que nuestro servidor de staging
es haze-02»*. Inicia otra sesión, en un segundo agente si conectaste dos, y
pregunta *«¿cuál es el servidor de staging?»*. `pseudolife-mcp console`
abre la Cortex Console en tu navegador, donde ves la nota.

Si un paso falla: [Troubleshooting](../guide/troubleshooting.md).

## Cómo quitarlo

La desinstalación se hace a mano, y nada en ella borra tu memoria a menos
que tú lo indiques. El orden de los pasos importa:
[Remove Pseudolife](../guide/install-and-move.md#remove-pseudolife).

## Documentación (en inglés)

La documentación canónica y siempre actualizada está en inglés:

- [README](../../README.md): costes, instalación, comprobaciones, qué más
  hace, resultados medidos
- [Install and move](../guide/install-and-move.md) ·
  [Tools](../guide/tools.md) · [The Cortex Console](../guide/console.md) ·
  [Troubleshooting](../guide/troubleshooting.md)
- [Providers](../guide/providers.md) ·
  [Configuration](../guide/configuration.md) ·
  [Dreaming](../guide/dreaming.md) · [Retrieval](../guide/retrieval.md) ·
  [Episodes](../guide/episodes.md) ·
  [Memory model](../guide/memory-model.md) ·
  [Benchmarks](../guide/benchmarks.md)

Esta página es una introducción traducida, sincronizada con el README en
inglés en la versión indicada más arriba; donde difieran, la
documentación en inglés es la referencia.

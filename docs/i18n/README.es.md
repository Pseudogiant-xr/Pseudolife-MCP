<!-- i18n-sync: v19 -->

# Pseudolife-MCP

> Traducción del [README](../../README.md) canónico — sincronizado: v19 (2026-12-24)

**Memoria persistente a largo plazo para Claude Code, Codex y otros clientes MCP.**

Un servidor MCP que le da a los agentes de codificación una memoria de largo
plazo que persiste entre sesiones — sobreviviendo a las compactaciones de
contexto y a las tareas nuevas. Tu agente de codificación es la
inteligencia; este servidor es su memoria en disco.

Lo que obtienes:

- **Memoria asociativa con un olvido honesto** — un almacén plano de
  similitud ordenado mediante recuperación híbrida densa y léxica, con
  detección de conflictos que admite posibles actualizaciones y conserva
  las notas de origen anteriores; el reemplazo de una nota completa es
  explícito.
- **Hechos canónicos, no intuiciones** — un único valor *actual* por cada
  slot `entity.attribute` (o un conjunto de miembros, para los slots que
  contienen muchos valores simultáneos); las correcciones sustituyen en
  lugar de sobrescribir en silencio, y se conserva el historial completo de
  versiones.
- **Sueños** — mientras estás fuera, un extractor consolida el flujo de
  memoria en hechos canónicos y un grafo de conocimiento.
- **Lecciones de su propio trabajo** — los aciertos, los callejones sin
  salida y tus correcciones se convierten en pautas de qué hacer y qué
  evitar, que aparecen al inicio de cada sesión.
- **Una consola web para observar cómo piensa** — la Cortex Console: flujo
  de memoria, historial de hechos, atlas del grafo de conocimiento,
  episodios de sesión y RAG de documentos.

## Inicio rápido

La ruta recomendada es el instalador. Prepara un banco en Docker con el
extractor de sueños que elijas y conecta tus agentes de codificación mediante
el cliente nativo `pseudolife-mcp`, que por sí mismo no necesita Python en el
host:

```bash
git clone https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
cd Pseudolife-MCP
# Check out the newest release (master can be ahead of it):
git checkout "$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)"   # Linux / macOS
git checkout (git tag --list 'v[0-9]*' --sort=-v:refname | Select-Object -First 1)   # Windows
ops/install.sh          # Linux / macOS
ops\install.ps1         # Windows (pwsh 7+)
```

Lo que pregunta y lo que prepara está en la sección Nivel duradero, más abajo.

Luego, en tu agente de codificación: *"recuerda que mi
servidor de staging es haze-02"* — y en una sesión nueva, días después,
*"¿cuál es el servidor de staging?"* obtiene la respuesta de vuelta desde
la memoria. Explora todo en la Cortex Console en
`http://127.0.0.1:8765/ui/`.

El nivel lite (el paquete pip con un banco PostgreSQL embebido y sin
Docker) está retirado, y el instalador rechaza una máquina que aún tenga un
banco lite. Mueve antes ese banco con
[Mover un banco lite a Docker](../guide/configuration.md#move-a-lite-bank-to-docker):
hace una copia de seguridad del banco detenido y lo restaura en el nuevo
banco Docker.

### Nivel duradero — Docker

Para un banco duradero: el extractor incluido,
volúmenes externos, servicios con verificación de salud, y herramientas de
respaldo y reversión. Requiere Docker y al menos un agente de codificación
compatible con MCP. El instalador registra Claude Code, Claude Desktop,
Codex, Gemini CLI y Google Antigravity; cualquier otro recibe una
configuración lista para pegar. Un solo comando desde el clone hasta el primer
recuerdo:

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

El instalador comprueba los requisitos previos (mostrando una línea exacta
de solución para lo que falte) y pregunta qué extractor de sueños usar —
un modelo Claude a través de tu plan Max (la instalación más ligera), el
shim de Claude con el modelo local incluido como respaldo automático, las
mismas dos variantes con un modelo de OpenAI en un plan ChatGPT (vía Codex
CLI), las mismas dos variantes con cualquier servidor compatible con OpenAI
que indiques, o el modelo local incluido por sí solo, que no necesita ningún
plan. Luego
levanta la pila, conecta los clientes seleccionados (hooks de sesión en los
clientes que tienen un sistema de hooks, y el registro del transporte MCP), y
verifica el estado del daemon. Es idempotente: puedes volver a ejecutarlo
en cualquier momento; `--extractor <mode>` cambia la configuración del
extractor.

Cuando Claude Code es uno de los clientes seleccionados, el instalador
también añade el **plugin** de Claude Code (`--claude-plugin skip` /
`-ClaudePlugin skip` lo omite). El hook de memoria al inicio de sesión del
plugin — el mismo que ejecutan los hooks verificados de Codex — proporciona
un núcleo compacto de la guía del ciclo de memoria y un resumen en vivo de
tamaño acotado; el plugin también añade recordatorios en cada prompt y los
comandos `/dream` + `/memory-status`. Sin el plugin, los hooks de
`settings.json` de Claude Code que escribe el instalador entregan un resumen
compacto al inicio de la sesión y una nota en cada turno cuando la memoria
cambió. Por defecto, ninguno de los dos proporciona la guía completa del ciclo
de memoria: para eso, añade `examples/CLAUDE.memory.md` a tu `CLAUDE.md` o
`AGENTS.md`.
El propio servidor MCP lo registra el instalador, así que el plugin nunca
duplica sus herramientas. Para añadir el plugin a mano, dentro de Claude
Code:

```
/plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git
/plugin install pseudolife-memory@pseudolife-mcp
```

Codex — la opción por defecto del instalador (modo shim) conecta el mismo
shim stdio que usa para Claude, manteniendo `PSEUDOLIFE_MCP_NO_SPAWN=1`
activo en el nivel Docker para que una sesión de Codex tenga su propia
identidad en lugar de heredar el episodio de una sesión de Claude
concurrente. Los comandos exactos, la alternativa de HTTP directo y los
puertos/tokens no predeterminados:
[README — Conectar tu agente de codificación](../../README.md#wire-into-your-coding-agent).

## Cómo funciona

El agente guarda una afirmación a la vez mientras trabaja (`memory_store`,
`memory_fact_set`).
Entre sesiones, el **sueño** destila el flujo en hechos canónicos,
relaciones de grafo y lecciones de procedimiento. Donde hay hooks de
sesión instalados — el plugin de Claude Code, el hook de `settings.json`
de Claude Code que escribe el instalador o los hooks verificados de
Codex —, al inicio de una sesión nueva un resumen inyecta aquello de lo que
la memoria no está segura, las lecciones del trabajo anterior y dónde
quedaste (el hook del plugin da en su lugar a una sesión reanudada o compactada un puntero
más breve a ese resumen). El instalador no configura esos hooks para Gemini
CLI ni para otros agentes MCP, así que esas configuraciones no reciben
resumen; aun así, las breves
instrucciones del propio servidor MCP le piden al agente que busque en la
memoria al comenzar una tarea. La recuperación
combina la búsqueda semántica sobre el almacén asociativo con el almacén
de hechos canónicos, de modo que las respuestas corregidas prevalecen
sobre las obsoletas.

## Documentación (en inglés)

La documentación canónica y siempre actualizada está en inglés:

- [README](../../README.md) — instalación completa, integración,
  herramientas, solución de problemas
- [Actualización](../../README.md#updating) — incluye la migración del instalador, la actualización de clientes y el reinicio de sesiones
- [Configuración](../guide/configuration.md) · [Recuperación](../guide/retrieval.md)
  · [Sueños](../guide/dreaming.md) · [Episodios](../guide/episodes.md)
  · [Modelo de memoria](../guide/memory-model.md) · [Puntos de referencia](../guide/benchmarks.md)

Esta página es una introducción traducida, sincronizada con el README en
inglés en la versión indicada más arriba; donde difieran, la
documentación en inglés es la referencia.

---
name: "Diagrams & Data Charts"
description: "When creating architecture diagrams, flowcharts, sequence/ER diagrams, or statistical plots/charts (PNG/SVG) — read this skill first."
enabled: true
scope: "global"
tags: ["charts", "diagrams", "mermaid", "matplotlib", "visualization"]
---

# Diagrams & Data Charts

Choose the medium by how the reader will use it — the user will never name
the format ("draw the flow", "chart this"), so decide yourself:

- **Read once, inside this chat** → ephemeral **inline** rendering:
  standard Mermaid in the reply (`flowchart`, `sequenceDiagram`,
  `erDiagram`, `classDiagram`, `stateDiagram-v2`) or an inline SVG /
  interactive HTML widget via `chat.send_media` `presentation: "inline"`.
  These stay in the bubble and are NOT saved as artifacts.
- **Keep, edit, share, print** → a real file in `deliverables/` (PNG/SVG),
  delivered with `chat.send_media` `presentation: "artifact"`.

## Mermaid craft

- Quote node labels containing special characters: `id["Label (Detail)"]`;
  keep labels short — detail goes in the prose around the diagram.
- Match diagram type to the question: flowchart = process/decision,
  sequence = who-talks-to-whom over time, ER = data model, state = lifecycle.
- One diagram per idea; split a hairball into overview + detail instead of
  shrinking fonts.

## Generated charts (matplotlib / graphviz / D3)

- Toolchain via `workspace.env_info`; install in `/tmp` (`uv`/`pnpm`, shared
  cache) — never in the workspace root. Long renders auto-background after
  ~10s and wake you; don't poll.
- Render PNG at ≥200–300 DPI with `bbox_inches="tight"`, fonts ≥11pt,
  direct data labels where they aid reading, `alpha=0.25` gridlines,
  non-overlapping ticks. SVG when the output will scale (slides, docs).
- Put the insight in the title/subtitle + callouts; highlight the one series
  that matters, mute the rest. Encode with labels/position, never color
  alone (colorblind-safe palettes, pattern or direct labels as backup).
- Color choices follow the subject (see frontend-interactive skill):
  deliberate, not templated defaults.

## Verify & deliver

1. File exists, non-empty, expected dimensions (`file`/PIL check; open the
   PNG and look at it — truncation and legend collisions are common).
2. Inline visuals → `chat.send_media` `presentation: "inline"` (kind
   `mermaid`/`svg`/`interactive_html`/`image`).
3. Keepable figures/packs → `presentation: "artifact"`.
4. Always accompany with a `chat.speak` sentence saying what the reader
   should take away — the visual supports the message, never replaces it.

---
name: "Diagrams & Data Charts"
description: "When creating architecture diagrams, flowcharts, sequence/ER diagrams, or statistical plots/charts (PNG/SVG) — read this skill first."
enabled: true
scope: "global"
tags: ["charts", "diagrams", "mermaid", "matplotlib", "visualization"]
---

# Diagrams & Data Charts

## Workflow

1. **Select the right medium**:
   - For quick conceptual diagrams inside chat/Markdown: standard Mermaid (`flowchart`, `sequenceDiagram`, `erDiagram`, `classDiagram`, `stateDiagram-v2`) works natively inline. Quote node labels containing parentheses or special characters (`id["Label (Detail)"]`).
   - For downloadable, publication-grade, or data-driven visuals: generate crisp PNG or SVG images in workspace (`deliverables/<chart>.png` or `.svg`) using `python3` (`matplotlib`, `seaborn`, `graphviz`) or `node` (SVG/Canvas/D3) installed via `uv`/`pnpm` in `/tmp`.
2. **Chart & diagram visual craft**:
   - Render PNG plots at >= 200-300 DPI with generous margins (`bbox_inches="tight"`), readable fonts (`>= 11pt`), direct data labels where helpful, clean gridlines (`alpha=0.25`), and non-overlapping tick labels.
   - Highlight key insights directly in title/subtitle and callout annotations.
3. **Verify & Deliver**:
   - Verify the output file exists, is non-empty, and has expected dimensions (`file` or Python PIL check).
   - Send image deliverables via `chat.send_media` with `presentation: "inline"` for chat-contextual figures (or `"dedicated"` for standalone visual packs).

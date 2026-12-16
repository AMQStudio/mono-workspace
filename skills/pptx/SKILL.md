---
name: "Presentations (.pptx)"
description: "When creating, redesigning, or converting slide decks (.pptx) with python-pptx or PptxGenJS — read this skill first."
enabled: true
scope: "global"
tags: ["pptx", "slides", "presentation", "deck"]
---

# Presentations (.pptx)

## Workflow

1. **Choose layout & toolchain**:
   - Inspect `workspace.env_info`. Use `python3` (`python-pptx`) via `uv` or `node`/`pnpm` (`pptxgenjs`) inside `/tmp` for transient dependencies, keeping the final `.pptx` in the workspace (`deliverables/<deck>.pptx`).
2. **Slide design discipline**:
   - Use 16:9 widescreen (`13.333 x 7.5 in`).
   - Choose a cohesive 3-color palette (1 dominant dark/light ground, 1 crisp accent, 1 muted neutral) and consistent typography hierarchy (title >= 26pt bold, section headers 14-18pt, body >= 13pt).
   - Keep text scannable: max 3-5 short bullets per zone, generous whitespace, and clear visual contrast across consecutive slides (vary between hero cover, metric KPI cards, 2-column comparison, chart + insight callout, timeline).
   - Never overlap text boxes or let text overflow slide margins.
3. **Charts & visuals**:
   - Render crisp data charts (`matplotlib` or native chart objects) or diagrams (`PNG` at >= 200 DPI) and embed them with clean aspect ratios.
4. **QA & Deliver**:
   - Programmatically audit slide count, non-empty titles, bounding boxes (`left + width <= slide_width`, `top + height <= slide_height`), and if `soffice` + `pdftoppm` exist, inspect rendered slide thumbnails in `/tmp`.
   - Send the final `.pptx` via `chat.send_media` with `path` pointing to the workspace file.

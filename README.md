# Mono-Workspace

Sandboxed workspace + PDF Waist-2 (`monoharness.body.v1`) capability plugin binary `plugin-workspace` — extracted from MonoHarness `plugins/workspace`, with PDF Reader (`plugins/pdf-reader`) consolidated into this same distribution per owner decision. Gateway plugin id is `workspace` (there is no standalone `pdf-reader` plugin/config in this distribution); binary name, config (`plugins/workspace.toml` via `MONOHARNESS_PLUGIN_CONFIG`, including the `[pdf]` section), state dir (`MONOHARNESS_PLUGIN_STATE_DIR`/`MONOHARNESS_BODY_STATE_DIR`, PDF index `pdf_rag_index.json` inside it), and wire format for `workspace.*` are unchanged, and `pdf.*` keeps its capability contracts and access checks.

## Build / test

Requires sibling `Mono-SDK` (unpublished gate, see `EXTRACTION.md`):

```sh
cargo test
cargo build --release   # produces plugin-workspace
```

Offline smoke (pure NDJSON on stdout): feed a `body/discover` JSON-RPC line on stdin.

Config: `--root <path>` overrides the configured workspace root; `--body-id`, `--place` overrides available. PDF is toggled by `pdf_enabled` in `workspace.toml`; its settings live in the `[pdf]` section. Localized display copy lives in `plugin-metadata.json` (en + id). License: Apache-2.0.

## Background receipts

A long command can return a running job before it exits. The receipt and the
`bg_job_completed` event carry the same `job_id` and `origin_action_id`.
The latter comes from the Waist-2 dispatch envelope. Match both within the
originating actor and place. Promotion leaves the task open until completion
and output verification. Short synchronous commands emit no background wake.

## Extension API manifest & UI bundle

`mono.plugin.toml` declares `activation_events = ["on_startup"]`, capability metadata (`kind`, `spill`, `label`) for all 30 capabilities, event observation (`session.deleted`), and static UI contributions under `ui/`:

- `chat_panels`: `artifacts` (`ui/artifacts.html`), `files` (`ui/files.html`)
- `message_parts`: `artifact` (`ui/artifact-card.html`, namespaced by the host as `plugin:workspace/artifact`)
- `composer_actions`: `attach_artifact` (`ui/attach-artifact.html`)

The UI runs inside a sandboxed iframe (`allow-scripts`, no same-origin) and communicates with the host only via `postMessage` (`mono:invoke` / `mono:invoke_result`, `mono:context`, `mono:event`, `mono:open_panel`, `mono:insert_ref`, `mono:preview` with a blob `handle`), verifying `event.source === window.parent` on every inbound message. Previews and downloads send only the blob handle; the host fetches `GET /api/plugins/workspace/blob/{handle}`, served by the inbound Waist-2 `blob/get` method (`ws/<actor>/<rel_path>` and `artifact/<actor>/<id>`).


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

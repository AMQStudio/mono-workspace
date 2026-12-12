# Mono-Workspace

Sandboxed workspace Waist-2 (`monoagens.body.v1`) capability plugin binary `plugin-workspace` — extracted from MonoHarness `plugins/workspace`. Gateway plugin id remains `workspace`; binary name, config (`plugins/workspace.toml` via `MONOAGENS_PLUGIN_CONFIG`), state dir (`MONOAGENS_PLUGIN_STATE_DIR`/`MONOAGENS_BODY_STATE_DIR`), and wire format are unchanged.

## Build / test

Requires sibling `Mono-SDK` (unpublished gate, see `EXTRACTION.md`):

```sh
cargo test
cargo build --release   # produces plugin-workspace
```

Offline smoke (pure NDJSON on stdout): feed a `body/discover` JSON-RPC line on stdin.

Config: `--root <path>` overrides the configured workspace root; `--body-id`, `--place` overrides available. License: Apache-2.0.

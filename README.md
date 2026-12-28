# Athena

A lightweight, fast, modular, BYOK (Bring Your Own Key) AI coding harness written in **Rust**, with a `ratatui` terminal cockpit (`athena chat`) and a **Tauri v2** desktop window (`apps/agent-window`).

## Highlights

- **Fast single binary:** `athena --help` cold startup in **< 5ms** (pure-Rust `rustls` networking, zero OpenSSL/`native-tls`).
- **Model-agnostic role routing:** Configure `coder`, `scout`, `escalate`, `verify`, `vision`, and `btw` via `athena.toml` (OpenRouter, Anthropic, OpenAI-compatible, Gemini, Groq, Ollama, or custom providers).
- **Cache-preserving context engine:** Sacred prefix pinning, reversible `.athena/sessions/<id>/blobs/` artifact storage (`read_blob`), RTK log minification, high-water checkpoint compaction, and cross-turn duplicate-read blocking.
- **Lazy tool groups & on-demand LSP:** Lean core toolset at startup with `load_tools` activation and per-language LSP diagnostics (`crates/athena-lsp`).
- **Security by default:** Secret-file denylist (`.env`, `*.pem`, `*.key`, `id_rsa*`, etc.), workspace path-jail validation, tiered HITL permission prompts, and OS Keychain (`keyring`) secret storage in the desktop window.
- **Desktop Window (`apps/agent-window`):** Tauri v2 + React 19 + Tailwind CSS v4 with the Odyssey Cream + Botanical Green design system (`odyssey-light` & `odyssey-dark`), streaming `Channel<AgentEvent>`, inline HITL dock, multimodal composer, Inspector drawer, Monitor, Extensions, and Settings views.

## Workspace Layout

```text
athena/
├── crates/
│   ├── athena-types/        # Shared types, config schema, AgentEvent protocol
│   ├── athena-providers/    # Async streaming adapters (Anthropic, OpenAI-compat, Gemini, Ollama, OpenRouter, Groq)
│   ├── athena-tools/        # Sandboxed tools, multi-hunk edit_file, ripgrep search, tree-sitter AST, bash, git
│   ├── athena-skills/       # Unified SKILL.md / AGENTS.md / Cursor / Copilot rule discovery & scanner
│   ├── athena-ext/          # Modular extensions, hooks, WASM & native RPC tool plugins
│   ├── athena-plugin-sdk/   # SDK for authoring custom Athena tool plugins
│   ├── athena-sandbox/      # Disposable git-worktree & OS/container sandboxes
│   ├── athena-browser/      # Lazy headless web_search, web_fetch, and CDP browser automation
│   ├── athena-lsp/          # Dynamic on-demand LSP client & diagnostics manager
│   ├── athena-core/         # WorkflowGraph, compaction, HITL classifier, SQLite SessionStore, swarm, memory
│   ├── athena-acp/          # Bidirectional ACP JSON-RPC 2.0 server/client
│   ├── athena-bench/        # Reproducible hybrid-model benchmark suite
│   └── athena-cli/          # Thin `athena` CLI & Odyssey `ratatui` TUI cockpit (zero Tauri linkage)
├── apps/
│   └── agent-window/        # Tauri v2 desktop window (excluded from root Cargo workspace)
└── examples/
    └── rust-tool-plugin/    # Example custom Rust tool plugin extension
```

## Quick Start

### 1. Build & Configure the CLI

```bash
cargo build --release --bin athena
./target/release/athena init --preset openrouter   # or: free, google, anthropic, openai, ollama, hybrid
./target/release/athena setup                     # interactive configuration wizard
./target/release/athena chat                      # Odyssey TUI cockpit
```

Common CLI commands:

```bash
athena run "Fix the failing parser test"          # one-shot task
athena chat --resume <session_id>                 # resume session from SQLite
athena diff                                       # inspect proposed session diffs
athena undo                                       # roll back latest snapshot
athena status                                     # environment, models, and API key health
athena ui [--session <id>]                        # launch Athena Desktop Window detached
```

See [athena.example.toml](athena.example.toml) for the full configuration reference.

### 2. Desktop Window (`apps/agent-window`)

On Ubuntu/Debian, install the Tauri v2 GTK/WebKit development headers first:

```bash
sudo apt-get update && sudo apt-get install -y \
  libwebkit2gtk-4.1-dev \
  libgtk-3-dev \
  libsoup-3.0-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  libsecret-1-dev \
  patchelf
```

Then install frontend dependencies and build or run:

```bash
npm --prefix apps/agent-window install
npm --prefix apps/agent-window run build
cargo build --release --manifest-path apps/agent-window/src-tauri/Cargo.toml
```

For live-reload development:

```bash
# Terminal 1
npm --prefix apps/agent-window run dev

# Terminal 2
cargo run --manifest-path apps/agent-window/src-tauri/Cargo.toml -- --workspace .
```

## Verification

```bash
# Root Rust workspace
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Desktop window frontend
npm --prefix apps/agent-window run test
npm --prefix apps/agent-window run build

# Desktop window Rust backend
cargo fmt --manifest-path apps/agent-window/src-tauri/Cargo.toml -- --check
cargo clippy --manifest-path apps/agent-window/src-tauri/Cargo.toml -- -D warnings
cargo test --manifest-path apps/agent-window/src-tauri/Cargo.toml
```

## Security Notes

- API keys are never stored in `athena.toml`. The CLI resolves keys from environment variables / `.env` (gitignored); the desktop window prefers the OS Keychain (`keyring`) and never exposes raw secrets to the WebView.
- `.env`, private keys (`*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`), and credential files are blocked by default from `read_file`, `search`, `list_dir`, `@` mentions, and file attachments.

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

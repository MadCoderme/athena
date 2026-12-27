# Example Rust Tool Plugin

Demonstrates authoring a custom Athena tool using `athena-plugin-sdk`.

## Native RPC (`kind = "native_rpc"`)

```bash
cargo build --release -p athena-example-tool
```

Then install locally with symlink mode:

```bash
athena ext install ./examples/rust-tool-plugin --link
```

## WebAssembly Component (`kind = "wasm"`, `wasm32-wasip2`)

The same `AthenaTool` implementation can be exported via the WIT interface embedded in
`athena_plugin_sdk::TOOL_WIT` (`athena:plugin/tool@0.1.0`):

```bash
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
```

Point `[[tools]]` in `athena-ext.toml` to the resulting `.wasm` file with `kind = "wasm"`.
Athena lazily initializes `wasmtime` only when a `.wasm` tool is actually invoked and
enforces `[permissions]` via strict default-deny WASI capability grants.

use std::fs;
use std::sync::Arc;

use athena_tools::{
    AstOutlineTool, AstRepoMapTool, LocalToolRuntime, ReadSymbolTool, ToolContext, ToolPlugin,
};
use serde_json::json;

#[tokio::test]
async fn ast_tools_parse_rust_python_and_typescript() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("lib.rs"),
        "pub struct Adder {\n    pub base: i32,\n}\n\nimpl Adder {\n    pub fn add(&self, x: i32) -> i32 {\n        self.base + x\n    }\n}\n",
    )
    .expect("rs");
    fs::write(
        dir.path().join("parser.py"),
        "class Parser:\n    def parse(self, raw: str) -> list:\n        return raw.split(',')\n\ndef helper():\n    return 42\n",
    )
    .expect("py");
    fs::write(
        dir.path().join("widget.tsx"),
        "export interface Props {\n  label: string;\n}\n\nexport function Widget(props: Props) {\n  return <div>{props.label}</div>;\n}\n",
    )
    .expect("tsx");

    let ctx = ToolContext::new(Arc::new(
        LocalToolRuntime::new(dir.path()).expect("runtime"),
    ));

    let rs_outline = AstOutlineTool
        .execute(&ctx, json!({ "path": "lib.rs" }))
        .await
        .expect("rs outline");
    assert!(!rs_outline.is_error);
    assert!(rs_outline.content.contains("pub struct Adder"));
    assert!(rs_outline.content.contains("pub fn add"));

    let py_outline = AstOutlineTool
        .execute(&ctx, json!({ "path": "parser.py" }))
        .await
        .expect("py outline");
    assert!(py_outline.content.contains("class Parser"));
    assert!(py_outline.content.contains("def parse"));

    let tsx_outline = AstOutlineTool
        .execute(&ctx, json!({ "path": "widget.tsx" }))
        .await
        .expect("tsx outline");
    assert!(tsx_outline.content.contains("interface Props"));
    assert!(tsx_outline.content.contains("function Widget"));

    let sym = ReadSymbolTool
        .execute(&ctx, json!({ "name": "add", "path": "lib.rs" }))
        .await
        .expect("read_symbol");
    assert!(!sym.is_error);
    assert!(sym.content.contains("self.base + x"));

    let map = AstRepoMapTool
        .execute(&ctx, json!({ "max_chars": 4000 }))
        .await
        .expect("repo map");
    assert!(!map.is_error);
    assert!(map.content.contains("lib.rs"));
    assert!(map.content.contains("parser.py"));
    assert!(map.content.contains("widget.tsx"));
}

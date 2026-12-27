fn main() -> std::io::Result<()> {
    athena_plugin_sdk::serve_stdio(&athena_example_tool::TextStatsTool)
}

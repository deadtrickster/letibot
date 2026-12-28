//! Three readers here parse the whole `leticode.toml` for a table of their own, so a line broken in
//! another table is their error too, and that line can hold an MCP server's token.

use std::path::Path;

#[test]
fn a_broken_header_line_is_not_quoted() {
    let path = Path::new("/x/leticode.toml");
    let text = "[mcp.a]\nheaders = { Authorization = \"Bearer fake-mcp-token-0123\"\n";
    for why in [
        letibot_tools::dotenv::Settings::parse(path, text).unwrap_err(),
        letibot_tools::docker::config::Settings::parse(path, text).unwrap_err(),
        letibot_tools::lifecycle::Settings::parse(path, text).unwrap_err(),
    ] {
        assert!(!why.contains("fake-mcp-token"), "{why}");
        assert!(
            why.contains("line 2") && why.contains("/x/leticode.toml"),
            "{why}"
        );
    }
}

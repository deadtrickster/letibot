//! Both readers here parse the whole `leticode.toml` for one table, so a line broken in another
//! table is their error too, and that line can hold an MCP server's token.

#[test]
fn a_broken_header_line_is_not_quoted() {
    let text = "[mcp.a]\nheaders = { Authorization = \"Bearer fake-mcp-token-0123\"\n";
    let words = letibot_embeddings::wordfreq::Settings::from_toml(text).unwrap_err();
    let vectors = letibot_embeddings::Settings::from_toml(text)
        .unwrap_err()
        .to_string();
    for why in [words, vectors] {
        assert!(!why.contains("fake-mcp-token"), "{why}");
        assert!(why.contains("line 2"), "{why}");
    }
}

//! Pure MCP presentation. Pagination counts Unicode scalars in all Markdown.
#![cfg(feature = "mcp")]

pub(crate) mod forget;
pub(crate) mod models;
pub(crate) mod read;
pub(crate) mod values;

pub(crate) fn call_json(name: &str, arguments: &serde_json::Value) -> String {
    format!(
        "\n```json\n{}\n```\n",
        serde_json::json!({"name":name,"arguments":arguments})
    )
}

pub(crate) fn quote(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    crate::markdown::quote(text.strip_suffix('\n').unwrap_or(&text))
}

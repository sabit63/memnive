use super::{
    call_json, quote,
    values::{excerpt, excerpt_range},
};
use crate::markdown::code;
use serde_json::Value;
use std::fmt::Write as _;

pub(crate) fn render(value: &Value, budget: usize) -> String {
    if let Some(refs) = value["forgotten"].as_array() {
        let mut text = if let Some(notice) = value["notices"][0].as_str() {
            format!(
                "# Forgetting accepted\n\n{notice}\n\nForgotten: {}\n\n",
                refs.len()
            )
        } else {
            format!("# Forgotten Memories\n\nForgotten: {}\n\n", refs.len())
        };
        for reference in refs.iter().filter_map(Value::as_str) {
            writeln!(text, "Ref: {}", code(reference)).expect("String write");
        }
        return text;
    }
    let items = value["items"].as_array().expect("validated preview items");
    let mut text = format!(
        "# Forget preview\n\nScope: {}\n\nMemories: {}\n\n",
        code(value["scope"].as_str().expect("validated Scope name")),
        items.len(),
    );
    for notice in value["notices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        writeln!(text, "{notice}\n").expect("String write");
    }
    let arguments = &value["nextCalls"][0]["arguments"];
    let call = call_json("memory_forget", arguments);
    let omitted = "Additional excerpts are available in structuredContent. Increase charBudget to show more here.\n";
    let call_fallback = "\nUse nextCalls in structuredContent for the complete execution call.\n";
    let header_length = text.chars().count();
    let tail = if header_length + omitted.chars().count() + call.chars().count() <= budget {
        &call
    } else {
        call_fallback
    };
    let mut used = header_length + tail.chars().count();
    for (index, item) in items.iter().enumerate() {
        let block = format!(
            "## {}. Memory\n\nRef: {}\n{}\n{}\n",
            index + 1,
            code(item["ref"].as_str().expect("validated Memory ref")),
            excerpt_range(&item["excerpt"]),
            quote(&excerpt(&item["excerpt"])),
        );
        let length = block.chars().count();
        let reserve = if index + 1 < items.len() {
            omitted.chars().count()
        } else {
            0
        };
        if used + length + reserve > budget {
            text.push_str(omitted);
            break;
        }
        text.push_str(&block);
        used += length;
    }
    text.push_str(tail);
    text
}

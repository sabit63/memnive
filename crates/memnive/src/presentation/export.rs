//! Markdown export of complete Worker Memory records.
use serde_json::{Value, json};
use std::fmt::Write as _;

/// Escape a literal value for an inline Markdown code span.
pub(crate) fn code(value: &str) -> String {
    if value.is_empty() {
        return "`\"\"`".into();
    }
    let value = value.replace(['\r', '\n'], " ");
    let longest = value.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let padding = if value.starts_with(['`', ' ']) || value.ends_with(['`', ' ']) {
        " "
    } else {
        ""
    };
    format!("{fence}{padding}{value}{padding}{fence}")
}

pub(crate) fn environment(output: &mut String, record: &Value) {
    if let Some(env) = record.get("environment") {
        writeln!(
            output,
            "Environment: {} ({})",
            code(env["name"].as_str().expect("validated device name")),
            code(env["os"].as_str().expect("validated OS"))
        )
        .expect("String write");
    }
}

/// Format text as a fenced Markdown block with a safe fence length.
fn block(value: &str, language: &str) -> String {
    let longest = value.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}{language}\n{value}\n{fence}\n\n")
}

/// Format a Worker Memory ID as the stable Markdown reference used by MCP.
pub(crate) fn memory_ref(id: &Value) -> String {
    crate::encoding::memory_ref_str(id.as_str().unwrap_or_default())
}

/// Build a complete-record Markdown export while keeping records intact.
pub(crate) struct Export {
    text: String,
    used: usize,
    budget: usize,
    cutoff: Option<i64>,
    truncated: bool,
    last_section: Option<(usize, usize)>,
}

impl Export {
    pub(crate) fn new(known_at: Option<&Value>, budget: usize) -> Self {
        let mut text = "# Memory export\n\n".to_owned();
        if let Some(time) = known_at.and_then(Value::as_str) {
            writeln!(text, "Known at: {time}\n").expect("String write");
        }
        Self {
            used: text.chars().count(),
            text,
            budget,
            cutoff: known_at.and_then(crate::api::timestamp),
            truncated: false,
            last_section: None,
        }
    }

    pub(crate) fn push(&mut self, item: &Value) -> bool {
        let attributes = &item["attributes"];
        if self.cutoff.is_some_and(|cutoff| {
            crate::api::timestamp(&attributes["savedAt"]).is_none_or(|saved| saved > cutoff)
        }) {
            return true;
        }
        let reference = memory_ref(&attributes["inputId"]);
        let mut section = format!("## Memory\n\nRef: {}\n", code(&reference));
        for (key, label) in [
            ("savedAt", "Saved"),
            ("savedTimeZone", "Saved time zone"),
            ("occurredAt", "Observed"),
            ("speaker", "Speaker"),
            ("sourceTag", "Source"),
        ] {
            if let Some(value) = attributes[key].as_str() {
                writeln!(section, "{label}: {}", code(value)).expect("String write");
            }
        }
        environment(&mut section, attributes);
        section.push('\n');
        let body = item["body"].as_str().expect("validated Memory body");
        if body.chars().count() <= self.budget - self.used {
            section.push_str(&block(body, "text"));
            let length = section.chars().count();
            if self.used + length <= self.budget {
                self.last_section = Some((self.text.len(), self.used));
                self.text.push_str(&section);
                self.used += length;
                return true;
            }
        }
        self.truncated = true;
        false
    }

    pub(crate) fn finish(mut self) -> Value {
        const OMISSION: &str =
            "Export truncated at charBudget. Increase charBudget and export again.\n";
        if self.truncated {
            let omission = OMISSION.chars().count();
            if self.used + omission > self.budget
                && let Some((previous_end, previous_chars)) = self.last_section
            {
                self.text.truncate(previous_end);
                self.used = previous_chars;
            }
            self.text.push_str(OMISSION);
            self.used += omission;
        }
        json!({"status":"ok","markdown":self.text,"charBudgetUsed":self.used,"truncated":self.truncated})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, body: &str) -> Value {
        json!({
            "scopeId":"00000000-0000-4000-8000-000000000001",
            "attributes":{
                "inputId":id,
                "savedAt":"2026-01-01T00:00:00Z",
                "savedTimeZone":"UTC",
                "occurredAt":"2025-12-31T00:00:00Z",
                "speaker":"user",
                "sourceTag":"test"
            },
            "body":body
        })
    }

    #[test]
    fn export_renders_current_worker_records_with_mcp_markdown() {
        let mut export = Export::new(None, 64000);
        assert!(export.push(&record(
            "00000000-0000-4000-8000-000000000002",
            "🙂\r\n````\r\n"
        )));
        let output = export.finish();
        let markdown = output["markdown"].as_str().unwrap();
        assert!(markdown.starts_with("# Memory export\n\n## Memory\n\n"));
        assert!(markdown.contains("Ref: `m_00000000000040008000000000000002`"));
        assert!(markdown.contains("Saved time zone: `UTC`"));
        assert!(markdown.contains("`````text\n🙂\r\n````\r\n\n`````"));
        assert_eq!(output["charBudgetUsed"], markdown.chars().count());
        assert_eq!(output["truncated"], false);
    }

    #[test]
    fn export_budget_keeps_only_complete_records_in_order() {
        let first = record(
            "00000000-0000-4000-8000-000000000002",
            &"first record body ".repeat(30),
        );
        let second = record(
            "00000000-0000-4000-8000-000000000003",
            &"second record body ".repeat(30),
        );
        let mut only_first = Export::new(None, 64000);
        assert!(only_first.push(&first));
        let first_output = only_first.finish();
        let budget = first_output["charBudgetUsed"].as_u64().unwrap() as usize + 100;

        let mut limited = Export::new(None, budget);
        assert!(limited.push(&first));
        assert!(!limited.push(&second));
        let output = limited.finish();
        let markdown = output["markdown"].as_str().unwrap();
        assert!(markdown.contains(first["body"].as_str().unwrap()));
        assert!(!markdown.contains("second record body"));
        assert_eq!(output["truncated"], true);
        assert_eq!(output["charBudgetUsed"], markdown.chars().count());
        assert!(output["charBudgetUsed"].as_u64().unwrap() as usize <= budget);
    }
}
